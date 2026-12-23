use crate::util::realpath_best_effort;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const CHROMIUM_CACHE_NAMES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "ShaderCache",
];

pub const WALK_PRUNE: &[&str] = &["node_modules", ".git", "__pycache__", "site-packages"];

pub fn top_prune_for(base: &str) -> &'static [&'static str] {
    match base {
        ".local/share" => &[
            "Steam",
            "flatpak",
            "strata",
            "Trash",
            "DaVinciResolve",
            "containers",
            "docker",
            "waydroid",
            "opencode",
        ],
        ".cache" => &["codex-runtimes", "go-build", "nix"],
        _ => &[],
    }
}

#[derive(Default)]
struct SubtreeAccum {
    unique_bytes: u64,
    max_mtime: f64,
    hardlinks: Vec<(u64, u64, u64)>,
}

impl SubtreeAccum {
    fn merge(&mut self, other: Self) {
        self.unique_bytes = self.unique_bytes.saturating_add(other.unique_bytes);
        if other.max_mtime > self.max_mtime {
            self.max_mtime = other.max_mtime;
        }
        self.hardlinks.extend(other.hardlinks);
    }
}

#[inline]
fn meta_mtime(meta: &fs::Metadata) -> f64 {
    meta.mtime() as f64 + (meta.mtime_nsec() as f64) * 1e-9
}

#[inline]
fn meta_bytes(meta: &fs::Metadata) -> u64 {
    meta.blocks().saturating_mul(512)
}

fn measure_dir_tree(dir: &Path, root_dev: u64, dir_meta: &fs::Metadata) -> SubtreeAccum {
    let mut acc = SubtreeAccum {
        unique_bytes: meta_bytes(dir_meta),
        max_mtime: meta_mtime(dir_meta),
        hardlinks: Vec::new(),
    };

    let Ok(rd) = fs::read_dir(dir) else {
        return acc;
    };

    let mut subdirs: Vec<(PathBuf, fs::Metadata)> = Vec::new();
    for entry in rd.flatten() {
        // DirEntry::metadata() uses lstat on Unix and never follows symlinks.
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.dev() != root_dev {
            continue;
        }
        let mt = meta_mtime(&meta);
        if mt > acc.max_mtime {
            acc.max_mtime = mt;
        }
        if meta.file_type().is_dir() {
            subdirs.push((entry.path(), meta));
        } else {
            let bytes = meta_bytes(&meta);
            if meta.nlink() > 1 {
                acc.hardlinks.push((meta.dev(), meta.ino(), bytes));
            } else {
                acc.unique_bytes = acc.unique_bytes.saturating_add(bytes);
            }
        }
    }

    if subdirs.len() >= 2 {
        let sub = subdirs
            .into_par_iter()
            .map(|(p, m)| measure_dir_tree(&p, root_dev, &m))
            .reduce(SubtreeAccum::default, |mut a, b| {
                a.merge(b);
                a
            });
        acc.merge(sub);
    } else {
        for (p, m) in subdirs {
            acc.merge(measure_dir_tree(&p, root_dev, &m));
        }
    }

    acc
}

fn measure_candidate(path: &Path) -> Option<SubtreeAccum> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_dir() {
        Some(measure_dir_tree(path, meta.dev(), &meta))
    } else {
        let bytes = meta_bytes(&meta);
        let mt = meta_mtime(&meta);
        if meta.nlink() > 1 {
            Some(SubtreeAccum {
                unique_bytes: 0,
                max_mtime: mt,
                hardlinks: vec![(meta.dev(), meta.ino(), bytes)],
            })
        } else {
            Some(SubtreeAccum {
                unique_bytes: bytes,
                max_mtime: mt,
                hardlinks: Vec::new(),
            })
        }
    }
}

/// Measure disk usage (allocated 512B blocks * 512, matching GNU `du -s -x --block-size=1`)
/// and maximum mtime across all entries inside each path without spawning `du` subprocesses.
/// Hardlinks across paths are attributed deterministically to the first path in `paths` order.
pub fn du_measure(paths: &[PathBuf]) -> HashMap<PathBuf, (u64, f64)> {
    if paths.is_empty() {
        return HashMap::new();
    }
    let measured: Vec<Option<SubtreeAccum>> =
        paths.par_iter().map(|p| measure_candidate(p)).collect();

    let mut out = HashMap::with_capacity(paths.len());
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    for (path, item) in paths.iter().zip(measured) {
        let Some(acc) = item else {
            continue;
        };
        let mut total = acc.unique_bytes;
        for (dev, ino, bytes) in acc.hardlinks {
            if seen_inodes.insert((dev, ino)) {
                total = total.saturating_add(bytes);
            }
        }
        out.insert(path.clone(), (total, acc.max_mtime));
    }
    out
}

fn chromium_index(d: &Path) -> bool {
    d.join("index").is_file()
        && (d.join("index-dir").join("the-real-index").is_file() || d.join("data_0").is_file())
}

pub fn is_chromium_cache(p: &Path) -> bool {
    let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name == "Cache" {
        return chromium_index(&p.join("Cache_Data")) || chromium_index(p);
    }
    if name == "Code Cache" {
        return ["js", "wasm", "webui_js"]
            .iter()
            .any(|sub| chromium_index(&p.join(sub)));
    }
    chromium_index(p)
}

fn walk_chromium(
    dir: &Path,
    depth: usize,
    base_dev: u64,
    top_prune: &[&str],
    var_app: bool,
    max_depth: usize,
    found: &mut Vec<PathBuf>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.file_type().is_dir() || meta.dev() != base_dev {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let p = entry.path();
        if CHROMIUM_CACHE_NAMES.contains(&name) && is_chromium_cache(&p) {
            found.push(p);
            continue;
        }
        if WALK_PRUNE.contains(&name) || (depth == 0 && top_prune.contains(&name)) {
            continue;
        }
        if var_app && depth == 1 && name != "cache" && name != "config" {
            continue;
        }
        if depth + 1 < max_depth {
            walk_chromium(&p, depth + 1, base_dev, top_prune, var_app, max_depth, found);
        }
    }
}

pub fn find_chromium_caches(
    base: &Path,
    top_prune: &[&str],
    var_app: bool,
    max_depth: usize,
) -> Vec<PathBuf> {
    let Ok(base_meta) = fs::metadata(base) else {
        return Vec::new();
    };
    let base_dev = base_meta.dev();
    let Ok(rd) = fs::read_dir(base) else {
        return Vec::new();
    };
    let depth0: Vec<(PathBuf, String)> = rd
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            if !meta.file_type().is_dir() || meta.dev() != base_dev {
                return None;
            }
            let name = entry.file_name().to_str()?.to_string();
            Some((entry.path(), name))
        })
        .collect();

    let mut found: Vec<PathBuf> = depth0
        .into_par_iter()
        .flat_map(|(p, name)| {
            let mut local = Vec::new();
            if CHROMIUM_CACHE_NAMES.contains(&name.as_str()) && is_chromium_cache(&p) {
                local.push(p);
                return local;
            }
            if WALK_PRUNE.contains(&name.as_str()) || top_prune.contains(&name.as_str()) {
                return local;
            }
            if 1 < max_depth {
                walk_chromium(&p, 1, base_dev, top_prune, var_app, max_depth, &mut local);
            }
            local
        })
        .collect();

    found.sort();
    found
}

fn old_files_walk(dir: &Path, lv: usize, limit: f64, max_depth: usize) -> (usize, u64, f64) {
    let Ok(rd) = fs::read_dir(dir) else {
        return (0, 0, 0.0);
    };
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut max_mt = 0.0_f64;

    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_type().is_dir() {
            if lv + 1 < max_depth {
                let (c, b, m) = old_files_walk(&entry.path(), lv + 1, limit, max_depth);
                count += c;
                bytes = bytes.saturating_add(b);
                if m > max_mt {
                    max_mt = m;
                }
            }
        } else if meta.file_type().is_file() {
            let mt = meta_mtime(&meta);
            if mt < limit {
                count += 1;
                bytes = bytes.saturating_add(meta_bytes(&meta));
                if mt > max_mt {
                    max_mt = mt;
                }
            }
        }
    }
    (count, bytes, max_mt)
}

pub fn old_files_summary(root: &Path, limit: f64, depth: usize) -> (usize, u64, f64) {
    let Ok(rd) = fs::read_dir(root) else {
        return (0, 0, 0.0);
    };
    let top_entries: Vec<(PathBuf, fs::Metadata)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((e.path(), m))
        })
        .collect();

    top_entries
        .into_par_iter()
        .map(|(p, meta)| {
            if meta.file_type().is_dir() {
                if 1 < depth {
                    old_files_walk(&p, 1, limit, depth)
                } else {
                    (0, 0, 0.0)
                }
            } else if meta.file_type().is_file() {
                let mt = meta_mtime(&meta);
                if mt < limit {
                    (1, meta_bytes(&meta), mt)
                } else {
                    (0, 0, 0.0)
                }
            } else {
                (0, 0, 0.0)
            }
        })
        .reduce(
            || (0, 0, 0.0),
            |(c1, b1, m1), (c2, b2, m2)| (c1 + c2, b1.saturating_add(b2), m1.max(m2)),
        )
}

pub fn collect_depth2_same_dev_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(root_meta) = fs::metadata(root) else {
        return Vec::new();
    };
    let root_dev = root_meta.dev();
    let Ok(rd1) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for e1 in rd1.flatten() {
        let Ok(m1) = e1.metadata() else {
            continue;
        };
        if !m1.file_type().is_dir() || m1.dev() != root_dev {
            continue;
        }
        let Ok(rd2) = fs::read_dir(e1.path()) else {
            continue;
        };
        for e2 in rd2.flatten() {
            let Ok(m2) = e2.metadata() else {
                continue;
            };
            if m2.file_type().is_dir() && m2.dev() == root_dev {
                dirs.push(e2.path());
            }
        }
    }
    dirs.sort();
    dirs
}

fn make_owner_rwx(path: &Path, uid: u32) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_dir() && meta.uid() == uid && (meta.mode() & 0o700) != 0o700 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode((meta.mode() & 0o7777) | 0o700));
    }
}

fn chmod_tree_rw(dir: &Path, uid: u32) {
    make_owner_rwx(dir, uid);
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_type().is_dir() {
            chmod_tree_rw(&entry.path(), uid);
        }
    }
}

pub fn remove_tree(p: &Path, uid: u32) -> io::Result<()> {
    let meta = fs::symlink_metadata(p)?;
    if !meta.file_type().is_dir() {
        return fs::remove_file(p);
    }
    chmod_tree_rw(p, uid);
    fs::remove_dir_all(p)
}

pub fn link_key(p: &Path) -> String {
    let parent = p.parent().map(realpath_best_effort).unwrap_or_default();
    let name = p.file_name().unwrap_or_default();
    parent.join(name).to_string_lossy().into_owned()
}
