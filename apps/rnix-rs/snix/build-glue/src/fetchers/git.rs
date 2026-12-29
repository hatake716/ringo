//! Git repository fetcher compatible with `builtins.fetchGit` and `builtins.fetchTree { type = "git"; ... }`.

use std::path::{Path, PathBuf};
use tokio::process::Command;

use nix_compat::nixhash::{CAHash, CAHashMode, NixHash};
use nix_compat::store_path::{StorePath, StorePathName, build_ca_path};
use snix_castore::{Node, blob_engine::BlobEngine, directoryservice::DirectoryService};
use snix_store::{
    nar::{DiskExtraHash, NarCalculationService, scan_and_hash_path},
    path_info::{DiskTransferMode, PathInfo, PathMetadata},
    pathinfoservice::PathInfoService,
};
use url::Url;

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
        let status = run_git(Some(local), &["status", "--porcelain"]).await?;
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
}
