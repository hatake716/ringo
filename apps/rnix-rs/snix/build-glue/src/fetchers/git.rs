//! Git repository fetcher compatible with `builtins.fetchGit` and `builtins.fetchTree { type = "git"; ... }`.

use std::path::{Path, PathBuf};
use tokio::process::Command;

use nix_compat::nixhash::{CAHash, CAHashMode, NixHash, Sha256Digester};
use nix_compat::store_path::{StorePath, StorePathName, build_ca_path};
use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};
use snix_store::{
    nar::{DiskExtraHash, NarCalculationService, is_nix_executable, scan_and_hash_path},
    path_info::{DiskTransferMode, PathInfo, PathMetadata},
    pathinfoservice::PathInfoService,
};
use std::collections::BTreeMap;
use std::io::Write;
use url::Url;

#[path = "git_inproc.rs"]
mod git_inproc;

use super::FetcherError;

/// Options for fetching a Git repository.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitFetchArgs {
    pub url: String,
    pub rev: Option<String>,
    pub r#ref: Option<String>,
    pub submodules: bool,
    pub shallow: bool,
    pub all_refs: bool,
    pub export_ignore: bool,
    pub exp_nar_sha256: Option<[u8; 32]>,
}

/// Full metadata returned by `builtins.fetchGit` / `builtins.fetchTree` on Git repos.
#[derive(Clone, Debug)]
pub struct GitFetchResult {
    pub store_path: StorePath,
    pub path_info: PathMetadata,
    pub rev: String,
    pub short_rev: String,
    pub rev_count: i64,
    pub last_modified: i64,
    pub last_modified_date: String,
    pub submodules: bool,
    pub dirty: bool,
}

/// Format a UNIX timestamp (seconds since epoch) in Nix's `YYYYMMDDHHMMSS` UTC format.
pub fn format_nix_timestamp(unix_secs: i64) -> String {
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}")
}

async fn run_git_bytes(cwd: Option<&Path>, args: &[&str]) -> Result<Vec<u8>, FetcherError> {
    let mut cmd = Command::new("git");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.args(["-c", "safe.directory=*"]);
    cmd.args(args);

    let output = cmd.output().await.map_err(FetcherError::Io)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(FetcherError::Io(std::io::Error::other(format!(
            "git {} failed (exit {:?}): {}",
            args.join(" "),
            output.status.code(),
            stderr.trim()
        ))));
    }

    Ok(output.stdout)
}

async fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<String, FetcherError> {
    let bytes = run_git_bytes(cwd, args).await?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

async fn collect_export_ignored_paths(
    repo_dir: &Path,
    rel_paths: &[&[u8]],
) -> Result<std::collections::HashSet<Vec<u8>>, FetcherError> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let mut ignored = std::collections::HashSet::new();
    if rel_paths.is_empty() {
        return Ok(ignored);
    }
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "safe.directory=*"])
        .args(["check-attr", "-z", "export-ignore", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(FetcherError::Io)?;
    if let Some(mut stdin) = child.stdin.take() {
        for rel in rel_paths {
            stdin.write_all(rel).await.map_err(FetcherError::Io)?;
            stdin.write_all(&[0]).await.map_err(FetcherError::Io)?;
        }
        stdin.flush().await.map_err(FetcherError::Io)?;
    }
    let output = child.wait_with_output().await.map_err(FetcherError::Io)?;
    if !output.status.success() {
        return Ok(ignored);
    }
    let parts: Vec<&[u8]> = output.stdout.split(|&b| b == 0).collect();
    for chunk in parts.chunks_exact(3) {
        if chunk[2] == b"set" {
            ignored.insert(chunk[0].to_vec());
        }
    }
    Ok(ignored)
}

fn resolve_local_path(url: &str) -> Option<PathBuf> {
    if let Ok(parsed) = Url::parse(url) {
        if parsed.scheme() == "file" {
            return parsed.to_file_path().ok();
        }
        return None;
    }
    let p = PathBuf::from(url);
    if p.exists() { Some(p) } else { None }
}

/// Remove `.git` directories recursively from an exported checkout directory.
fn strip_git_dirs(root: &Path) -> std::io::Result<()> {
    let git_entry = root.join(".git");
    if git_entry.is_dir() {
        std::fs::remove_dir_all(&git_entry)?;
    } else if git_entry.exists() {
        std::fs::remove_file(&git_entry)?;
    }
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_dir() {
            strip_git_dirs(&entry.path())?;
        }
    }
    Ok(())
}

/// Export a clean directory from a git checkout into a temporary staging directory.
async fn prepare_git_checkout(
    args: &GitFetchArgs,
) -> Result<(tempfile::TempDir, PathBuf, GitCheckoutMeta), FetcherError> {
    let tmp = tempfile::tempdir().map_err(FetcherError::Io)?;
    let export_dir = tmp.path().join("export");
    std::fs::create_dir_all(&export_dir).map_err(FetcherError::Io)?;

    let local_path = resolve_local_path(&args.url);
    let mut dirty = false;
    let mut max_dirty_mtime: i64 = 0;

    // Determine whether we can inspect a local working tree directly (when no explicit rev/ref is requested).
    let (repo_dir, checkout_dir) = if let Some(ref local) = local_path
        && args.rev.is_none()
        && args.r#ref.is_none()
    {
        // Check if working tree is dirty
        let status = run_git(Some(local), &["status", "--porcelain", "-uno"]).await?;
        dirty = !status.is_empty();

        if dirty {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            // Export all git-tracked files (including uncommitted modifications) matching C++ Nix fetchGit.
            let ls_args: &[&str] = if args.submodules {
                &["ls-files", "-z", "--recurse-submodules"]
            } else {
                &["ls-files", "-z"]
            };
            let tracked = run_git_bytes(Some(local), ls_args).await?;
            let rel_entries: Vec<&[u8]> = tracked.split(|&b| b == 0).filter(|s| !s.is_empty()).collect();
            let ignored = if args.export_ignore {
                collect_export_ignored_paths(local, &rel_entries).await?
            } else {
                std::collections::HashSet::new()
            };
            for rel_bytes in rel_entries {
                if ignored.contains(rel_bytes) {
                    continue;
                }
                let rel = Path::new(OsStr::from_bytes(rel_bytes));
                let src = local.join(rel);
                if !src.exists() && !src.is_symlink() {
                    continue;
                }
                let meta = std::fs::symlink_metadata(&src).map_err(FetcherError::Io)?;
                if meta.is_dir() {
                    // Submodule gitlink directories are traversed via --recurse-submodules.
                    // When submodules == false, C++ Nix represents them as empty directories.
                    if !args.submodules {
                        std::fs::create_dir_all(export_dir.join(rel)).map_err(FetcherError::Io)?;
                    }
                    continue;
                }
                let dst = export_dir.join(rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent).map_err(FetcherError::Io)?;
                }
                if let Ok(mtime) = meta.modified()
                    && let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH)
                {
                    max_dirty_mtime = max_dirty_mtime.max(dur.as_secs() as i64);
                }
                if meta.file_type().is_symlink() {
                    let target = std::fs::read_link(&src).map_err(FetcherError::Io)?;
                    std::os::unix::fs::symlink(target, &dst).map_err(FetcherError::Io)?;
                } else if meta.is_file() {
                    std::fs::copy(&src, &dst).map_err(FetcherError::Io)?;
                    std::fs::set_permissions(&dst, meta.permissions()).map_err(FetcherError::Io)?;
                }
            }
            (local.clone(), export_dir.clone())
        } else {
            // Clean local repo: clone/checkout HEAD into temp dir so we don't mutate user's repo
            let clone_dir = tmp.path().join("clone");
            let mut clone_args = vec!["clone", "--quiet"];
            if args.submodules {
                clone_args.push("--recurse-submodules");
            }
            clone_args.push(local.to_str().unwrap_or(&args.url));
            clone_args.push(clone_dir.to_str().unwrap());
            run_git(None, &clone_args).await?;
            (clone_dir.clone(), clone_dir)
        }
    } else {
        let clone_dir = tmp.path().join("clone");
        let clone_url = local_path
            .as_ref()
            .and_then(|p| p.to_str())
            .unwrap_or(&args.url);

        run_git(None, &["init", "--quiet", clone_dir.to_str().unwrap()]).await?;
        run_git(Some(&clone_dir), &["remote", "add", "origin", clone_url]).await?;

        let target_ref = match (&args.r#ref, &args.rev) {
            (Some(r), _) => r.as_str(),
            (None, Some(rev)) => rev.as_str(),
            (None, None) => "HEAD",
        };

        let mut fetch_args = vec!["fetch", "--quiet", "origin"];
        if args.all_refs {
            fetch_args.push("+refs/heads/*:refs/remotes/origin/*");
            fetch_args.push("+refs/tags/*:refs/tags/*");
        } else {
            if args.shallow && args.rev.is_none() {
                fetch_args.push("--depth=1");
            }
            fetch_args.push(target_ref);
        }

        // Try targeted fetch first; fall back to full fetch if the remote doesn't allow fetching a raw SHA directly.
        if run_git(Some(&clone_dir), &fetch_args).await.is_err() {
            run_git(Some(&clone_dir), &["fetch", "--quiet", "origin"]).await?;
        }

        let checkout_target = args
            .rev
            .as_deref()
            .or(args.r#ref.as_deref())
            .unwrap_or("FETCH_HEAD");
        run_git(
            Some(&clone_dir),
            &["checkout", "--quiet", "--force", checkout_target],
        )
        .await?;

        if args.submodules {
            run_git(
                Some(&clone_dir),
                &["submodule", "update", "--init", "--recursive", "--quiet"],
            )
            .await?;
        }

        (clone_dir.clone(), clone_dir)
    };

    // Extract git commit metadata before stripping `.git`
    let rev = if dirty {
        "0000000000000000000000000000000000000000".to_string()
    } else {
        run_git(Some(&repo_dir), &["rev-parse", "HEAD"]).await?
    };
    let short_rev = rev.chars().take(7).collect::<String>();
    // Dirty trees must derive a deterministic timestamp from HEAD/tracked mtimes rather than wall-clock now(),
    // so unchanged dirty working trees produce stable flake `lastModified` / eval cache keys across invocations.
    let head_commit_time: i64 = run_git(Some(&repo_dir), &["show", "-s", "--format=%ct", "HEAD"])
        .await
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let last_modified: i64 = if dirty {
        head_commit_time.max(max_dirty_mtime)
    } else {
        head_commit_time
    };
    let rev_count: i64 = if dirty || args.shallow {
        0
    } else {
        run_git(Some(&repo_dir), &["rev-list", "--count", "HEAD"])
            .await
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
    };

    let ingest_target = if args.export_ignore && !dirty {
        // Respect .gitattributes export-ignore via `git archive`
        let archive_dir = tmp.path().join("archive");
        std::fs::create_dir_all(&archive_dir).map_err(FetcherError::Io)?;
        let tar_bytes = Command::new("git")
            .current_dir(&repo_dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["-c", "safe.directory=*"])
            .args(["archive", "--format=tar", "HEAD"])
            .output()
            .await
            .map_err(FetcherError::Io)?;
        if !tar_bytes.status.success() {
            return Err(FetcherError::Io(std::io::Error::other(
                "git archive failed for exportIgnore",
            )));
        }
        let mut unpack = Command::new("tar")
            .args(["-xf", "-", "-C", archive_dir.to_str().unwrap()])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(FetcherError::Io)?;
        if let Some(mut stdin) = unpack.stdin.take() {
            use tokio::io::AsyncWriteExt;
            stdin
                .write_all(&tar_bytes.stdout)
                .await
                .map_err(FetcherError::Io)?;
        }
        let st = unpack.wait().await.map_err(FetcherError::Io)?;
        if !st.success() {
            return Err(FetcherError::Io(std::io::Error::other(
                "tar unpack failed for exportIgnore",
            )));
        }
        archive_dir
    } else {
        if !dirty {
            strip_git_dirs(&checkout_dir).map_err(FetcherError::Io)?;
        }
        checkout_dir
    };

    let meta = GitCheckoutMeta {
        rev,
        short_rev,
        rev_count,
        last_modified,
        last_modified_date: format_nix_timestamp(last_modified),
        submodules: args.submodules,
        dirty,
    };
    Ok((tmp, ingest_target, meta))
}

struct GitCheckoutMeta {
    rev: String,
    short_rev: String,
    rev_count: i64,
    last_modified: i64,
    last_modified_date: String,
    submodules: bool,
    dirty: bool,
}

/// Export a clean directory from a git checkout and compute its Nix metadata (castore path).
pub(crate) async fn fetch_git_node<BE, DS, NS>(
    blob_engine: BE,
    directory_service: DS,
    nar_calculation_service: &NS,
    args: &GitFetchArgs,
) -> Result<(Node, CAHash, u64, GitMetaOnly), FetcherError>
where
    BE: BlobEngine + Clone + 'static,
    DS: DirectoryService + Clone,
    NS: NarCalculationService,
{
    let (_tmp, ingest_target, checkout_meta) = prepare_git_checkout(args).await?;

    let node = snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
        blob_engine,
        directory_service,
        &ingest_target,
        None,
    )
    .await
    .map_err(|e| FetcherError::Io(std::io::Error::other(e.to_string())))?;

    let (nar_size, actual_nar_sha256) = nar_calculation_service
        .calculate_nar(&node)
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

    if let Some(exp_nar_sha256) = args.exp_nar_sha256
        && exp_nar_sha256 != actual_nar_sha256
    {
        let fallback_url =
            Url::parse(&args.url).unwrap_or_else(|_| Url::parse("file:///git").unwrap());
        return Err(FetcherError::hash_mismatch(
            fallback_url,
            NixHash::Sha256(exp_nar_sha256),
            NixHash::Sha256(actual_nar_sha256),
        ));
    }

    let meta = GitMetaOnly {
        rev: checkout_meta.rev,
        short_rev: checkout_meta.short_rev,
        rev_count: checkout_meta.rev_count,
        last_modified: checkout_meta.last_modified,
        last_modified_date: checkout_meta.last_modified_date,
        submodules: checkout_meta.submodules,
        dirty: checkout_meta.dirty,
        nar_sha256: actual_nar_sha256,
    };

    Ok((
        node,
        CAHash::Nar(NixHash::Sha256(actual_nar_sha256)),
        nar_size,
        meta,
    ))
}

pub(crate) struct GitMetaOnly {
    pub rev: String,
    pub short_rev: String,
    pub rev_count: i64,
    pub last_modified: i64,
    pub last_modified_date: String,
    pub submodules: bool,
    pub dirty: bool,
    pub nar_sha256: [u8; 32],
}

/// Fetch a Git repository, persist it in `PathInfoService`, and return full Nix metadata.
pub async fn fetch_git_and_persist<BE, DS, PS, NS>(
    blob_engine: BE,
    directory_service: DS,
    path_info_service: &PS,
    nar_calculation_service: &NS,
    name: &StorePathName,
    args: &GitFetchArgs,
) -> Result<GitFetchResult, FetcherError>
where
    BE: BlobEngine + Clone + 'static,
    DS: DirectoryService + Clone,
    PS: PathInfoService,
    NS: NarCalculationService,
{
    if path_info_service.local_store_dir().is_some() {
        if !args.submodules
            && args.rev.is_none()
            && args.r#ref.is_none()
            && let Some(local) = resolve_local_path(&args.url)
            && let Some(res) =
                fetch_local_git_in_place(path_info_service, name, &local, args).await?
        {
            return Ok(res);
        }

        let (_tmp, ingest_target, checkout_meta) = prepare_git_checkout(args).await?;
        let scan = scan_and_hash_path(ingest_target.clone(), vec![], DiskExtraHash::None)
            .await
            .map_err(FetcherError::Io)?;

        if let Some(exp_nar_sha256) = args.exp_nar_sha256
            && exp_nar_sha256 != scan.nar_sha256
        {
            let fallback_url =
                Url::parse(&args.url).unwrap_or_else(|_| Url::parse("file:///git").unwrap());
            return Err(FetcherError::hash_mismatch(
                fallback_url,
                NixHash::Sha256(exp_nar_sha256),
                NixHash::Sha256(scan.nar_sha256),
            ));
        }

        let ca_hash = CAHash::Nar(NixHash::Sha256(scan.nar_sha256));
        let store_path = build_ca_path(
            name,
            true,
            &ca_hash.hash(),
            [],
            false,
        )
        .to_owned();

        let path_meta = PathMetadata {
            store_path: store_path.clone(),
            references: vec![],
            nar_size: scan.nar_size,
            nar_sha256: scan.nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(ca_hash.clone()),
        };

        if path_info_service
            .has(*store_path.digest())
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
        {
            return Ok(GitFetchResult {
                store_path,
                path_info: path_meta,
                rev: checkout_meta.rev,
                short_rev: checkout_meta.short_rev,
                rev_count: checkout_meta.rev_count,
                last_modified: checkout_meta.last_modified,
                last_modified_date: checkout_meta.last_modified_date,
                submodules: checkout_meta.submodules,
                dirty: checkout_meta.dirty,
            });
        }

        if let Some(registered) = path_info_service
            .put_from_disk(path_meta.clone(), ingest_target.clone(), DiskTransferMode::Move)
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
        {
            return Ok(GitFetchResult {
                store_path,
                path_info: registered,
                rev: checkout_meta.rev,
                short_rev: checkout_meta.short_rev,
                rev_count: checkout_meta.rev_count,
                last_modified: checkout_meta.last_modified,
                last_modified_date: checkout_meta.last_modified_date,
                submodules: checkout_meta.submodules,
                dirty: checkout_meta.dirty,
            });
        }

        let node = snix_castore::import::fs::ingest_path::<_, _, _, &[u8]>(
            blob_engine,
            directory_service,
            &ingest_target,
            None,
        )
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e.to_string())))?;

        let pi = PathInfo {
            store_path: store_path.clone(),
            node,
            references: vec![],
            nar_size: scan.nar_size,
            nar_sha256: scan.nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(ca_hash),
        };
        let pi = path_info_service
            .put(pi)
            .await
            .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

        return Ok(GitFetchResult {
            store_path,
            path_info: pi.into_metadata(),
            rev: checkout_meta.rev,
            short_rev: checkout_meta.short_rev,
            rev_count: checkout_meta.rev_count,
            last_modified: checkout_meta.last_modified,
            last_modified_date: checkout_meta.last_modified_date,
            submodules: checkout_meta.submodules,
            dirty: checkout_meta.dirty,
        });
    }

    let (node, ca_hash, nar_size, meta) =
        fetch_git_node(blob_engine, directory_service, nar_calculation_service, args).await?;

    let store_path = build_ca_path(
        name,
        ca_hash.mode() == CAHashMode::Nar,
        &ca_hash.hash(),
        [],
        false,
    )
    .to_owned();

    let path_info = PathInfo {
        store_path: store_path.clone(),
        node,
        references: vec![],
        nar_size,
        nar_sha256: meta.nar_sha256,
        signatures: vec![],
        deriver: None,
        ca: Some(ca_hash),
    };

    let path_info = path_info_service
        .put(path_info)
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?;

    Ok(GitFetchResult {
        store_path,
        path_info: path_info.into_metadata(),
        rev: meta.rev,
        short_rev: meta.short_rev,
        rev_count: meta.rev_count,
        last_modified: meta.last_modified,
        last_modified_date: meta.last_modified_date,
        submodules: meta.submodules,
        dirty: meta.dirty,
    })
}

#[derive(serde::Serialize, serde::Deserialize)]
struct GitTreeCacheEntry {
    nar_size: u64,
    nar_sha256: String,
}

fn git_tree_cache_path() -> Option<PathBuf> {
    if std::env::var_os("SUDO_USER").is_some() {
        return None;
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("rnix").join("git-tree-nar-v2.json"));
    }
    let home = std::env::var_os("HOME").filter(|s| !s.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".cache")
            .join("rnix")
            .join("git-tree-nar-v2.json"),
    )
}

fn load_git_tree_cache() -> BTreeMap<String, GitTreeCacheEntry> {
    let Some(path) = git_tree_cache_path() else {
        return BTreeMap::new();
    };
    let Ok(data) = std::fs::read(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

fn store_git_tree_cache(tree_oid: &str, nar_size: u64, nar_sha256: [u8; 32]) {
    let Some(path) = git_tree_cache_path() else {
        return;
    };
    let mut cache = load_git_tree_cache();
    if cache.len() > 256 {
        cache.clear();
    }
    cache.insert(
        tree_oid.to_string(),
        GitTreeCacheEntry {
            nar_size,
            nar_sha256: data_encoding::HEXLOWER.encode(&nar_sha256),
        },
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if let Ok(bytes) = serde_json::to_vec(&cache)
        && std::fs::write(&tmp, bytes).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

struct NarHashSizeWriter {
    digester: Sha256Digester,
    size: u64,
}

impl Write for NarHashSizeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.digester.update(buf);
        self.size += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct GitDirTree {
    entries: BTreeMap<Vec<u8>, GitTreeEntry>,
}

enum GitTreeEntry {
    Dir(GitDirTree),
    File {
        src: PathBuf,
        size: u64,
        executable: bool,
    },
    Symlink {
        target: Vec<u8>,
    },
}

fn insert_git_tree_entry(root: &mut GitDirTree, rel_bytes: &[u8], entry: GitTreeEntry) {
    let mut parts = rel_bytes.split(|&b| b == b'/').filter(|p| !p.is_empty());
    let Some(mut prev) = parts.next() else {
        return;
    };
    let mut cur = root;
    for part in parts {
        let next = cur
            .entries
            .entry(prev.to_vec())
            .or_insert_with(|| GitTreeEntry::Dir(GitDirTree::default()));
        if let GitTreeEntry::Dir(ref mut d) = *next {
            cur = d;
        } else {
            return;
        }
        prev = part;
    }
    cur.entries.insert(prev.to_vec(), entry);
}

const GIT_NAR_IO_BUF_SIZE: usize = 256 * 1024;
const GIT_NAR_BATCH_FILES: usize = 128;
const GIT_PARALLEL_NAR_FILE_THRESHOLD: usize = 16;

fn collect_git_small_files<'a>(dir: &'a GitDirTree, out: &mut Vec<(&'a Path, u64)>, regular: &mut usize) {
    for entry in dir.entries.values() {
        match entry {
            GitTreeEntry::Dir(sub) => collect_git_small_files(sub, out, regular),
            GitTreeEntry::Symlink { .. } => {}
            GitTreeEntry::File { src, size, .. } => {
                *regular += 1;
                if *size > 0 && *size <= GIT_NAR_IO_BUF_SIZE as u64 {
                    out.push((src.as_path(), *size));
                }
            }
        }
    }
}

fn read_git_small_file(src: &Path, size: u64) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(src)?;
    let target = size as usize;
    let mut buf = vec![0u8; target];
    let mut pos = 0usize;
    while pos < target {
        let n = std::io::Read::read(&mut f, &mut buf[pos..])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("file '{}' truncated while hashing git tree", src.display()),
            ));
        }
        pos += n;
    }
    Ok(buf)
}

struct GitSmallBatchReader<'a> {
    files: &'a [(&'a Path, u64)],
    cursor: usize,
    batch_start: usize,
    batch: Vec<std::io::Result<Vec<u8>>>,
}

impl<'a> GitSmallBatchReader<'a> {
    fn new(files: &'a [(&'a Path, u64)]) -> Self {
        Self {
            files,
            cursor: 0,
            batch_start: 0,
            batch: Vec::new(),
        }
    }

    fn take_next(&mut self) -> std::io::Result<Vec<u8>> {
        let idx = self.cursor;
        self.cursor += 1;
        let rel = idx.wrapping_sub(self.batch_start);
        if rel >= self.batch.len() {
            self.batch.clear();
            self.batch_start = idx;
            let end = (idx + GIT_NAR_BATCH_FILES).min(self.files.len());
            let slice = &self.files[idx..end];
            if slice.len() >= 8 {
                let n_workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(1, 8)
                    .min(slice.len());
                let next_idx = std::sync::atomic::AtomicUsize::new(0);
                let slots: Vec<std::sync::Mutex<Option<std::io::Result<Vec<u8>>>>> =
                    (0..slice.len()).map(|_| std::sync::Mutex::new(None)).collect();
                std::thread::scope(|s| {
                    for _ in 0..n_workers {
                        let next_idx = &next_idx;
                        let slots = &slots;
                        s.spawn(move || {
                            loop {
                                let i =
                                    next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let Some(&(p, sz)) = slice.get(i) else {
                                    break;
                                };
                                let r = read_git_small_file(p, sz);
                                *slots[i].lock().unwrap() = Some(r);
                            }
                        });
                    }
                });
                self.batch = slots
                    .into_iter()
                    .map(|m| m.into_inner().unwrap().unwrap())
                    .collect();
            } else {
                self.batch = slice
                    .iter()
                    .map(|&(p, sz)| read_git_small_file(p, sz))
                    .collect();
            }
        }
        std::mem::replace(
            &mut self.batch[idx - self.batch_start],
            Err(std::io::Error::other("consumed")),
        )
    }
}

fn write_git_tree_to_nar<W: Write>(
    dir: &GitDirTree,
    nar_node: nix_compat::nar::writer::Node<'_, W>,
    io_buf: &mut [u8],
) -> std::io::Result<()> {
    let mut small_files = Vec::new();
    let mut regular = 0usize;
    collect_git_small_files(dir, &mut small_files, &mut regular);
    let mut small_reader = (regular >= GIT_PARALLEL_NAR_FILE_THRESHOLD && !small_files.is_empty())
        .then(|| GitSmallBatchReader::new(&small_files));
    write_git_tree_to_nar_inner(dir, nar_node, &mut small_reader, io_buf)
}

fn write_git_tree_to_nar_inner<W: Write>(
    dir: &GitDirTree,
    nar_node: nix_compat::nar::writer::Node<'_, W>,
    small_reader: &mut Option<GitSmallBatchReader<'_>>,
    io_buf: &mut [u8],
) -> std::io::Result<()> {
    let mut nar_dir = nar_node.directory()?;
    for (name, entry) in &dir.entries {
        let child = nar_dir.entry(name)?;
        match entry {
            GitTreeEntry::Dir(sub) => {
                write_git_tree_to_nar_inner(sub, child, small_reader, io_buf)?;
            }
            GitTreeEntry::Symlink { target } => child.symlink(target)?,
            GitTreeEntry::File {
                src,
                size,
                executable,
            } => {
                if *size > 0
                    && *size <= GIT_NAR_IO_BUF_SIZE as u64
                    && let Some(sr) = small_reader.as_mut()
                {
                    let data = sr.take_next()?;
                    let (w, manual) = child.file_manual_write(*executable, *size)?;
                    w.write_all(&data)?;
                    manual.close(w)?;
                    continue;
                }
                let (w, manual) = child.file_manual_write(*executable, *size)?;
                let mut f = std::fs::File::open(src)?;
                let mut remaining = *size;
                while remaining > 0 {
                    let max_read = io_buf.len().min(remaining as usize);
                    let n = std::io::Read::read(&mut f, &mut io_buf[..max_read])?;
                    if n == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            format!("file '{}' truncated while hashing git tree", src.display()),
                        ));
                    }
                    w.write_all(&io_buf[..n])?;
                    remaining -= n as u64;
                }
                manual.close(w)?;
            }
        }
    }
    nar_dir.close()?;
    Ok(())
}

fn copy_git_tree_to_dir(dir: &GitDirTree, dst: &Path) -> std::io::Result<()> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dst)?;
    for (name, entry) in &dir.entries {
        let target = dst.join(OsStr::from_bytes(name));
        match entry {
            GitTreeEntry::Dir(sub) => copy_git_tree_to_dir(sub, &target)?,
            GitTreeEntry::Symlink { target: link_bytes } => {
                std::os::unix::fs::symlink(OsStr::from_bytes(link_bytes), &target)?;
            }
            GitTreeEntry::File {
                src, executable, ..
            } => {
                std::fs::copy(src, &target)?;
                let mode = if *executable { 0o755 } else { 0o644 };
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode))?;
            }
        }
    }
    Ok(())
}

async fn fetch_local_git_in_place<PS: PathInfoService>(
    path_info_service: &PS,
    name: &StorePathName,
    local: &Path,
    args: &GitFetchArgs,
) -> Result<Option<GitFetchResult>, FetcherError> {
    let local_for_inproc = local.to_path_buf();
    let shallow_flag = args.shallow;
    if let Ok(Some(snap)) = tokio::task::spawn_blocking(move || {
        git_inproc::inspect_local_git_inproc(&local_for_inproc, shallow_flag)
    })
    .await
    {
        return fetch_local_git_from_inproc(path_info_service, name, local, args, snap).await;
    }

    let (status_res, log_res, count_res, ls_res) = tokio::join!(
        run_git(Some(local), &["status", "--porcelain", "-uno"]),
        run_git(Some(local), &["log", "-1", "--format=%H%n%T%n%ct", "HEAD"]),
        async {
            if args.shallow {
                Ok("0".to_string())
            } else {
                run_git(Some(local), &["rev-list", "--count", "HEAD"]).await
            }
        },
        run_git_bytes(Some(local), &["ls-files", "--stage", "-z"])
    );

    let (Ok(status), Ok(log_out)) = (status_res, log_res) else {
        return Ok(None);
    };
    let mut lines = log_out.lines();
    let (Some(head_rev), Some(tree_oid), Some(ct_str)) = (lines.next(), lines.next(), lines.next())
    else {
        return Ok(None);
    };
    let head_commit_time = ct_str.trim().parse::<i64>().unwrap_or(0);
    let dirty = !status.is_empty();
    if !dirty && args.export_ignore {
        // Defer clean exportIgnore repos to `git archive` so directory-level `.gitattributes` rules match git exactly.
        return Ok(None);
    }
    let rev = if dirty {
        "0000000000000000000000000000000000000000".to_string()
    } else {
        head_rev.trim().to_string()
    };
    let short_rev: String = rev.chars().take(7).collect();
    let rev_count = if dirty || args.shallow {
        0
    } else {
        count_res
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
    };

    // Fast path: clean repo with cached (tree_oid -> nar_size, nar_sha256) already in local store.
    if !dirty && !args.export_ignore {
        let tree_oid_trimmed = tree_oid.trim();
        let cache_hit = tokio::task::spawn_blocking({
            let key = tree_oid_trimmed.to_string();
            move || {
                let cache = load_git_tree_cache();
                cache.get(&key).and_then(|e| {
                    let bytes = data_encoding::HEXLOWER.decode(e.nar_sha256.as_bytes()).ok()?;
                    let sha: [u8; 32] = bytes.try_into().ok()?;
                    Some((e.nar_size, sha))
                })
            }
        })
        .await
        .ok()
        .flatten();

        if let Some((nar_size, nar_sha256)) = cache_hit {
            if let Some(exp) = args.exp_nar_sha256
                && exp != nar_sha256
            {
                let fallback_url =
                    Url::parse(&args.url).unwrap_or_else(|_| Url::parse("file:///git").unwrap());
                return Err(FetcherError::hash_mismatch(
                    fallback_url,
                    NixHash::Sha256(exp),
                    NixHash::Sha256(nar_sha256),
                ));
            }
            let ca_hash = CAHash::Nar(NixHash::Sha256(nar_sha256));
            let store_path =
                build_ca_path(name, true, &ca_hash.hash(), [], false).to_owned();
            if path_info_service
                .has(*store_path.digest())
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
            {
                let path_meta = PathMetadata {
                    store_path: store_path.clone(),
                    references: vec![],
                    nar_size,
                    nar_sha256,
                    signatures: vec![],
                    deriver: None,
                    ca: Some(ca_hash),
                };
                return Ok(Some(GitFetchResult {
                    store_path,
                    path_info: path_meta,
                    rev,
                    short_rev,
                    rev_count,
                    last_modified: head_commit_time,
                    last_modified_date: format_nix_timestamp(head_commit_time),
                    submodules: false,
                    dirty: false,
                }));
            }
        }
    }

    // Reuse `git ls-files --stage -z` output collected in parallel above (zero /tmp copy).
    let staged = ls_res?;
    let mut entries: Vec<(&[u8], &[u8])> = Vec::new();
    let mut seen_paths = std::collections::HashSet::<&[u8]>::new();
    for rec in staged.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let header = &rec[..tab_pos];
        let rel = &rec[tab_pos + 1..];
        let mode = header.split(|&b| b == b' ').next().unwrap_or(b"");
        if seen_paths.insert(rel) {
            entries.push((mode, rel));
        }
    }

    let ignored = if args.export_ignore {
        let rel_only: Vec<&[u8]> = entries.iter().map(|(_, r)| *r).collect();
        collect_export_ignored_paths(local, &rel_only).await?
    } else {
        std::collections::HashSet::new()
    };

    let local_owned = local.to_path_buf();
    let tree_oid_owned = tree_oid.trim().to_string();
    let owned_entries: Vec<(Vec<u8>, Vec<u8>)> = entries
        .into_iter()
        .filter(|(_, rel)| !ignored.contains(*rel))
        .map(|(m, r)| (m.to_vec(), r.to_vec()))
        .collect();
    let can_cache = !dirty && !args.export_ignore;

    let (tree, nar_size, nar_sha256, max_dirty_mtime) = tokio::task::spawn_blocking(
        move || -> std::io::Result<(GitDirTree, u64, [u8; 32], i64)> {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::PermissionsExt;

            let mut root = GitDirTree::default();
            let mut max_mtime: i64 = 0;

            for (mode, rel_bytes) in owned_entries {
                let rel = Path::new(OsStr::from_bytes(&rel_bytes));
                let src = local_owned.join(rel);
                if mode == b"160000" {
                    // C++ Nix represents unfetched gitlink submodules (submodules == false) as empty directories
                    // in the NAR (unless removed in a dirty working tree).
                    if !dirty || std::fs::symlink_metadata(&src).is_ok() {
                        insert_git_tree_entry(
                            &mut root,
                            &rel_bytes,
                            GitTreeEntry::Dir(GitDirTree::default()),
                        );
                    }
                    continue;
                }
                let meta = match std::fs::symlink_metadata(&src) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                if meta.is_dir() {
                    continue;
                }
                if dirty
                    && let Ok(mtime) = meta.modified()
                    && let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH)
                {
                    max_mtime = max_mtime.max(dur.as_secs() as i64);
                }
                if meta.file_type().is_symlink() {
                    let target = std::fs::read_link(&src)?;
                    insert_git_tree_entry(
                        &mut root,
                        &rel_bytes,
                        GitTreeEntry::Symlink {
                            target: target.as_os_str().as_bytes().to_vec(),
                        },
                    );
                } else if meta.is_file() {
                    let executable = if dirty {
                        is_nix_executable(meta.permissions().mode())
                    } else {
                        mode == b"100755"
                    };
                    insert_git_tree_entry(
                        &mut root,
                        &rel_bytes,
                        GitTreeEntry::File {
                            src,
                            size: meta.len(),
                            executable,
                        },
                    );
                }
            }

            let mut writer = NarHashSizeWriter {
                digester: Sha256Digester::new(),
                size: 0,
            };
            let mut io_buf = vec![0u8; 256 * 1024];
            {
                let mut bw = std::io::BufWriter::with_capacity(256 * 1024, &mut writer);
                let nar_node = nix_compat::nar::writer::open(&mut bw)?;
                write_git_tree_to_nar(&root, nar_node, &mut io_buf)?;
                bw.flush()?;
            }
            let sha: [u8; 32] = writer.digester.finalize().into();
            if can_cache {
                store_git_tree_cache(&tree_oid_owned, writer.size, sha);
            }
            Ok((root, writer.size, sha, max_mtime))
        },
    )
    .await
    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
    .map_err(FetcherError::Io)?;

    if let Some(exp) = args.exp_nar_sha256
        && exp != nar_sha256
    {
        let fallback_url =
            Url::parse(&args.url).unwrap_or_else(|_| Url::parse("file:///git").unwrap());
        return Err(FetcherError::hash_mismatch(
            fallback_url,
            NixHash::Sha256(exp),
            NixHash::Sha256(nar_sha256),
        ));
    }

    let last_modified = if dirty {
        head_commit_time.max(max_dirty_mtime)
    } else {
        head_commit_time
    };
    let ca_hash = CAHash::Nar(NixHash::Sha256(nar_sha256));
    let store_path = build_ca_path(name, true, &ca_hash.hash(), [], false).to_owned();
    let path_meta = PathMetadata {
        store_path: store_path.clone(),
        references: vec![],
        nar_size,
        nar_sha256,
        signatures: vec![],
        deriver: None,
        ca: Some(ca_hash),
    };

    if path_info_service
        .has(*store_path.digest())
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
    {
        return Ok(Some(GitFetchResult {
            store_path,
            path_info: path_meta,
            rev,
            short_rev,
            rev_count,
            last_modified,
            last_modified_date: format_nix_timestamp(last_modified),
            submodules: false,
            dirty,
        }));
    }

    // Store miss: stage only the tracked files into a temp dir and move directly into store.
    let tmp = tempfile::tempdir().map_err(FetcherError::Io)?;
    let export_dir = tmp.path().join("export");
    let export_clone = export_dir.clone();
    tokio::task::spawn_blocking(move || copy_git_tree_to_dir(&tree, &export_clone))
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
        .map_err(FetcherError::Io)?;

    if let Some(registered) = path_info_service
        .put_from_disk(path_meta.clone(), export_dir, DiskTransferMode::Move)
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
    {
        return Ok(Some(GitFetchResult {
            store_path,
            path_info: registered,
            rev,
            short_rev,
            rev_count,
            last_modified,
            last_modified_date: format_nix_timestamp(last_modified),
            submodules: false,
            dirty,
        }));
    }

    // Fallback: let the existing path handle non-disk-transfer stores.
    Ok(None)
}

async fn fetch_local_git_from_inproc<PS: PathInfoService>(
    path_info_service: &PS,
    name: &StorePathName,
    local: &Path,
    args: &GitFetchArgs,
    snap: git_inproc::InProcGitSnapshot,
) -> Result<Option<GitFetchResult>, FetcherError> {
    let dirty = snap.dirty;
    if !dirty && args.export_ignore {
        // Defer clean exportIgnore repos to `git archive` so directory-level `.gitattributes` rules match git exactly.
        return Ok(None);
    }
    let rev = if dirty {
        "0000000000000000000000000000000000000000".to_string()
    } else {
        snap.head_rev
    };
    let short_rev: String = rev.chars().take(7).collect();
    let rev_count = snap.rev_count;
    let head_commit_time = snap.head_commit_time;

    if !dirty && !args.export_ignore {
        let tree_oid_owned = snap.tree_oid.clone();
        let cache_hit = tokio::task::spawn_blocking(move || {
            let cache = load_git_tree_cache();
            cache.get(&tree_oid_owned).and_then(|e| {
                let bytes = data_encoding::HEXLOWER.decode(e.nar_sha256.as_bytes()).ok()?;
                let sha: [u8; 32] = bytes.try_into().ok()?;
                Some((e.nar_size, sha))
            })
        })
        .await
        .ok()
        .flatten();

        if let Some((nar_size, nar_sha256)) = cache_hit {
            if let Some(exp) = args.exp_nar_sha256
                && exp != nar_sha256
            {
                let fallback_url =
                    Url::parse(&args.url).unwrap_or_else(|_| Url::parse("file:///git").unwrap());
                return Err(FetcherError::hash_mismatch(
                    fallback_url,
                    NixHash::Sha256(exp),
                    NixHash::Sha256(nar_sha256),
                ));
            }
            let ca_hash = CAHash::Nar(NixHash::Sha256(nar_sha256));
            let store_path =
                build_ca_path(name, true, &ca_hash.hash(), [], false).to_owned();
            if path_info_service
                .has(*store_path.digest())
                .await
                .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
            {
                let path_meta = PathMetadata {
                    store_path: store_path.clone(),
                    references: vec![],
                    nar_size,
                    nar_sha256,
                    signatures: vec![],
                    deriver: None,
                    ca: Some(ca_hash),
                };
                return Ok(Some(GitFetchResult {
                    store_path,
                    path_info: path_meta,
                    rev,
                    short_rev,
                    rev_count,
                    last_modified: head_commit_time,
                    last_modified_date: format_nix_timestamp(head_commit_time),
                    submodules: false,
                    dirty: false,
                }));
            }
        }
    }

    let ignored: std::collections::HashSet<Vec<u8>> = if args.export_ignore {
        let rel_only: Vec<&[u8]> = snap.entries.iter().map(|e| e.rel_path.as_slice()).collect();
        collect_export_ignored_paths(local, &rel_only)
            .await?
            .into_iter()
            .collect()
    } else {
        std::collections::HashSet::new()
    };

    let local_owned = local.to_path_buf();
    let tree_oid_owned = snap.tree_oid.clone();
    let can_cache = !dirty && !args.export_ignore;
    let last_modified = if dirty {
        head_commit_time.max(snap.max_dirty_mtime)
    } else {
        head_commit_time
    };
    let entries = snap.entries;

    let (tree, nar_size, nar_sha256) = tokio::task::spawn_blocking(
        move || -> std::io::Result<(GitDirTree, u64, [u8; 32])> {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;

            let mut root = GitDirTree::default();
            for item in entries {
                if ignored.contains(&item.rel_path) {
                    continue;
                }
                if item.gitlink {
                    if !dirty || item.exists {
                        insert_git_tree_entry(
                            &mut root,
                            &item.rel_path,
                            GitTreeEntry::Dir(GitDirTree::default()),
                        );
                    }
                    continue;
                }
                if !item.exists {
                    continue;
                }
                if item.symlink {
                    let target = match item.symlink_target {
                        Some(t) => t,
                        None => {
                            let rel = Path::new(OsStr::from_bytes(&item.rel_path));
                            std::fs::read_link(local_owned.join(rel))?
                                .as_os_str()
                                .as_bytes()
                                .to_vec()
                        }
                    };
                    insert_git_tree_entry(
                        &mut root,
                        &item.rel_path,
                        GitTreeEntry::Symlink { target },
                    );
                } else if item.regular {
                    let src = local_owned.join(Path::new(OsStr::from_bytes(&item.rel_path)));
                    insert_git_tree_entry(
                        &mut root,
                        &item.rel_path,
                        GitTreeEntry::File {
                            src,
                            size: item.size,
                            executable: item.executable,
                        },
                    );
                }
            }

            let mut writer = NarHashSizeWriter {
                digester: Sha256Digester::new(),
                size: 0,
            };
            let mut io_buf = vec![0u8; 256 * 1024];
            {
                let mut bw = std::io::BufWriter::with_capacity(256 * 1024, &mut writer);
                let nar_node = nix_compat::nar::writer::open(&mut bw)?;
                write_git_tree_to_nar(&root, nar_node, &mut io_buf)?;
                bw.flush()?;
            }
            let sha: [u8; 32] = writer.digester.finalize().into();
            if can_cache {
                store_git_tree_cache(&tree_oid_owned, writer.size, sha);
            }
            Ok((root, writer.size, sha))
        },
    )
    .await
    .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
    .map_err(FetcherError::Io)?;

    if let Some(exp) = args.exp_nar_sha256
        && exp != nar_sha256
    {
        let fallback_url =
            Url::parse(&args.url).unwrap_or_else(|_| Url::parse("file:///git").unwrap());
        return Err(FetcherError::hash_mismatch(
            fallback_url,
            NixHash::Sha256(exp),
            NixHash::Sha256(nar_sha256),
        ));
    }

    let ca_hash = CAHash::Nar(NixHash::Sha256(nar_sha256));
    let store_path = build_ca_path(name, true, &ca_hash.hash(), [], false).to_owned();
    let path_meta = PathMetadata {
        store_path: store_path.clone(),
        references: vec![],
        nar_size,
        nar_sha256,
        signatures: vec![],
        deriver: None,
        ca: Some(ca_hash),
    };

    if path_info_service
        .has(*store_path.digest())
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
    {
        return Ok(Some(GitFetchResult {
            store_path,
            path_info: path_meta,
            rev,
            short_rev,
            rev_count,
            last_modified,
            last_modified_date: format_nix_timestamp(last_modified),
            submodules: false,
            dirty,
        }));
    }

    let tmp = tempfile::tempdir().map_err(FetcherError::Io)?;
    let export_dir = tmp.path().join("export");
    let export_clone = export_dir.clone();
    tokio::task::spawn_blocking(move || copy_git_tree_to_dir(&tree, &export_clone))
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
        .map_err(FetcherError::Io)?;

    if let Some(registered) = path_info_service
        .put_from_disk(path_meta.clone(), export_dir, DiskTransferMode::Move)
        .await
        .map_err(|e| FetcherError::Io(std::io::Error::other(e)))?
    {
        return Ok(Some(GitFetchResult {
            store_path,
            path_info: registered,
            rev,
            short_rev,
            rev_count,
            last_modified,
            last_modified_date: format_nix_timestamp(last_modified),
            submodules: false,
            dirty,
        }));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dirty_local_git_last_modified_is_deterministic_across_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();

        let git_ok = |args: &[&str], envs: &[(&str, &str)]| {
            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(&repo_dir).args(args);
            for (k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        git_ok(&["init", "--quiet"], &[]);
        git_ok(&["config", "user.name", "RNIX Test"], &[]);
        git_ok(&["config", "user.email", "test@example.com"], &[]);
        std::fs::write(repo_dir.join("a.txt"), "initial\n").unwrap();
        git_ok(&["add", "a.txt"], &[]);
        git_ok(
            &["commit", "--quiet", "-m", "initial"],
            &[
                ("GIT_AUTHOR_DATE", "1700000000 +0000"),
                ("GIT_COMMITTER_DATE", "1700000000 +0000"),
            ],
        );

        // Dirty the tracked file so `dirty == true`.
        std::fs::write(repo_dir.join("a.txt"), "modified\n").unwrap();

        let args = GitFetchArgs {
            url: format!("file://{}", repo_dir.display()),
            rev: None,
            r#ref: None,
            submodules: false,
            shallow: false,
            all_refs: false,
            export_ignore: false,
            exp_nar_sha256: None,
        };

        let (_tmp1, _dir1, meta1) = prepare_git_checkout(&args).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let (_tmp2, _dir2, meta2) = prepare_git_checkout(&args).await.unwrap();

        assert!(meta1.dirty);
        assert!(meta2.dirty);
        assert!(meta1.last_modified >= 1_700_000_000);
        assert_eq!(meta1.last_modified, meta2.last_modified);
        assert_eq!(meta1.last_modified_date, meta2.last_modified_date);
    }

    fn init_test_repo(repo_dir: &Path) {
        std::fs::create_dir_all(repo_dir).unwrap();
        let git_ok = |args: &[&str], envs: &[(&str, &str)]| {
            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(repo_dir).args(args);
            for (k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git_ok(&["init", "--quiet"], &[]);
        git_ok(&["config", "user.name", "RNIX Test"], &[]);
        git_ok(&["config", "user.email", "test@example.com"], &[]);
    }

    fn run_git_test(repo_dir: &Path, args: &[&str], envs: &[(&str, &str)]) {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(repo_dir).args(args);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn inproc_git_clean_untracked_dirty_staged_deleted_packed_v4_and_gitlink() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        init_test_repo(&repo);

        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::write(repo.join("a.txt"), "hello world\n").unwrap();
        std::fs::write(repo.join("sub/script.sh"), "#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(
            repo.join("sub/script.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink("a.txt", repo.join("link.txt")).unwrap();
        run_git_test(&repo, &["add", "."], &[]);
        run_git_test(
            &repo,
            &["commit", "--quiet", "-m", "c1"],
            &[
                ("GIT_AUTHOR_DATE", "1700000000 +0000"),
                ("GIT_COMMITTER_DATE", "1700000000 +0000"),
            ],
        );

        // Second commit + delta target + packed repo
        std::fs::write(repo.join("a.txt"), "hello world v2\nextra line for delta\n").unwrap();
        std::fs::write(repo.join("b.txt"), "second file\n").unwrap();
        run_git_test(&repo, &["add", "."], &[]);
        run_git_test(
            &repo,
            &["commit", "--quiet", "-m", "c2"],
            &[
                ("GIT_AUTHOR_DATE", "1700000100 +0000"),
                ("GIT_COMMITTER_DATE", "1700000100 +0000"),
            ],
        );

        // Repack into v2 pack + packed-refs
        run_git_test(&repo, &["gc", "--quiet", "--aggressive"], &[]);

        let snap1 = git_inproc::inspect_local_git_inproc(&repo, false).expect("clean packed v2");
        assert!(!snap1.dirty);
        assert_eq!(snap1.rev_count, 2);
        assert_eq!(snap1.head_commit_time, 1_700_000_100);
        assert_eq!(snap1.entries.len(), 4);

        // Untracked-only file MUST NOT mark repo dirty (matching C++ Nix 2.35+)
        std::fs::write(repo.join("untracked.tmp"), "ignore me\n").unwrap();
        let snap_untracked =
            git_inproc::inspect_local_git_inproc(&repo, false).expect("untracked still clean");
        assert!(!snap_untracked.dirty);
        assert_eq!(snap_untracked.rev_count, 2);
        assert_eq!(snap_untracked.entries.len(), 4);
        std::fs::remove_file(repo.join("untracked.tmp")).unwrap();

        // Index version 4
        run_git_test(&repo, &["update-index", "--index-version", "4"], &[]);
        let snap_v4 = git_inproc::inspect_local_git_inproc(&repo, false).expect("index v4");
        assert!(!snap_v4.dirty);
        assert_eq!(snap_v4.rev_count, 2);
        assert_eq!(snap_v4.head_rev, snap1.head_rev);
        assert_eq!(snap_v4.tree_oid, snap1.tree_oid);

        // Modified tracked file -> dirty
        std::fs::write(repo.join("b.txt"), "dirty modification\n").unwrap();
        let snap_mod = git_inproc::inspect_local_git_inproc(&repo, false).expect("modified dirty");
        assert!(snap_mod.dirty);
        assert_eq!(snap_mod.rev_count, 0);

        // Restore b.txt -> clean again
        run_git_test(&repo, &["checkout", "--", "b.txt"], &[]);
        assert!(!git_inproc::inspect_local_git_inproc(&repo, false).unwrap().dirty);

        // Staged addition -> dirty (worktree == index, but index != HEAD)
        std::fs::write(repo.join("staged.txt"), "staged\n").unwrap();
        run_git_test(&repo, &["add", "staged.txt"], &[]);
        let snap_staged = git_inproc::inspect_local_git_inproc(&repo, false).expect("staged dirty");
        assert!(snap_staged.dirty);
        assert!(snap_staged.entries.iter().any(|e| e.rel_path == b"staged.txt"));

        // Unstage staged.txt -> back to clean
        run_git_test(&repo, &["reset", "--quiet", "HEAD", "staged.txt"], &[]);
        std::fs::remove_file(repo.join("staged.txt")).unwrap();
        assert!(!git_inproc::inspect_local_git_inproc(&repo, false).unwrap().dirty);

        // Deleted tracked file -> dirty
        std::fs::remove_file(repo.join("b.txt")).unwrap();
        let snap_del = git_inproc::inspect_local_git_inproc(&repo, false).expect("deleted dirty");
        assert!(snap_del.dirty);
        let b_entry = snap_del.entries.iter().find(|e| e.rel_path == b"b.txt").unwrap();
        assert!(!b_entry.exists);

        // Gitlink 160000 entry without nested .git stays clean
        run_git_test(&repo, &["checkout", "--", "b.txt"], &[]);
        let oid_hex = snap1.head_rev.clone();
        run_git_test(
            &repo,
            &["update-index", "--add", "--cacheinfo", &format!("160000,{oid_hex},submod")],
            &[],
        );
        run_git_test(
            &repo,
            &["commit", "--quiet", "-m", "gitlink"],
            &[
                ("GIT_AUTHOR_DATE", "1700000200 +0000"),
                ("GIT_COMMITTER_DATE", "1700000200 +0000"),
            ],
        );
        std::fs::create_dir_all(repo.join("submod")).unwrap();
        let snap_gl = git_inproc::inspect_local_git_inproc(&repo, false).expect("gitlink clean");
        assert!(!snap_gl.dirty);
        assert_eq!(snap_gl.rev_count, 3);
        let gl_entry = snap_gl.entries.iter().find(|e| e.rel_path == b"submod").unwrap();
        assert!(gl_entry.gitlink);
        assert!(gl_entry.exists);
    }

    #[test]
    fn inproc_git_parallel_worktree_and_nar_hash_80_files() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo80");
        init_test_repo(&repo);

        for i in 0..80usize {
            let sub = repo.join(format!("dir{}", i % 4));
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join(format!("f{i:02}.txt")), format!("content-{i}\n")).unwrap();
        }
        run_git_test(&repo, &["add", "."], &[]);
        run_git_test(
            &repo,
            &["commit", "--quiet", "-m", "80"],
            &[
                ("GIT_AUTHOR_DATE", "1700000300 +0000"),
                ("GIT_COMMITTER_DATE", "1700000300 +0000"),
            ],
        );

        let snap = git_inproc::inspect_local_git_inproc(&repo, false).expect("parallel 80 files");
        assert!(!snap.dirty);
        assert_eq!(snap.entries.len(), 80);

        let mut root = GitDirTree::default();
        for item in &snap.entries {
            let rel = Path::new(std::ffi::OsStr::from_bytes(&item.rel_path));
            insert_git_tree_entry(
                &mut root,
                &item.rel_path,
                GitTreeEntry::File {
                    src: repo.join(rel),
                    size: item.size,
                    executable: item.executable,
                },
            );
        }
        let mut w = NarHashSizeWriter {
            digester: Sha256Digester::new(),
            size: 0,
        };
        let mut io_buf = vec![0u8; 256 * 1024];
        {
            let mut bw = std::io::BufWriter::new(&mut w);
            let node = nix_compat::nar::writer::open(&mut bw).unwrap();
            write_git_tree_to_nar(&root, node, &mut io_buf).unwrap();
            bw.flush().unwrap();
        }
        let got_sha: [u8; 32] = w.digester.finalize().into();

        let export = tmp.path().join("export");
        copy_git_tree_to_dir(&root, &export).unwrap();
        let disk_hash = snix_store::nar::compute_fs_hash(
            &export,
            snix_store::nar::FsHashMode::Recursive,
            nix_compat::nixhash::HashAlgo::Sha256,
        )
        .unwrap();
        assert_eq!(disk_hash.digest_as_bytes(), &got_sha);
    }
}
