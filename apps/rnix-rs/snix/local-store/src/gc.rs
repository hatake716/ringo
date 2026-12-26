//! Nix garbage collector, GC roots, store optimiser (`.links` hardlinking), and store verifier.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nix_compat::store_path::StorePath;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::LocalNixStore;
use crate::materializer::make_writable_and_remove;
use crate::profiles::atomic_symlink;

/// Garbage collection action matching C++ Nix `GCOptions::GCAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcAction {
    ReturnLive,
    ReturnDead,
    DeleteDead,
    DeleteSpecific,
}

/// Summary returned from `collect_garbage`.
#[derive(Clone, Debug, Default)]
pub struct GcResult {
    pub paths: Vec<StorePath>,
    pub bytes_freed: u64,
}

/// Summary returned from `optimise_store`.
#[derive(Clone, Debug, Default)]
pub struct OptimiseResult {
    pub files_deduplicated: u64,
    pub bytes_saved: u64,
}

/// Summary returned from `verify_store`.
#[derive(Clone, Debug, Default)]
pub struct VerifyResult {
    pub checked_paths: usize,
    pub missing_paths: Vec<StorePath>,
    pub corrupted_paths: Vec<StorePath>,
}

impl LocalNixStore {
    /// Register an indirect GC root pointing from `<state_dir>/gcroots/auto/<hash>` -> `symlink_path`.
    pub fn add_indirect_root(&self, symlink_path: &Path) -> io::Result<()> {
        let abs = if symlink_path.is_absolute() {
            symlink_path.to_path_buf()
        } else {
            std::env::current_dir()?.join(symlink_path)
        };
        let digest = Sha256::digest(abs.to_string_lossy().as_bytes());
        let name = nix_compat::nixbase32::encode(&digest[..20]);
        let auto_dir = self.state_dir().join("gcroots/auto");
        std::fs::create_dir_all(&auto_dir)?;
        atomic_symlink(&abs, &auto_dir.join(name))
    }

    /// Create a permanent out-link symlink (`gc_root -> store_path`) and register an indirect root for it.
    pub fn add_perm_root(&self, store_path: &StorePath, gc_root: &Path) -> io::Result<PathBuf> {
        let abs = if gc_root.is_absolute() {
            gc_root.to_path_buf()
        } else {
            std::env::current_dir()?.join(gc_root)
        };
        let target = self.real_path(store_path);
        atomic_symlink(&target, &abs)?;
        self.add_indirect_root(&abs)?;
        Ok(abs)
    }

    /// Register an in-memory temporary GC root for the lifetime of this store handle/session.
    pub fn add_temp_root(&self, path: &StorePath) {
        self.temp_roots.write().insert(path.clone());
    }

    /// Discover all live GC roots (`gcroots/`, `profiles/`, temp roots, and NixOS `/run/current-system`).
    pub fn find_roots(&self) -> io::Result<BTreeMap<PathBuf, StorePath>> {
        let mut roots = BTreeMap::new();

        // In-memory temp roots
        for (i, sp) in self.temp_roots.read().iter().enumerate() {
            roots.insert(PathBuf::from(format!("{{temp:{i}}}")), sp.clone());
        }

        // Scan `<state_dir>/gcroots` and `<state_dir>/profiles`
        for sub in ["gcroots", "profiles"] {
            let root_dir = self.state_dir().join(sub);
            if !root_dir.exists() {
                continue;
            }
            for entry in WalkDir::new(&root_dir).into_iter().flatten() {
                let p = entry.path();
                if let Ok(meta) = std::fs::symlink_metadata(p)
                    && meta.file_type().is_symlink()
                    && let Some(sp) = self.resolve_symlink_to_store_path(p)
                {
                    roots.insert(p.to_path_buf(), sp);
                }
            }
        }

        // If operating on standard `/nix/store`, also protect NixOS runtime roots
        if self.store_dir() == Path::new("/nix/store") {
            for sys_root in ["/run/current-system", "/run/booted-system"] {
                let p = Path::new(sys_root);
                if p.is_symlink()
                    && let Some(sp) = self.resolve_symlink_to_store_path(p)
                {
                    roots.insert(p.to_path_buf(), sp);
                }
            }
        }

        Ok(roots)
    }

    fn resolve_symlink_to_store_path(&self, link: &Path) -> Option<StorePath> {
        // Follow symlinks up to 16 hops until we hit a path under store_dir (or /nix/store)
        let mut cur = link.to_path_buf();
        for _ in 0..16 {
            if let Some(sp) = self.path_to_store_path(&cur) {
                return Some(sp);
            }
            let target = std::fs::read_link(&cur).ok()?;
            cur = if target.is_absolute() {
                target
            } else {
                cur.parent()?.join(target)
            };
        }
        self.path_to_store_path(&cur)
    }

    fn path_to_store_path(&self, path: &Path) -> Option<StorePath> {
        if let Ok(rel) = path.strip_prefix(self.store_dir())
            && let Some(first) = rel.components().next()
        {
            let name_bytes = first.as_os_str().as_encoded_bytes();
            if let Ok(sp) = StorePath::from_bytes(name_bytes) {
                return Some(sp);
            }
        }
        if let Ok((sp, _)) = StorePath::from_absolute_path_full(path) {
            return Some(sp);
        }
        None
    }

    /// Run Nix mark-and-sweep garbage collection.
    pub fn collect_garbage(
        &self,
        action: GcAction,
        paths_to_delete: &[StorePath],
        max_freed: u64,
    ) -> io::Result<GcResult> {
        let all_valid: BTreeSet<StorePath> =
            self.db.query_all_valid_paths()?.into_iter().collect();

        let root_paths: Vec<StorePath> = self.find_roots()?.into_values().collect();
        let live: BTreeSet<StorePath> = self.db.query_requisites(&root_paths)?;

        match action {
            GcAction::ReturnLive => Ok(GcResult {
                paths: live.into_iter().collect(),
                bytes_freed: 0,
            }),
            GcAction::ReturnDead => {
                let dead = all_valid.difference(&live).cloned().collect();
                Ok(GcResult {
                    paths: dead,
                    bytes_freed: 0,
                })
            }
            GcAction::DeleteDead | GcAction::DeleteSpecific => {
                let mut candidates: BTreeSet<StorePath> = if action == GcAction::DeleteSpecific {
                    paths_to_delete
                        .iter()
                        .filter(|p| all_valid.contains(*p) && !live.contains(*p))
                        .cloned()
                        .collect()
                } else {
                    all_valid.difference(&live).cloned().collect()
                };

                let mut deleted = Vec::new();
                let mut bytes_freed = 0u64;

                // Iteratively delete dead paths that have no remaining live/un-deleted referrers
                loop {
                    let mut progress = false;
                    let batch: Vec<StorePath> = candidates.iter().cloned().collect();
                    for sp in batch {
                        if max_freed > 0 && bytes_freed >= max_freed {
                            return Ok(GcResult {
                                paths: deleted,
                                bytes_freed,
                            });
                        }
                        let referrers = self.db.query_referrers(&sp)?;
                        let has_other_referrer = referrers.iter().any(|r| r != &sp);
                        if has_other_referrer {
                            continue;
                        }
                        let nar_size = self
                            .db
                            .query_path_info(&sp)?
                            .map(|r| r.nar_size)
                            .unwrap_or(0);
                        if self.db.delete_valid_path(&sp)? {
                            let disk_path = self.real_path(&sp);
                            let _ = make_writable_and_remove(&disk_path);
                            bytes_freed += nar_size;
                            deleted.push(sp.clone());
                            candidates.remove(&sp);
                            progress = true;
                        }
                    }
                    if !progress {
                        break;
                    }
                }

                Ok(GcResult {
                    paths: deleted,
                    bytes_freed,
                })
            }
        }
    }

    /// Deduplicate identical regular files across the store using content-addressed hardlinks
    /// under `<store_dir>/.links/<sha256>`, matching `nix-store --optimise`.
    pub fn optimise_store(&self) -> io::Result<OptimiseResult> {
        let links_dir = self.store_dir().join(".links");
        std::fs::create_dir_all(&links_dir)?;

        let mut res = OptimiseResult::default();
        for sp in self.db.query_all_valid_paths()? {
            let root = self.real_path(&sp);
            if !root.exists() {
                continue;
            }
            for entry in WalkDir::new(&root).into_iter().flatten() {
                let p = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(p) else {
                    continue;
                };
                if !meta.is_file() || meta.len() == 0 {
                    continue;
                }
                let Ok(bytes) = std::fs::read(p) else {
                    continue;
                };
                let hash = Sha256::digest(&bytes);
                let link_name = data_encoding::HEXLOWER.encode(&hash);
                let link_path = links_dir.join(&link_name);

                if !link_path.exists() {
                    let _ = std::fs::hard_link(p, &link_path);
                    continue;
                }

                let Ok(link_meta) = std::fs::symlink_metadata(&link_path) else {
                    continue;
                };
                if link_meta.ino() == meta.ino() && link_meta.dev() == meta.dev() {
                    continue;
                }
                if link_meta.permissions().mode() != meta.permissions().mode() {
                    continue;
                }

                // Temporarily unlock parent directory to atomically replace with hardlink
                if let Some(parent) = p.parent() {
                    let old_parent_mode = std::fs::metadata(parent)
                        .ok()
                        .map(|m| m.permissions().mode());
                    let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755));
                    let tmp = parent.join(format!(".rnix-opt-{}", std::process::id()));
                    let _ = std::fs::remove_file(&tmp);
                    if std::fs::hard_link(&link_path, &tmp).is_ok() {
                        if std::fs::rename(&tmp, p).is_ok() {
                            res.files_deduplicated += 1;
                            res.bytes_saved += meta.len();
                        } else {
                            let _ = std::fs::remove_file(&tmp);
                        }
                    }
                    if let Some(m) = old_parent_mode {
                        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(m));
                    }
                }
            }
        }
        Ok(res)
    }

    /// Verify all registered store paths exist on disk (and optionally verify NAR hashes).
    pub async fn verify_store(&self, check_contents: bool) -> io::Result<VerifyResult> {
        let mut res = VerifyResult::default();
        for sp in self.db.query_all_valid_paths()? {
            res.checked_paths += 1;
            let disk_path = self.real_path(&sp);
            if !disk_path.exists() && !disk_path.is_symlink() {
                res.missing_paths.push(sp);
                continue;
            }
            if check_contents
                && let Some(rec) = self.db.query_path_info(&sp)?
            {
                let node = snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
                    self.blob_engine.clone(),
                    self.directory_service.clone(),
                    &disk_path,
                    None,
                )
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;

                let (actual_size, actual_sha256) = self
                    .nar_calculation_service
                    .calculate_nar(&node)
                    .await
                    .map_err(io::Error::other)?;

                if actual_size != rec.nar_size || actual_sha256 != rec.nar_sha256 {
                    res.corrupted_paths.push(sp);
                }
            }
        }
        Ok(res)
    }
}
