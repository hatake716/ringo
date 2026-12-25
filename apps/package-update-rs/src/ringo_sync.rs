//! Synchronize Ringo custom packages (`pkgs/`, `desktop/`, `apps/` and direct recipe assets)
//! together with the Ringo custom kernel boot module (`modules/boot.nix`, parameterized via
//! `ringo-install.json` and `sp-mode-overrides.json`) from the public upstream GitHub repository
//! (`https://github.com/hatake716/ringo`) while preserving machine-specific NixOS configuration
//! (`hardware-configuration.nix`, `ringo-install.json`, `sp-mode-overrides.json`, user-edited
//! `modules/*.nix`, `configuration.nix`, `flake.nix`, etc.).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tempfile::Builder as TempFileBuilder;
use url::Url;

use crate::http::ReqwestFetcher;
use crate::model::{https_url, version_key, UpdateError};
use crate::repo::{flake_diff, inventory, load_metadata, update_lock};

pub const DEFAULT_RINGO_REPO: &str = "https://github.com/hatake716/ringo";
pub const DEFAULT_RINGO_BRANCH: &str = "main";
pub const UPSTREAM_META_FILE: &str = ".ringo-upstream.json";
pub const MANAGED_LAYOUT_VERSION: u32 = 2;
pub const MAX_ARCHIVE_BYTES: usize = 256 * 1024 * 1024;

/// Top-level or nested directories owned by Ringo custom packages & desktop environment.
/// Mirrored cleanly from upstream (including upstream deletions/renames) without ever
/// touching user-edited NixOS configuration (`modules/*.nix` except `modules/boot.nix`,
/// `hardware-configuration.nix`, `ringo-install.json`, `sp-mode-overrides.json`,
/// `configuration.nix`, `flake.nix`).
pub const MANAGED_DIRS: &[&str] = &[
    "pkgs",
    "desktop",
    "apps",
    "vms/googlebook-os/graphics/virglrenderer",
];

/// Individual files owned by Ringo custom packages or the Ringo custom kernel boot setup.
/// `modules/boot.nix` keeps existing Ringo installs upgraded to the latest `linux-ringo`
/// kernel, `/dev/ntsync` udev rules, and initrd exclusions while honoring `ringo-install.json`.
pub const MANAGED_FILES: &[&str] = &[
    "modules/boot.nix",
    "restore/fan-studio/profiles.json",
    "docs/opencode-migration/files/opencode.template.json",
];

/// Required sentinel files that must exist in a valid upstream Ringo snapshot.
const REQUIRED_UPSTREAM_SENTINELS: &[&str] = &[
    "pkgs/default.nix",
    "pkgs/overlay.nix",
    "pkgs/update-config.json",
    "pkgs/sources.json",
    "desktop/ringo/default.nix",
    "apps/package-update-rs/Cargo.toml",
    "modules/boot.nix",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RingoUpstreamMeta {
    #[serde(rename = "schemaVersion", default = "default_schema_version")]
    pub schema_version: u32,
    pub repo: String,
    pub branch: String,
    #[serde(default)]
    pub rev: Option<String>,
    #[serde(rename = "syncedAt", skip_serializing_if = "Option::is_none", default)]
    pub synced_at: Option<String>,
    #[serde(rename = "managedLayoutVersion", skip_serializing_if = "Option::is_none", default)]
    pub managed_layout_version: Option<u32>,
}

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Default)]
pub struct SyncRingoOptions {
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub check_only: bool,
    pub force: bool,
    pub keep_flake_lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncRingoOutcome {
    SkippedDevRepo {
        repo: String,
    },
    Checked {
        repo: String,
        branch: String,
        current_rev: Option<String>,
        remote_rev: String,
        up_to_date: bool,
    },
    AlreadyUpToDate {
        repo: String,
        branch: String,
        rev: String,
    },
    Updated {
        repo: String,
        branch: String,
        previous_rev: Option<String>,
        rev: String,
        updated_paths: Vec<String>,
        preserved_locks: Vec<String>,
        flake_lock_synced: bool,
        flake_lock_diff: Option<String>,
        git_staged: bool,
    },
}

pub trait RingoUpstreamTransport: Send + Sync {
    fn resolve_head_rev<'a>(
        &'a self,
        repo: &'a str,
        branch: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, UpdateError>> + Send + 'a>>;

    fn fetch_snapshot<'a>(
        &'a self,
        repo: &'a str,
        branch: &'a str,
        rev: &'a str,
        dest_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<(), UpdateError>> + Send + 'a>>;
}

pub struct GitHubUpstreamTransport {
    fetcher: ReqwestFetcher,
}

impl GitHubUpstreamTransport {
    pub fn new() -> Result<Self, UpdateError> {
        Ok(Self {
            fetcher: ReqwestFetcher::new()?,
        })
    }
}

pub fn validate_branch(branch: &str) -> Result<&str, UpdateError> {
    if branch.is_empty()
        || branch.len() > 128
        || branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.contains("..")
        || branch.contains("//")
        || !branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(UpdateError::new(format!(
            "Invalid upstream branch name: {branch:?}"
        )));
    }
    Ok(branch)
}

pub fn validate_commit_sha(rev: &str) -> Result<&str, UpdateError> {
    if rev.len() != 40 || !rev.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(UpdateError::new(format!(
            "Invalid upstream commit SHA: {rev:?}"
        )));
    }
    Ok(rev)
}

pub fn normalize_repo_url(raw: &str) -> Result<String, UpdateError> {
    let trimmed = raw.trim().trim_end_matches('/');
    https_url(trimmed)?;
    Ok(trimmed.to_string())
}

/// If `repo` is a GitHub repository URL (`https://github.com/<owner>/<name>[.git]`),
/// returns its commit-pinned codeload tarball URL.
pub fn github_codeload_tarball_url(repo: &str, rev: &str) -> Option<String> {
    let parsed = Url::parse(repo).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let mut segs = parsed.path_segments()?.filter(|s| !s.is_empty());
    let owner = segs.next()?;
    let raw_name = segs.next()?;
    if segs.next().is_some() {
        return None;
    }
    let name = raw_name.strip_suffix(".git").unwrap_or(raw_name);
    let valid_seg = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_seg(owner) || !valid_seg(name) {
        return None;
    }
    Some(format!("https://codeload.github.com/{owner}/{name}/tar.gz/{rev}"))
}

fn parse_git_ls_remote_head(stdout: &str, branch: &str) -> Option<String> {
    let target_ref = format!("refs/heads/{branch}");
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let sha = parts.next()?;
        let ref_name = parts.next()?;
        if ref_name == target_ref {
            let lower = sha.to_ascii_lowercase();
            if validate_commit_sha(&lower).is_ok() {
                return Some(lower);
            }
        }
    }
    None
}

impl RingoUpstreamTransport for GitHubUpstreamTransport {
    fn resolve_head_rev<'a>(
        &'a self,
        repo: &'a str,
        branch: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, UpdateError>> + Send + 'a>> {
        Box::pin(async move {
            let repo_url = normalize_repo_url(repo)?;
            let branch_name = validate_branch(branch)?;
            let refspec = format!("refs/heads/{branch_name}");
            let output = Command::new("git")
                .args(["ls-remote", "--heads", &repo_url, &refspec])
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .map_err(|e| UpdateError::new(format!("Failed to execute git ls-remote: {e}")))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(UpdateError::with_detail(
                    format!("git ls-remote failed for {repo_url} ({branch_name})"),
                    stderr,
                ));
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            parse_git_ls_remote_head(&stdout, branch_name).ok_or_else(|| {
                UpdateError::new(format!(
                    "Upstream branch {branch_name:?} not found in {repo_url}"
                ))
            })
        })
    }

    fn fetch_snapshot<'a>(
        &'a self,
        repo: &'a str,
        branch: &'a str,
        rev: &'a str,
        dest_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<(), UpdateError>> + Send + 'a>> {
        Box::pin(async move {
            let repo_url = normalize_repo_url(repo)?;
            let branch_name = validate_branch(branch)?;
            let rev_sha = validate_commit_sha(rev)?;

            if let Some(tarball_url) = github_codeload_tarball_url(&repo_url, rev_sha) {
                fs::create_dir_all(dest_dir)?;
                let mut tar_cmd = tokio::process::Command::new("tar");
                tar_cmd
                    .args([
                        "--no-same-owner",
                        "--no-same-permissions",
                        "--strip-components=1",
                        "--anchored",
                        "--wildcards",
                        "--no-wildcards-match-slash",
                        "--ignore-failed-read",
                        "--exclude=.git",
                        "--exclude=target",
                        "--exclude=__pycache__",
                        "-xz",
                        "-C",
                    ])
                    .arg(dest_dir);
                for rel in MANAGED_DIRS.iter().chain(MANAGED_FILES.iter()) {
                    tar_cmd.arg(format!("*/{rel}"));
                }
                tar_cmd.arg("*/flake.lock");
                tar_cmd
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());

                let mut child = tar_cmd
                    .spawn()
                    .map_err(|e| UpdateError::new(format!("Failed to execute tar: {e}")))?;
                let mut stdin = child
                    .stdin
                    .take()
                    .ok_or_else(|| UpdateError::new("Failed to open tar stdin pipe"))?;

                let stream_res = self
                    .fetcher
                    .stream_to_writer(&tarball_url, &mut stdin, MAX_ARCHIVE_BYTES)
                    .await;
                drop(stdin);

                let output = child
                    .wait_with_output()
                    .await
                    .map_err(|e| UpdateError::new(format!("Failed waiting for tar: {e}")))?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(UpdateError::with_detail(
                        "Failed to extract Ringo upstream archive",
                        stderr,
                    ));
                }
                stream_res?;
                return Ok(());
            }

            // Generic HTTPS Git fallback (non-GitHub mirrors)
            let output = Command::new("git")
                .args([
                    "clone",
                    "--depth",
                    "1",
                    "--branch",
                    branch_name,
                    "--single-branch",
                    &repo_url,
                ])
                .arg(dest_dir)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .map_err(|e| UpdateError::new(format!("Failed to execute git clone: {e}")))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(UpdateError::with_detail(
                    format!("git clone failed for {repo_url} ({branch_name})"),
                    stderr,
                ));
            }
            let head = Command::new("git")
                .args(["-C"])
                .arg(dest_dir)
                .args(["rev-parse", "HEAD"])
                .output()?;
            let actual = String::from_utf8_lossy(&head.stdout).trim().to_ascii_lowercase();
            if actual != rev_sha {
                return Err(UpdateError::new(format!(
                    "Cloned revision {actual} does not match resolved revision {rev_sha}"
                )));
            }
            Ok(())
        })
    }
}

/// Returns true when `root` is the upstream development repository that exports *to*
/// `hatake716/ringo` via `public-sync/sync.py` (detected cleanly without any private literal).
pub fn is_upstream_dev_repo(root: &Path) -> bool {
    root.join("public-sync/sync.py").is_file() || root.join("public-sync/overlay/flake.nix").is_file()
}

pub fn read_upstream_meta(root: &Path) -> Option<RingoUpstreamMeta> {
    let raw = fs::read_to_string(root.join(UPSTREAM_META_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_upstream_meta(root: &Path, meta: &RingoUpstreamMeta) -> Result<(), UpdateError> {
    let path = root.join(UPSTREAM_META_FILE);
    let mut output = serde_json::to_string_pretty(meta)?;
    output.push('\n');
    let mut temp = TempFileBuilder::new()
        .prefix(".ringo-upstream-")
        .tempfile_in(root)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    temp.as_file_mut().write_all(output.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|err| UpdateError::from(err.error))?;
    Ok(())
}

fn validate_staged_snapshot(staged: &Path) -> Result<(), UpdateError> {
    for rel in REQUIRED_UPSTREAM_SENTINELS {
        if !staged.join(rel).is_file() {
            return Err(UpdateError::new(format!(
                "Upstream Ringo snapshot is incomplete (missing {rel})"
            )));
        }
    }
    let (config, _sources) = load_metadata(staged)?;
    let count = inventory(staged, &config)?.len();
    if count == 0 {
        return Err(UpdateError::new(
            "Upstream Ringo snapshot contains no custom packages",
        ));
    }
    Ok(())
}

/// Preserve any locally locked release package whose version is strictly newer than upstream's
/// `pkgs/sources.json`, provided the package still exists as `kind == "release"` in upstream's
/// `pkgs/update-config.json`.
fn preserve_newer_local_source_locks(
    local_root: &Path,
    staged: &Path,
) -> Result<Vec<String>, UpdateError> {
    let Ok((_local_cfg, local_sources)) = load_metadata(local_root) else {
        return Ok(Vec::new());
    };
    let (up_cfg, up_sources) = load_metadata(staged)?;
    let up_sources_path = staged.join("pkgs/sources.json");
    let mut merged: Map<String, Value> =
        serde_json::from_slice(&fs::read(&up_sources_path)?)?;

    let mut preserved = Vec::new();
    for (name, local_lock) in &local_sources {
        let Some(up_entry) = up_cfg.packages.get(name) else {
            continue;
        };
        if up_entry.get("kind").and_then(Value::as_str) != Some("release") {
            continue;
        }
        let Some(up_lock) = up_sources.get(name) else {
            continue;
        };
        let (Ok(local_ver), Ok(up_ver)) = (
            version_key(&local_lock.version),
            version_key(&up_lock.version),
        ) else {
            continue;
        };
        if local_ver > up_ver {
            merged.insert(name.clone(), serde_json::to_value(local_lock)?);
            preserved.push(format!("{name} {}", local_lock.version));
        }
    }

    if !preserved.is_empty() {
        let mut text = serde_json::to_string_pretty(&merged)?;
        text.push('\n');
        fs::write(&up_sources_path, text.as_bytes())?;
        // Re-validate merged metadata before touching live root.
        let _ = load_metadata(staged)?;
    }

    Ok(preserved)
}

fn copy_tree_preserving_mode(src: &Path, dst: &Path) -> Result<(), UpdateError> {
    fs::create_dir_all(dst)?;
    let src_meta = fs::symlink_metadata(src)?;
    let dir_mode = (src_meta.permissions().mode() & 0o777) | 0o700;
    let _ = fs::set_permissions(dst, fs::Permissions::from_mode(dir_mode));

    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), ".git" | "target" | "__pycache__") {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let meta = fs::symlink_metadata(&src_path)?;
        let ftype = meta.file_type();
        if ftype.is_symlink() {
            let link_target = fs::read_link(&src_path)?;
            symlink(link_target, &dst_path)?;
        } else if ftype.is_dir() {
            copy_tree_preserving_mode(&src_path, &dst_path)?;
        } else if ftype.is_file() {
            fs::copy(&src_path, &dst_path)?;
            let mode = (meta.permissions().mode() & 0o777) | 0o600;
            fs::set_permissions(&dst_path, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

struct SwappedDir {
    live: PathBuf,
    backup: Option<PathBuf>,
}

struct SwappedFile {
    live: PathBuf,
    backup: Option<PathBuf>,
}

fn rollback_swaps(dirs: Vec<SwappedDir>, files: Vec<SwappedFile>) {
    for f in files.into_iter().rev() {
        let _ = fs::remove_file(&f.live);
        if let Some(bak) = f.backup {
            let _ = fs::rename(&bak, &f.live);
        }
    }
    for d in dirs.into_iter().rev() {
        if d.live.exists() {
            let _ = fs::remove_dir_all(&d.live);
        }
        if let Some(bak) = d.backup {
            let _ = fs::rename(&bak, &d.live);
        }
    }
}

fn validate_flake_lock_file(path: &Path) -> Result<(), UpdateError> {
    let raw = fs::read_to_string(path).map_err(|e| {
        UpdateError::new(format!(
            "Failed to read upstream flake.lock {}: {e}",
            path.display()
        ))
    })?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| {
        UpdateError::new(format!(
            "Upstream flake.lock is not valid JSON: {e}"
        ))
    })?;
    let obj = val.as_object().ok_or_else(|| {
        UpdateError::new("Upstream flake.lock must be a JSON object")
    })?;
    if !obj.get("nodes").is_some_and(Value::is_object) {
        return Err(UpdateError::new(
            "Upstream flake.lock is missing required object field \"nodes\"",
        ));
    }
    if !obj.get("root").is_some_and(Value::is_string) {
        return Err(UpdateError::new(
            "Upstream flake.lock is missing required string field \"root\"",
        ));
    }
    Ok(())
}

fn apply_staged_paths_atomically(
    root: &Path,
    staged: &Path,
    sync_flake_lock: bool,
) -> Result<(Vec<String>, bool, Option<String>), UpdateError> {
    let pid = std::process::id();
    let stamp = Utc::now().format("%Y%m%d%H%M%S%6f");
    let mut swapped_dirs: Vec<SwappedDir> = Vec::new();
    let mut swapped_files: Vec<SwappedFile> = Vec::new();
    let mut updated_paths: Vec<String> = Vec::new();
    let mut flake_lock_synced = false;
    let mut flake_lock_diff: Option<String> = None;

    // 1. Stage and swap managed directories on the same filesystem so renames are atomic.
    for (idx, rel) in MANAGED_DIRS.iter().enumerate() {
        let src_dir = staged.join(rel);
        if !src_dir.is_dir() {
            continue;
        }
        let live_dir = root.join(rel);
        let parent = live_dir
            .parent()
            .ok_or_else(|| UpdateError::new(format!("Invalid managed dir path: {rel}")))?;
        fs::create_dir_all(parent)?;
        let base = live_dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| UpdateError::new(format!("Invalid managed dir name: {rel}")))?;

        let new_tmp = parent.join(format!(".ringo-sync-new-{base}-{pid}-{stamp}-{idx}"));
        let old_bak = parent.join(format!(".ringo-sync-old-{base}-{pid}-{stamp}-{idx}"));

        // Prefer O(1) same-filesystem rename; fall back to copy only on EXDEV.
        let move_res = match fs::rename(&src_dir, &new_tmp) {
            Ok(()) => Ok(()),
            Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
                copy_tree_preserving_mode(&src_dir, &new_tmp)
            }
            Err(err) => Err(UpdateError::new(format!(
                "Failed to stage updated {rel}: {err}"
            ))),
        };
        if let Err(err) = move_res {
            let _ = fs::remove_dir_all(&new_tmp);
            rollback_swaps(swapped_dirs, swapped_files);
            return Err(err);
        }

        let had_live = live_dir.exists() || live_dir.symlink_metadata().is_ok();
        if had_live {
            if let Err(err) = fs::rename(&live_dir, &old_bak) {
                let _ = fs::remove_dir_all(&new_tmp);
                rollback_swaps(swapped_dirs, swapped_files);
                return Err(UpdateError::new(format!(
                    "Failed to back up {rel}: {err}"
                )));
            }
        }

        if let Err(err) = fs::rename(&new_tmp, &live_dir) {
            if had_live {
                let _ = fs::rename(&old_bak, &live_dir);
            }
            let _ = fs::remove_dir_all(&new_tmp);
            rollback_swaps(swapped_dirs, swapped_files);
            return Err(UpdateError::new(format!(
                "Failed to install updated {rel}: {err}"
            )));
        }

        swapped_dirs.push(SwappedDir {
            live: live_dir,
            backup: if had_live { Some(old_bak) } else { None },
        });
        updated_paths.push((*rel).to_string());
    }

    // 2. Atomically replace managed individual support files.
    for (idx, rel) in MANAGED_FILES.iter().enumerate() {
        let src_file = staged.join(rel);
        if !src_file.is_file() {
            continue;
        }
        let live_file = root.join(rel);
        let parent = live_file
            .parent()
            .ok_or_else(|| UpdateError::new(format!("Invalid managed file path: {rel}")))?;
        fs::create_dir_all(parent)?;
        let base = live_file
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| UpdateError::new(format!("Invalid managed file name: {rel}")))?;
        let old_bak = parent.join(format!(".ringo-sync-old-{base}-{pid}-{stamp}-{idx}"));

        let had_live = live_file.is_file();
        if had_live {
            if let Err(err) = fs::copy(&live_file, &old_bak) {
                rollback_swaps(swapped_dirs, swapped_files);
                return Err(UpdateError::new(format!(
                    "Failed to back up {rel}: {err}"
                )));
            }
        }

        let bytes = match fs::read(&src_file) {
            Ok(b) => b,
            Err(err) => {
                let _ = fs::remove_file(&old_bak);
                rollback_swaps(swapped_dirs, swapped_files);
                return Err(UpdateError::from(err));
            }
        };
        let src_mode = (fs::metadata(&src_file)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o644))
            | 0o600;
        let write_res: Result<(), UpdateError> = (|| {
            let mut temp = TempFileBuilder::new()
                .prefix(".ringo-sync-file-")
                .tempfile_in(parent)?;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(src_mode))?;
            temp.as_file_mut().write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist(&live_file)
                .map_err(|err| UpdateError::from(err.error))?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = fs::remove_file(&old_bak);
            rollback_swaps(swapped_dirs, swapped_files);
            return Err(err);
        }

        swapped_files.push(SwappedFile {
            live: live_file,
            backup: if had_live { Some(old_bak) } else { None },
        });
        updated_paths.push((*rel).to_string());
    }

    // 2b. Optionally synchronize upstream flake.lock so binary caches stay aligned.
    if sync_flake_lock {
        let staged_lock = staged.join("flake.lock");
        if staged_lock.is_file() {
            if let Err(err) = validate_flake_lock_file(&staged_lock) {
                rollback_swaps(swapped_dirs, swapped_files);
                return Err(err);
            }
            let live_lock = root.join("flake.lock");
            let old_bak = root.join(format!(".ringo-sync-old-flake.lock-{pid}-{stamp}"));
            let had_live = live_lock.is_file();
            if had_live {
                flake_lock_diff = flake_diff(&live_lock, &staged_lock).ok();
                if let Err(err) = fs::copy(&live_lock, &old_bak) {
                    rollback_swaps(swapped_dirs, swapped_files);
                    return Err(UpdateError::new(format!(
                        "Failed to back up flake.lock: {err}"
                    )));
                }
            }
            let bytes = match fs::read(&staged_lock) {
                Ok(b) => b,
                Err(err) => {
                    let _ = fs::remove_file(&old_bak);
                    rollback_swaps(swapped_dirs, swapped_files);
                    return Err(UpdateError::from(err));
                }
            };
            let write_res: Result<(), UpdateError> = (|| {
                let mut temp = TempFileBuilder::new()
                    .prefix(".ringo-sync-file-")
                    .tempfile_in(root)?;
                temp.as_file()
                    .set_permissions(fs::Permissions::from_mode(0o644))?;
                temp.as_file_mut().write_all(&bytes)?;
                temp.as_file().sync_all()?;
                temp.persist(&live_lock)
                    .map_err(|err| UpdateError::from(err.error))?;
                Ok(())
            })();
            if let Err(err) = write_res {
                let _ = fs::remove_file(&old_bak);
                rollback_swaps(swapped_dirs, swapped_files);
                return Err(err);
            }
            swapped_files.push(SwappedFile {
                live: live_lock,
                backup: if had_live { Some(old_bak) } else { None },
            });
            updated_paths.push("flake.lock".to_string());
            flake_lock_synced = true;
        }
    }

    // 3. Final post-swap validation: if live metadata fails, roll back completely.
    if let Err(err) = load_metadata(root) {
        rollback_swaps(swapped_dirs, swapped_files);
        return Err(UpdateError::with_detail(
            "Post-sync package metadata validation failed; rolled back all changes",
            err.message,
        ));
    }

    // 4. All swaps succeeded; remove temporary backup directories/files.
    for d in swapped_dirs {
        if let Some(bak) = d.backup {
            let _ = fs::remove_dir_all(bak);
        }
    }
    for f in swapped_files {
        if let Some(bak) = f.backup {
            let _ = fs::remove_file(bak);
        }
    }

    Ok((updated_paths, flake_lock_synced, flake_lock_diff))
}

/// If `root` is a Git repository, mark newly added upstream files inside managed paths
/// with `git add -N` so Nix Flakes include them immediately without creating commits.
fn stage_new_files_if_git_repo(root: &Path, updated_paths: &[String]) -> Result<bool, UpdateError> {
    if !root.join(".git").exists() || updated_paths.is_empty() {
        return Ok(false);
    }
    let abs_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let safe_dir_cfg = format!("safe.directory={}", abs_root.display());
    let mut cmd = Command::new("git");
    cmd.args(["-c", &safe_dir_cfg, "-C"])
        .arg(&abs_root)
        .args(["add", "-N", "--"]);
    for rel in updated_paths {
        if abs_root.join(rel).exists() {
            cmd.arg(rel);
        }
    }
    let out = cmd.output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(UpdateError::with_detail(
            "git add -N failed after syncing Ringo custom packages",
            stderr,
        ));
    }
    Ok(true)
}

pub async fn sync_ringo_packages(
    root: &Path,
    options: &SyncRingoOptions,
    transport: &dyn RingoUpstreamTransport,
) -> Result<SyncRingoOutcome, UpdateError> {
    let existing_meta = read_upstream_meta(root);

    let env_repo = std::env::var("RINGO_UPSTREAM_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let env_branch = std::env::var("RINGO_UPSTREAM_BRANCH")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let raw_repo = options
        .repo
        .clone()
        .or(env_repo)
        .or_else(|| existing_meta.as_ref().map(|m| m.repo.clone()))
        .unwrap_or_else(|| DEFAULT_RINGO_REPO.to_string());
    let raw_branch = options
        .branch
        .clone()
        .or(env_branch)
        .or_else(|| existing_meta.as_ref().map(|m| m.branch.clone()))
        .unwrap_or_else(|| DEFAULT_RINGO_BRANCH.to_string());

    let repo = normalize_repo_url(&raw_repo)?;
    let branch = validate_branch(&raw_branch)?.to_string();

    if !options.force && is_upstream_dev_repo(root) {
        return Ok(SyncRingoOutcome::SkippedDevRepo { repo });
    }

    let current_rev = existing_meta
        .as_ref()
        .and_then(|m| m.rev.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let remote_rev = transport.resolve_head_rev(&repo, &branch).await?;
    validate_commit_sha(&remote_rev)?;

    let current_layout_version = existing_meta
        .as_ref()
        .and_then(|m| m.managed_layout_version)
        .unwrap_or(0);
    let managed_present = MANAGED_DIRS
        .iter()
        .take(3)
        .all(|rel| root.join(rel).is_dir());
    let managed_files_present = MANAGED_FILES.iter().all(|rel| root.join(rel).is_file());
    let up_to_date = current_rev.as_deref() == Some(remote_rev.as_str())
        && managed_present
        && managed_files_present
        && current_layout_version >= MANAGED_LAYOUT_VERSION;

    if options.check_only {
        return Ok(SyncRingoOutcome::Checked {
            repo,
            branch,
            current_rev,
            remote_rev,
            up_to_date,
        });
    }

    if up_to_date && !options.force {
        return Ok(SyncRingoOutcome::AlreadyUpToDate {
            repo,
            branch,
            rev: remote_rev,
        });
    }

    // Acquire exclusive repo update lock before mutating files.
    let _guard = update_lock(root)?;

    // Ensure root is writable before downloading ~33 MiB archive.
    let probe = root.join(format!(".ringo-sync-probe-{}", std::process::id()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|e| {
            UpdateError::new(format!(
                "{} に書き込めません（root 権限が必要な場合は sudo で実行してください）: {e}",
                root.display()
            ))
        })?;
    let _ = fs::remove_file(&probe);

    // Stage directly inside `root` (same filesystem) so directory swaps are O(1) renames.
    let stage_tmp = TempFileBuilder::new()
        .prefix(".ringo-sync-stage-")
        .tempdir_in(root)?;
    let staged_dir = stage_tmp.path().join("upstream");
    fs::create_dir_all(&staged_dir)?;

    transport
        .fetch_snapshot(&repo, &branch, &remote_rev, &staged_dir)
        .await?;

    validate_staged_snapshot(&staged_dir)?;
    let preserved_locks = preserve_newer_local_source_locks(root, &staged_dir)?;
    let (updated_paths, flake_lock_synced, flake_lock_diff) =
        apply_staged_paths_atomically(root, &staged_dir, !options.keep_flake_lock)?;
    // Remove staging temp dir before running `git add -N` so no transient files remain.
    drop(stage_tmp);
    let git_staged = stage_new_files_if_git_repo(root, &updated_paths)?;

    let new_meta = RingoUpstreamMeta {
        schema_version: 1,
        repo: repo.clone(),
        branch: branch.clone(),
        rev: Some(remote_rev.clone()),
        synced_at: Some(Utc::now().to_rfc3339()),
        managed_layout_version: Some(MANAGED_LAYOUT_VERSION),
    };
    write_upstream_meta(root, &new_meta)?;

    Ok(SyncRingoOutcome::Updated {
        repo,
        branch,
        previous_rev: current_rev,
        rev: remote_rev,
        updated_paths,
        preserved_locks,
        flake_lock_synced,
        flake_lock_diff,
        git_staged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    const SHA_OLD: &str = "1111111111111111111111111111111111111111";
    const SHA_NEW: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const VALID_HASH: &str = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    struct MockTransport {
        head_rev: String,
        snapshot_src: PathBuf,
        fetches: AtomicUsize,
    }

    impl MockTransport {
        fn new(head_rev: &str, snapshot_src: PathBuf) -> Self {
            Self {
                head_rev: head_rev.to_string(),
                snapshot_src,
                fetches: AtomicUsize::new(0),
            }
        }
    }

    impl RingoUpstreamTransport for MockTransport {
        fn resolve_head_rev<'a>(
            &'a self,
            _repo: &'a str,
            _branch: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, UpdateError>> + Send + 'a>> {
            let rev = self.head_rev.clone();
            Box::pin(async move { Ok(rev) })
        }

        fn fetch_snapshot<'a>(
            &'a self,
            _repo: &'a str,
            _branch: &'a str,
            _rev: &'a str,
            dest_dir: &'a Path,
        ) -> Pin<Box<dyn Future<Output = Result<(), UpdateError>> + Send + 'a>> {
            self.fetches.fetch_add(1, Ordering::SeqCst);
            let src = self.snapshot_src.clone();
            let dst = dest_dir.to_path_buf();
            Box::pin(async move { copy_tree_preserving_mode(&src, &dst) })
        }
    }

    fn write_minimal_ringo_tree(dir: &Path, claude_ver: &str, extra_pkg: Option<&str>, desktop_marker: &str) {
        fs::create_dir_all(dir.join("pkgs")).unwrap();
        fs::create_dir_all(dir.join("desktop/ringo")).unwrap();
        fs::create_dir_all(dir.join("apps/package-update-rs")).unwrap();
        fs::create_dir_all(dir.join("modules")).unwrap();
        fs::create_dir_all(dir.join("restore/fan-studio")).unwrap();
        fs::create_dir_all(dir.join("docs/opencode-migration/files")).unwrap();
        fs::create_dir_all(dir.join("vms/googlebook-os/graphics/virglrenderer")).unwrap();

        fs::write(dir.join("pkgs/default.nix"), "{ pkgs }: {}\n").unwrap();
        fs::write(dir.join("pkgs/overlay.nix"), "final: prev: {}\n").unwrap();
        fs::write(dir.join("pkgs/claude-desktop.nix"), "{ }\n").unwrap();
        fs::write(dir.join("pkgs/ringo-shell-rs.nix"), "{ }\n").unwrap();
        let mut pkgs_map = BTreeMap::new();
        pkgs_map.insert(
            "claude-desktop",
            serde_json::json!({
                "kind": "release",
                "adapter": "apt",
                "index": "https://downloads.claude.ai/claude-desktop/apt/stable/dists/stable/main/binary-amd64/Packages",
                "baseUrl": "https://downloads.claude.ai/claude-desktop/apt/stable/",
                "package": "claude-desktop",
                "architecture": "amd64"
            }),
        );
        pkgs_map.insert(
            "ringo-shell-rs",
            serde_json::json!({ "kind": "local", "note": "shell" }),
        );
        if let Some(extra) = extra_pkg {
            fs::write(dir.join("pkgs").join(format!("{extra}.nix")), "{ }\n").unwrap();
            pkgs_map.insert(extra, serde_json::json!({ "kind": "local", "note": "extra" }));
        }
        let update_cfg = serde_json::json!({
            "schemaVersion": 1,
            "excludedRecipes": { "default.nix": "entrypoint", "overlay.nix": "overlay" },
            "packages": pkgs_map,
        });
        fs::write(
            dir.join("pkgs/update-config.json"),
            serde_json::to_string_pretty(&update_cfg).unwrap(),
        )
        .unwrap();
        let sources = serde_json::json!({
            "claude-desktop": {
                "version": claude_ver,
                "url": format!("https://downloads.claude.ai/claude-desktop/apt/stable/pool/main/c/claude-desktop/claude-desktop_{claude_ver}_amd64.deb"),
                "hash": VALID_HASH
            }
        });
        fs::write(
            dir.join("pkgs/sources.json"),
            serde_json::to_string_pretty(&sources).unwrap() + "\n",
        )
        .unwrap();
        fs::write(dir.join("desktop/ringo/default.nix"), desktop_marker).unwrap();
        fs::write(dir.join("modules/boot.nix"), format!("# boot: {desktop_marker}")).unwrap();
        fs::write(
            dir.join("apps/package-update-rs/Cargo.toml"),
            "[package]\nname = \"package-update-rs\"\n",
        )
        .unwrap();
        fs::write(dir.join("restore/fan-studio/profiles.json"), "{\"v\":1}\n").unwrap();
        fs::write(
            dir.join("docs/opencode-migration/files/opencode.template.json"),
            "{\"ok\":true}\n",
        )
        .unwrap();
        fs::write(
            dir.join("vms/googlebook-os/graphics/virglrenderer/default.nix"),
            "{ }\n",
        )
        .unwrap();
    }

    #[test]
    fn codeload_url_and_ls_remote_parsing() {
        assert_eq!(
            github_codeload_tarball_url("https://github.com/hatake716/ringo", SHA_NEW).as_deref(),
            Some("https://codeload.github.com/hatake716/ringo/tar.gz/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(
            github_codeload_tarball_url("https://github.com/hatake716/ringo.git", SHA_NEW).as_deref(),
            Some("https://codeload.github.com/hatake716/ringo/tar.gz/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert!(github_codeload_tarball_url("https://example.com/a/b", SHA_NEW).is_none());

        let ls_out = format!("{SHA_NEW}\trefs/heads/main\n{SHA_OLD}\trefs/heads/dev\n");
        assert_eq!(
            parse_git_ls_remote_head(&ls_out, "main").as_deref(),
            Some(SHA_NEW)
        );
        assert!(parse_git_ls_remote_head(&ls_out, "nonexistent").is_none());
    }

    #[test]
    fn rejects_invalid_repo_and_branch() {
        assert!(normalize_repo_url("http://github.com/hatake716/ringo").is_err());
        assert!(validate_branch("../evil").is_err());
        assert!(validate_branch("-flag").is_err());
        assert!(validate_branch("main").is_ok());
        assert!(validate_branch("release/27.05").is_ok());
    }

    #[tokio::test]
    async fn skips_upstream_dev_repository_safely() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("dev-root");
        let upstream = tmp.path().join("upstream");
        write_minimal_ringo_tree(&root, "19.56994.1", None, "# local dev\n");
        write_minimal_ringo_tree(&upstream, "19.99999.0", Some("ringo-new-app"), "# upstream\n");
        fs::create_dir_all(root.join("public-sync")).unwrap();
        fs::write(root.join("public-sync/sync.py"), "#!/usr/bin/env python3\n").unwrap();

        let transport = MockTransport::new(SHA_NEW, upstream);
        let outcome = sync_ringo_packages(&root, &SyncRingoOptions::default(), &transport)
            .await
            .unwrap();
        assert!(matches!(outcome, SyncRingoOutcome::SkippedDevRepo { .. }));
        assert_eq!(transport.fetches.load(Ordering::SeqCst), 0);
        assert_eq!(
            fs::read_to_string(root.join("desktop/ringo/default.nix")).unwrap(),
            "# local dev\n"
        );
    }

    #[tokio::test]
    async fn syncs_new_and_deleted_custom_packages_while_preserving_user_config_and_newer_locks() {
        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        std::env::set_var("XDG_STATE_HOME", &state_dir);

        let root = tmp.path().join("installed-etc-nixos");
        let upstream = tmp.path().join("upstream");

        // Installed machine has older desktop, an obsolete package, a NEWER claude-desktop lock,
        // and machine-specific / AI-customized files.
        write_minimal_ringo_tree(&root, "19.99999.0", Some("obsolete-pkg"), "# old desktop\n");
        fs::create_dir_all(root.join("modules")).unwrap();
        fs::write(root.join("hardware-configuration.nix"), "# machine uuid 1234\n").unwrap();
        fs::write(root.join("ringo-install.json"), "{\"userName\":\"alice\"}\n").unwrap();
        fs::write(root.join("sp-mode-overrides.json"), "{\"spModeEnabled\":false}\n").unwrap();
        fs::write(root.join("modules/packages.nix"), "# user added neovim\n").unwrap();
        fs::write(root.join("flake.lock"), "{\"nodes\":{}}\n").unwrap();

        // Upstream removed obsolete-pkg, added ringo-tour-rs, updated desktop, has older claude-desktop.
        write_minimal_ringo_tree(&upstream, "19.56994.1", Some("ringo-tour-rs"), "# new desktop\n");
        // Also put placeholder files in upstream to verify they are NEVER copied over local machine files!
        fs::write(upstream.join("hardware-configuration.nix"), "# PLACEHOLDER\n").unwrap();
        fs::create_dir_all(upstream.join("modules")).unwrap();
        fs::write(upstream.join("modules/packages.nix"), "# UPSTREAM PACKAGES\n").unwrap();

        let transport = MockTransport::new(SHA_NEW, upstream);
        let outcome = sync_ringo_packages(&root, &SyncRingoOptions::default(), &transport)
            .await
            .unwrap();

        match outcome {
            SyncRingoOutcome::Updated {
                rev,
                preserved_locks,
                ..
            } => {
                assert_eq!(rev, SHA_NEW);
                assert_eq!(preserved_locks, vec!["claude-desktop 19.99999.0".to_string()]);
            }
            other => panic!("expected Updated, got {other:?}"),
        }

        // Managed Ringo paths & kernel boot module updated; stale obsolete-pkg removed
        assert_eq!(
            fs::read_to_string(root.join("desktop/ringo/default.nix")).unwrap(),
            "# new desktop\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("modules/boot.nix")).unwrap(),
            "# boot: # new desktop\n"
        );
        assert!(root.join("pkgs/ringo-tour-rs.nix").is_file());
        assert!(!root.join("pkgs/obsolete-pkg.nix").exists());

        // Newer local claude-desktop lock preserved (never downgraded)
        let (_, srcs) = load_metadata(&root).unwrap();
        assert_eq!(srcs["claude-desktop"].version, "19.99999.0");

        // User & machine files 100% preserved
        assert_eq!(
            fs::read_to_string(root.join("hardware-configuration.nix")).unwrap(),
            "# machine uuid 1234\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("ringo-install.json")).unwrap(),
            "{\"userName\":\"alice\"}\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("sp-mode-overrides.json")).unwrap(),
            "{\"spModeEnabled\":false}\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("modules/packages.nix")).unwrap(),
            "# user added neovim\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("flake.lock")).unwrap(),
            "{\"nodes\":{}}\n"
        );

        // Second sync with same SHA skips download completely
        let second = sync_ringo_packages(&root, &SyncRingoOptions::default(), &transport)
            .await
            .unwrap();
        assert!(matches!(second, SyncRingoOutcome::AlreadyUpToDate { .. }));
        assert_eq!(transport.fetches.load(Ordering::SeqCst), 1);

        // No transient `.ringo-sync-stage-*` or backup dirs should remain in root.
        let leftover: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".ringo-sync-"))
            .collect();
        assert!(leftover.is_empty(), "leftover sync temp entries: {leftover:?}");
    }

    #[tokio::test]
    async fn rejects_corrupt_upstream_snapshot_without_touching_root() {
        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        std::env::set_var("XDG_STATE_HOME", &state_dir);

        let root = tmp.path().join("root");
        let bad_upstream = tmp.path().join("bad-upstream");
        write_minimal_ringo_tree(&root, "19.56994.1", None, "# intact\n");
        fs::create_dir_all(bad_upstream.join("pkgs")).unwrap();
        fs::write(bad_upstream.join("pkgs/default.nix"), "broken").unwrap();

        let transport = MockTransport::new(SHA_NEW, bad_upstream);
        let err = sync_ringo_packages(&root, &SyncRingoOptions::default(), &transport)
            .await
            .unwrap_err();
        assert!(err.message.contains("incomplete"));
        assert_eq!(
            fs::read_to_string(root.join("desktop/ringo/default.nix")).unwrap(),
            "# intact\n"
        );
        assert!(read_upstream_meta(&root).is_none());
    }

    #[tokio::test]
    async fn stages_new_files_with_git_add_intent_when_root_is_git_repo() {
        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        std::env::set_var("XDG_STATE_HOME", &state_dir);

        let root = tmp.path().join("git-root");
        let upstream = tmp.path().join("upstream");
        write_minimal_ringo_tree(&root, "19.56994.1", None, "# v1\n");
        write_minimal_ringo_tree(&upstream, "19.56994.1", Some("ringo-brand-new"), "# v2\n");

        // Initialize git repo in root
        let init = Command::new("git").args(["init", "-q"]).arg(&root).status();
        if !init.is_ok_and(|s| s.success()) {
            return; // git unavailable in sandbox
        }
        let _ = Command::new("git")
            .args(["-C"])
            .arg(&root)
            .args(["add", "-A"])
            .status();

        let transport = MockTransport::new(SHA_NEW, upstream);
        let outcome = sync_ringo_packages(&root, &SyncRingoOptions::default(), &transport)
            .await
            .unwrap();
        match outcome {
            SyncRingoOutcome::Updated { git_staged, .. } => assert!(git_staged),
            other => panic!("expected Updated, got {other:?}"),
        }

        // Verify git ls-files now knows about pkgs/ringo-brand-new.nix (required by Nix Flakes)
        let ls = Command::new("git")
            .args(["-C"])
            .arg(&root)
            .args(["ls-files", "pkgs/ringo-brand-new.nix"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&ls.stdout).trim(),
            "pkgs/ringo-brand-new.nix"
        );
    }

    #[tokio::test]
    async fn syncs_upstream_flake_lock_by_default_and_rolls_back_on_invalid_json() {
        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        std::env::set_var("XDG_STATE_HOME", &state_dir);

        let root = tmp.path().join("client-root");
        let upstream_ok = tmp.path().join("upstream-ok");
        let upstream_bad = tmp.path().join("upstream-bad");

        let old_lock = r#"{"root":"root","nodes":{"nixpkgs":{"locked":{"rev":"1111111111111111"}},"home-manager":{"locked":{"rev":"aaaaaaaaaaaaaaaa"}}}}"#;
        let new_lock = r#"{"root":"root","nodes":{"nixpkgs":{"locked":{"rev":"2222222222222222"}},"home-manager":{"locked":{"rev":"bbbbbbbbbbbbbbbb"}}}}"#;

        write_minimal_ringo_tree(&root, "19.56994.1", None, "# old\n");
        fs::write(root.join("flake.lock"), old_lock).unwrap();

        write_minimal_ringo_tree(&upstream_ok, "19.56994.1", None, "# new\n");
        fs::write(upstream_ok.join("flake.lock"), new_lock).unwrap();

        let ok_transport = MockTransport::new(SHA_OLD, upstream_ok);
        let outcome = sync_ringo_packages(&root, &SyncRingoOptions::default(), &ok_transport)
            .await
            .unwrap();
        match outcome {
            SyncRingoOutcome::Updated {
                flake_lock_synced,
                flake_lock_diff,
                ..
            } => {
                assert!(flake_lock_synced);
                assert!(flake_lock_diff
                    .as_deref()
                    .is_some_and(|d| d.contains("111111111111") && d.contains("222222222222")));
            }
            other => panic!("expected Updated, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(root.join("flake.lock")).unwrap(), new_lock);
        assert_eq!(
            fs::read_to_string(root.join("desktop/ringo/default.nix")).unwrap(),
            "# new\n"
        );

        // Case 2: invalid JSON upstream flake.lock must roll back desktop, modules/boot.nix, and flake.lock.
        write_minimal_ringo_tree(&upstream_bad, "19.56994.1", None, "# broken\n");
        fs::write(upstream_bad.join("flake.lock"), "{not valid json").unwrap();

        let bad_transport = MockTransport::new(SHA_NEW, upstream_bad);
        let err = sync_ringo_packages(&root, &SyncRingoOptions::default(), &bad_transport)
            .await
            .unwrap_err();
        assert!(err.message.contains("flake.lock"));
        assert_eq!(fs::read_to_string(root.join("flake.lock")).unwrap(), new_lock);
        assert_eq!(
            fs::read_to_string(root.join("desktop/ringo/default.nix")).unwrap(),
            "# new\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("modules/boot.nix")).unwrap(),
            "# boot: # new\n"
        );
    }

    #[tokio::test]
    async fn upgrades_legacy_meta_without_layout_version_and_syncs_linux_ringo_boot_module() {
        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        std::env::set_var("XDG_STATE_HOME", &state_dir);

        let root = tmp.path().join("legacy-client");
        let upstream = tmp.path().join("upstream-kernel");

        write_minimal_ringo_tree(&root, "19.56994.1", None, "# desktop v1\n");
        fs::write(root.join("modules/boot.nix"), "# legacy nixpkgs kernel\n").unwrap();
        fs::write(root.join("modules/packages.nix"), "# user custom packages\n").unwrap();
        // Legacy `.ringo-upstream.json` matches SHA_NEW but predates `managedLayoutVersion`.
        fs::write(
            root.join(UPSTREAM_META_FILE),
            format!(
                "{{\"schemaVersion\":1,\"repo\":\"{DEFAULT_RINGO_REPO}\",\"branch\":\"main\",\"rev\":\"{SHA_NEW}\"}}\n"
            ),
        )
        .unwrap();

        write_minimal_ringo_tree(&upstream, "19.56994.1", None, "# desktop v1\n");
        fs::write(
            upstream.join("modules/boot.nix"),
            "boot.kernelPackages = pkgs.linuxPackagesFor pkgs.localPackages.linux-ringo;\n",
        )
        .unwrap();
        fs::write(upstream.join("modules/packages.nix"), "# upstream default\n").unwrap();

        let transport = MockTransport::new(SHA_NEW, upstream);
        let outcome = sync_ringo_packages(&root, &SyncRingoOptions::default(), &transport)
            .await
            .unwrap();
        match outcome {
            SyncRingoOutcome::Updated { updated_paths, .. } => {
                assert!(updated_paths.contains(&"modules/boot.nix".to_string()));
            }
            other => panic!("expected Updated on legacy layout metadata, got {other:?}"),
        }

        assert!(
            fs::read_to_string(root.join("modules/boot.nix"))
                .unwrap()
                .contains("pkgs.localPackages.linux-ringo")
        );
        // User-owned modules remain untouched.
        assert_eq!(
            fs::read_to_string(root.join("modules/packages.nix")).unwrap(),
            "# user custom packages\n"
        );
        let saved = read_upstream_meta(&root).unwrap();
        assert_eq!(saved.managed_layout_version, Some(MANAGED_LAYOUT_VERSION));

        // Subsequent sync with same SHA and current layout version skips cleanly.
        let second = sync_ringo_packages(&root, &SyncRingoOptions::default(), &transport)
            .await
            .unwrap();
        assert!(matches!(second, SyncRingoOutcome::AlreadyUpToDate { .. }));
        assert_eq!(transport.fetches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn preserves_local_flake_lock_when_keep_flake_lock_is_set() {
        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        std::env::set_var("XDG_STATE_HOME", &state_dir);

        let root = tmp.path().join("client-keep");
        let upstream = tmp.path().join("upstream-keep");
        let local_lock = r#"{"root":"root","nodes":{"nixpkgs":{"locked":{"rev":"aaaaaaaaaaaaaaaa"}}}}"#;
        let up_lock = r#"{"root":"root","nodes":{"nixpkgs":{"locked":{"rev":"bbbbbbbbbbbbbbbb"}}}}"#;

        write_minimal_ringo_tree(&root, "19.56994.1", None, "# v1\n");
        fs::write(root.join("flake.lock"), local_lock).unwrap();

        write_minimal_ringo_tree(&upstream, "19.56994.1", None, "# v2\n");
        fs::write(upstream.join("flake.lock"), up_lock).unwrap();

        let transport = MockTransport::new(SHA_NEW, upstream);
        let opts = SyncRingoOptions {
            keep_flake_lock: true,
            ..Default::default()
        };
        let outcome = sync_ringo_packages(&root, &opts, &transport)
            .await
            .unwrap();
        match outcome {
            SyncRingoOutcome::Updated {
                flake_lock_synced,
                flake_lock_diff,
                ..
            } => {
                assert!(!flake_lock_synced);
                assert!(flake_lock_diff.is_none());
            }
            other => panic!("expected Updated, got {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(root.join("flake.lock")).unwrap(),
            local_lock
        );
        assert_eq!(
            fs::read_to_string(root.join("desktop/ringo/default.nix")).unwrap(),
            "# v2\n"
        );
    }
}
