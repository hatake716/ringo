//! 共有記憶と編集可能なツール固有 Markdown 記憶の GitHub 自動バックアップ・復元。

use std::collections::{BTreeMap, HashMap};
use std::ffi::CStr;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::adapters::read_lossy;
use crate::frontmatter::{dump, parse as parse_frontmatter, FmValue};
use crate::index::{load_config, Index};
use crate::notes::{
    atomic_write_text, file_stamp_now, normalize_name, one_line, reserve_file, stamp_now,
    stamped_file,
};
use crate::paths::{ensure_private_dir, set_mode_if_supported, AppError, Paths};
use crate::scrub::{find_secrets, redact};
use crate::transfer::{CategoryImportCounts, ConfigImportStatus, ConflictPolicy};

pub const BACKUP_MANIFEST_FORMAT: &str = "agent-memory-github-backup";
pub const BACKUP_SCHEMA_VERSION: u32 = 1;
pub const MAX_BACKUP_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LOG_BYTES: u64 = 256 * 1024;
const MAX_COALESCE_PASSES: usize = 5;
const WATCH_RETRY_INTERVAL: Duration = Duration::from_secs(600);

static WATCH_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_watch_signal(_sig: libc::c_int) {
    WATCH_STOP.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolSecretPolicy {
    #[default]
    Redact,
    Abort,
}

impl ToolSecretPolicy {
    pub fn parse_str(s: &str) -> Result<Self, AppError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "redact" => Ok(Self::Redact),
            "abort" => Ok(Self::Abort),
            other => Err(AppError::Config(format!(
                "未知の秘密情報ポリシーです: '{other}' (redact / abort を指定してください)"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Redact => "redact",
            Self::Abort => "abort",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_branch() -> String {
    "main".to_string()
}

fn default_debounce_secs() -> u64 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubBackupConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub repo: String,
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default = "default_true")]
    pub auto_backup: bool,
    #[serde(default = "default_true")]
    pub include_shared_notes: bool,
    #[serde(default = "default_true")]
    pub include_history: bool,
    #[serde(default = "default_true")]
    pub include_trash: bool,
    #[serde(default = "default_true")]
    pub include_config: bool,
    #[serde(default = "default_true")]
    pub include_claude_md: bool,
    #[serde(default = "default_true")]
    pub include_codex_md: bool,
    #[serde(default = "default_true")]
    pub include_antigravity_md: bool,
    #[serde(default)]
    pub tool_secret_policy: ToolSecretPolicy,
    #[serde(default = "default_debounce_secs")]
    pub watch_debounce_secs: u64,
}

impl Default for GitHubBackupConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            repo: String::new(),
            branch: default_branch(),
            auto_backup: true,
            include_shared_notes: true,
            include_history: true,
            include_trash: true,
            include_config: true,
            include_claude_md: true,
            include_codex_md: true,
            include_antigravity_md: true,
            tool_secret_policy: ToolSecretPolicy::Redact,
            watch_debounce_secs: default_debounce_secs(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitHubSyncStatus {
    #[serde(default)]
    pub last_attempt_at: String,
    #[serde(default)]
    pub last_success_at: String,
    #[serde(default)]
    pub last_status: String,
    #[serde(default)]
    pub last_commit: String,
    #[serde(default)]
    pub last_trigger: String,
    #[serde(default)]
    pub last_reason: String,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub pending_commits: usize,
    #[serde(default)]
    pub changed_files: usize,
    #[serde(default)]
    pub redacted_files: usize,
    #[serde(default)]
    pub total_files: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackupCounts {
    pub shared_notes: usize,
    pub history: usize,
    pub trash: usize,
    pub config_included: bool,
    pub claude_md: usize,
    pub codex_md: usize,
    pub antigravity_md: usize,
    pub total_files: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GitHubEnvInfo {
    pub git_available: bool,
    pub git_version: String,
    pub gh_available: bool,
    pub gh_authenticated: bool,
    pub gh_user: String,
    pub gh_protocol: String,
    pub repo_resolved_url: String,
    pub repo_is_private: Option<bool>,
    pub repo_web_url: Option<String>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubRepoItem {
    pub name_with_owner: String,
    pub is_private: bool,
    pub description: String,
    pub default_branch: String,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatcherServiceState {
    Active,
    PathWaiting,
    Inactive,
    NotInstalled,
    #[default]
    Unknown,
}

#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub push: bool,
    pub background: bool,
    pub trigger: String,
    pub reason: String,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            push: true,
            background: false,
            trigger: "manual".to_string(),
            reason: "sync".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub deferred: bool,
    pub committed: bool,
    pub pushed: bool,
    pub commit_sha: Option<String>,
    pub changed_files: usize,
    pub redacted_files: usize,
    pub counts: BackupCounts,
    pub status: GitHubSyncStatus,
}

#[derive(Debug, Clone)]
pub struct RestoreOptions {
    pub include_shared_notes: bool,
    pub include_history: bool,
    pub include_trash: bool,
    pub include_config: bool,
    pub include_claude_md: bool,
    pub include_codex_md: bool,
    pub include_antigravity_md: bool,
    pub conflict: ConflictPolicy,
    pub dry_run: bool,
    pub reindex: bool,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            include_shared_notes: true,
            include_history: true,
            include_trash: true,
            include_config: true,
            include_claude_md: true,
            include_codex_md: true,
            include_antigravity_md: true,
            conflict: ConflictPolicy::Skip,
            dry_run: false,
            reindex: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub dry_run: bool,
    pub commit_sha: Option<String>,
    pub shared_notes: CategoryImportCounts,
    pub history: CategoryImportCounts,
    pub trash: CategoryImportCounts,
    pub config: ConfigImportStatus,
    pub claude: CategoryImportCounts,
    pub codex: CategoryImportCounts,
    pub antigravity: CategoryImportCounts,
    pub renamed_notes: Vec<(String, String)>,
    pub indexed_total: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingEvent {
    trigger: String,
    reason: String,
    ts: String,
}

#[derive(Debug, Clone)]
struct CollectedFiles {
    files: BTreeMap<String, Vec<u8>>,
    counts: BackupCounts,
    redacted_files: usize,
}

struct LockGuard {
    _file: File,
}

fn acquire_lock(paths: &Paths, nonblocking: bool) -> Result<Option<LockGuard>, AppError> {
    ensure_private_dir(&paths.state())?;
    let lock_path = paths.github_lock_file();
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| AppError::Io(format!("ロックファイルを開けません ({}): {e}", lock_path.display())))?;
    let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));

    let op = if nonblocking {
        libc::LOCK_EX | libc::LOCK_NB
    } else {
        libc::LOCK_EX
    };
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
        if rc == 0 {
            return Ok(Some(LockGuard { _file: file }));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if nonblocking && err.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(AppError::Io(format!("バックアップロックを取得できません: {err}")));
    }
}

fn is_valid_slug_part(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn is_owner_repo_slug(repo: &str) -> bool {
    let t = repo.trim();
    let Some((owner, name)) = t.split_once('/') else {
        return false;
    };
    !name.contains('/') && is_valid_slug_part(owner) && is_valid_slug_part(name)
}

pub fn extract_github_slug(repo: &str) -> Option<String> {
    let t = repo.trim().trim_end_matches('/');
    if t.is_empty() {
        return None;
    }
    if is_owner_repo_slug(t) {
        return Some(t.strip_suffix(".git").unwrap_or(t).to_string());
    }
    if let Some(rest) = t.strip_prefix("git@github.com:") {
        let slug = rest.strip_suffix(".git").unwrap_or(rest).trim_end_matches('/');
        if is_owner_repo_slug(slug) {
            return Some(slug.to_string());
        }
    }
    for prefix in [
        "https://github.com/",
        "http://github.com/",
        "ssh://git@github.com/",
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let slug = rest.strip_suffix(".git").unwrap_or(rest).trim_end_matches('/');
            if is_owner_repo_slug(slug) {
                return Some(slug.to_string());
            }
        }
    }
    None
}

fn has_embedded_http_userinfo(repo: &str) -> bool {
    let lower = repo.trim().to_ascii_lowercase();
    for scheme in ["https://", "http://"] {
        if let Some(rest) = lower.strip_prefix(scheme) {
            let authority = rest.split('/').next().unwrap_or("");
            if authority.contains('@') {
                return true;
            }
        }
    }
    false
}

pub fn validate_branch_name(branch: &str) -> Result<String, AppError> {
    let b = branch.trim();
    if b.is_empty() {
        return Err(AppError::Config("ブランチ名を指定してください".into()));
    }
    if b.starts_with('-')
        || b.starts_with('/')
        || b.ends_with('/')
        || b.ends_with('.')
        || b.ends_with(".lock")
        || b.contains("..")
        || b.contains("//")
        || b.contains("@{")
        || b.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
    {
        return Err(AppError::Config(format!(
            "ブランチ名が不正です: '{branch}'"
        )));
    }
    Ok(b.to_string())
}

pub fn validate_github_config(cfg: &GitHubBackupConfig) -> Result<GitHubBackupConfig, AppError> {
    let mut out = cfg.clone();
    out.repo = out.repo.trim().to_string();
    out.branch = validate_branch_name(&out.branch)?;

    if !find_secrets(&out.repo).is_empty() || has_embedded_http_userinfo(&out.repo) {
        return Err(AppError::Config(
            "リポジトリ指定にトークンや認証情報を含めることはできません。`owner/repo` または通常の Git URL を指定してください"
                .into(),
        ));
    }
    if !out.repo.is_empty()
        && (out.repo.starts_with('-')
            || out
                .repo
                .chars()
                .any(|c| c.is_whitespace() || c.is_control()))
    {
        return Err(AppError::Config(format!(
            "リポジトリ指定の書式が不正です: '{}'",
            out.repo
        )));
    }
    if out.enabled && out.repo.is_empty() {
        return Err(AppError::Config(
            "GitHub バックアップを有効にするにはリポジトリ (`owner/repo` または Git URL) を指定してください"
                .into(),
        ));
    }
    if !(1..=60).contains(&out.watch_debounce_secs) {
        return Err(AppError::Config(format!(
            "監視デバウンス秒数は 1〜60 の範囲で指定してください (現在値: {})",
            out.watch_debounce_secs
        )));
    }
    Ok(out)
}

pub fn load_github_config(paths: &Paths) -> Result<GitHubBackupConfig, AppError> {
    let cfg_path = paths.github_config();
    let text = match fs::read_to_string(&cfg_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GitHubBackupConfig::default());
        }
        Err(e) => {
            return Err(AppError::Config(format!(
                "GitHub バックアップ設定を読めません ({}): {e}",
                cfg_path.display()
            )));
        }
    };
    let mut parsed: GitHubBackupConfig = serde_json::from_str(&text).map_err(|e| {
        AppError::Config(format!(
            "GitHub バックアップ設定の JSON が壊れています ({}): {e}",
            cfg_path.display()
        ))
    })?;
    if parsed.branch.trim().is_empty() {
        parsed.branch = default_branch();
    }
    parsed.watch_debounce_secs = parsed.watch_debounce_secs.clamp(1, 60);
    validate_github_config(&parsed)
}

pub fn save_github_config(paths: &Paths, cfg: &GitHubBackupConfig) -> Result<GitHubBackupConfig, AppError> {
    let validated = validate_github_config(cfg)?;
    ensure_private_dir(&paths.data)?;
    let mut text = serde_json::to_string_pretty(&validated)
        .map_err(|e| AppError::Config(format!("設定 JSON の生成に失敗しました: {e}")))?;
    text.push('\n');
    atomic_write_text(&paths.github_config(), &text, 0o600)?;
    crate::storage::sync_github_watcher_marker(paths);
    Ok(validated)
}

pub fn remove_github_config(paths: &Paths) -> Result<(), AppError> {
    match fs::remove_file(paths.github_config()) {
        Ok(()) => {
            crate::storage::sync_github_watcher_marker(paths);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            crate::storage::sync_github_watcher_marker(paths);
            Ok(())
        }
        Err(e) => Err(AppError::Config(format!(
            "GitHub バックアップ設定を削除できません ({}): {e}",
            paths.github_config().display()
        ))),
    }
}

pub fn read_github_status(paths: &Paths) -> GitHubSyncStatus {
    let p = paths.github_status_file();
    let Ok(text) = fs::read_to_string(&p) else {
        return GitHubSyncStatus::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_github_status(paths: &Paths, status: &GitHubSyncStatus) -> Result<(), AppError> {
    ensure_private_dir(&paths.state())?;
    let mut text = serde_json::to_string_pretty(status).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    atomic_write_text(&paths.github_status_file(), &text, 0o600)?;
    Ok(())
}

fn append_github_log(
    paths: &Paths,
    status: &str,
    trigger: &str,
    sha: &str,
    changed: usize,
    message: &str,
) {
    if ensure_private_dir(&paths.state()).is_err() {
        return;
    }
    let log_path = paths.github_log_file();
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() >= MAX_LOG_BYTES {
            let rotated = paths.state().join("github-backup.log.1");
            let _ = fs::rename(&log_path, &rotated);
            let _ = fs::set_permissions(&rotated, fs::Permissions::from_mode(0o600));
        }
    }
    let sha_short: String = if sha.is_empty() {
        "-".to_string()
    } else {
        sha.chars().take(8).collect()
    };
    let line = format!(
        "{}\t{}\t{}\t{}\t{}\t{}\n",
        stamp_now(),
        one_line(status),
        one_line(trigger),
        sha_short,
        changed,
        one_line(message)
    );
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
    {
        let _ = f.write_all(line.as_bytes());
        let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600));
    }
}

pub fn read_github_log(paths: &Paths, limit: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for name in ["github-backup.log.1", "github-backup.log"] {
        let p = paths.state().join(name);
        if let Ok(text) = read_lossy(&p) {
            for l in text.lines() {
                if !l.trim().is_empty() {
                    lines.push(l.to_string());
                }
            }
        }
    }
    lines.reverse();
    lines.truncate(limit);
    lines
}

fn non_symlink_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false)
}

fn non_symlink_file(path: &Path) -> Option<fs::Metadata> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    Some(meta)
}

fn validate_rel_path(rel: &str) -> Result<(), AppError> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.contains('\\')
        || rel.contains('\0')
        || rel.chars().any(char::is_control)
    {
        return Err(AppError::Note(format!("不正なバックアップ相対パスです: '{rel}'")));
    }
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s.starts_with('.') {
                    return Err(AppError::Note(format!(
                        "隠し要素や不正なセグメントを含むパスは扱えません: '{rel}'"
                    )));
                }
            }
            _ => {
                return Err(AppError::Note(format!(
                    "不正な相対パス成分を含みます: '{rel}'"
                )));
            }
        }
    }
    Ok(())
}

fn read_checked_file(path: &Path, rel: &str) -> Result<Option<Vec<u8>>, AppError> {
    let Some(meta) = non_symlink_file(path) else {
        return Ok(None);
    };
    if meta.len() > MAX_BACKUP_FILE_BYTES {
        return Err(AppError::Note(format!(
            "ファイルサイズが上限 ({MAX_BACKUP_FILE_BYTES} バイト) を超えています: {rel}"
        )));
    }
    let bytes = fs::read(path)?;
    if bytes.len() as u64 > MAX_BACKUP_FILE_BYTES {
        return Err(AppError::Note(format!(
            "ファイルサイズが上限 ({MAX_BACKUP_FILE_BYTES} バイト) を超えています: {rel}"
        )));
    }
    Ok(Some(bytes))
}

fn check_shared_bytes(rel: &str, bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    let text = String::from_utf8_lossy(bytes);
    let kinds = find_secrets(&text);
    if !kinds.is_empty() {
        return Err(AppError::Note(format!(
            "共有記憶に秘密情報が含まれているためバックアップを中止しました ({rel}): {}",
            kinds.join(", ")
        )));
    }
    Ok(bytes.to_vec())
}

fn check_or_redact_tool_bytes(
    rel: &str,
    bytes: &[u8],
    policy: ToolSecretPolicy,
) -> Result<(Vec<u8>, bool), AppError> {
    let text = String::from_utf8_lossy(bytes);
    let kinds = find_secrets(&text);
    if kinds.is_empty() {
        return Ok((bytes.to_vec(), false));
    }
    match policy {
        ToolSecretPolicy::Abort => Err(AppError::Note(format!(
            "ツール記憶に秘密情報が含まれているためバックアップを中止しました ({rel}): {}",
            kinds.join(", ")
        ))),
        ToolSecretPolicy::Redact => {
            let redacted = redact(&text);
            let remaining = find_secrets(&redacted);
            if !remaining.is_empty() {
                return Err(AppError::Note(format!(
                    "伏せ字化後も秘密パターンが残るためバックアップを中止しました ({rel}): {}",
                    remaining.join(", ")
                )));
            }
            Ok((redacted.into_bytes(), true))
        }
    }
}

fn sorted_md_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    if !non_symlink_dir(dir) {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') || !fname.ends_with(".md") {
            continue;
        }
        if non_symlink_file(&p).is_some() {
            out.push((fname.to_string(), p));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn sorted_dir_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    if !non_symlink_dir(dir) {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if non_symlink_dir(&p) {
            out.push((name.to_string(), p));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn walk_md_non_symlink(base: &Path, cur: &Path, out: &mut Vec<(String, PathBuf)>) {
    for (fname, p) in sorted_md_entries(cur) {
        if let Ok(rel) = p.strip_prefix(base) {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            if !rel_s.is_empty() && validate_rel_path(&rel_s).is_ok() {
                out.push((rel_s, p));
            }
        }
        let _ = fname;
    }
    for (_, sub) in sorted_dir_entries(cur) {
        walk_md_non_symlink(base, &sub, out);
    }
}

fn insert_shared_file(
    files: &mut BTreeMap<String, Vec<u8>>,
    rel: String,
    path: &Path,
) -> Result<bool, AppError> {
    validate_rel_path(&rel)?;
    let Some(raw) = read_checked_file(path, &rel)? else {
        return Ok(false);
    };
    let checked = check_shared_bytes(&rel, &raw)?;
    files.insert(rel, checked);
    Ok(true)
}

fn insert_tool_file(
    files: &mut BTreeMap<String, Vec<u8>>,
    redacted_files: &mut usize,
    policy: ToolSecretPolicy,
    rel: String,
    path: &Path,
) -> Result<bool, AppError> {
    validate_rel_path(&rel)?;
    let Some(raw) = read_checked_file(path, &rel)? else {
        return Ok(false);
    };
    let (checked, was_redacted) = check_or_redact_tool_bytes(&rel, &raw, policy)?;
    if was_redacted {
        *redacted_files += 1;
    }
    files.insert(rel, checked);
    Ok(true)
}

fn collect_backup_files(paths: &Paths, cfg: &GitHubBackupConfig) -> Result<CollectedFiles, AppError> {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut counts = BackupCounts::default();
    let mut redacted_files = 0usize;

    if cfg.include_shared_notes {
        for (fname, p) in sorted_md_entries(&paths.notes()) {
            let rel = format!("shared/notes/{fname}");
            if insert_shared_file(&mut files, rel, &p)? {
                counts.shared_notes += 1;
            }
        }
    }

    if cfg.include_history {
        for (fname, p) in sorted_md_entries(&paths.history()) {
            let rel = format!("shared/history/{fname}");
            if insert_shared_file(&mut files, rel, &p)? {
                counts.history += 1;
            }
        }
    }

    if cfg.include_trash {
        for (fname, p) in sorted_md_entries(&paths.trash()) {
            let rel = format!("shared/trash/{fname}");
            if insert_shared_file(&mut files, rel, &p)? {
                counts.trash += 1;
            }
        }
    }

    if cfg.include_config && non_symlink_file(&paths.config()).is_some() {
        let parsed = load_config(paths)?;
        let mut excl_src: Vec<String> = parsed.exclude_sources.into_iter().collect();
        excl_src.sort();
        let mut excl_proj = parsed.exclude_projects;
        excl_proj.sort();
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "exclude_sources": excl_src,
            "exclude_projects": excl_proj,
        }))
        .unwrap_or_else(|_| "{}".to_string())
            + "\n";
        let checked = check_shared_bytes("shared/config.json", text.as_bytes())?;
        files.insert("shared/config.json".to_string(), checked);
        counts.config_included = true;
    }

    if cfg.include_claude_md {
        let claude_root = paths.home.join(".claude/projects");
        for (slug, slug_dir) in sorted_dir_entries(&claude_root) {
            let mem_dir = slug_dir.join("memory");
            for (fname, p) in sorted_md_entries(&mem_dir) {
                let rel = format!("tools/claude/{slug}/memory/{fname}");
                if insert_tool_file(&mut files, &mut redacted_files, cfg.tool_secret_policy, rel, &p)? {
                    counts.claude_md += 1;
                }
            }
        }
    }

    if cfg.include_codex_md {
        let codex_base = paths.home.join(".codex");
        for root_name in ["memories_v2", "memories"] {
            let root = codex_base.join(root_name);
            if !non_symlink_dir(&root) {
                continue;
            }
            for top in ["memory_summary.md", "MEMORY.md", "raw_memories.md"] {
                let p = root.join(top);
                if non_symlink_file(&p).is_some() {
                    let rel = format!("tools/codex/{root_name}/{top}");
                    if insert_tool_file(
                        &mut files,
                        &mut redacted_files,
                        cfg.tool_secret_policy,
                        rel,
                        &p,
                    )? {
                        counts.codex_md += 1;
                    }
                }
            }
            let ad_hoc = root.join("extensions/ad_hoc");
            for (fname, p) in sorted_md_entries(&ad_hoc) {
                let rel = format!("tools/codex/{root_name}/extensions/ad_hoc/{fname}");
                if insert_tool_file(&mut files, &mut redacted_files, cfg.tool_secret_policy, rel, &p)? {
                    counts.codex_md += 1;
                }
            }
            let ad_hoc_notes = ad_hoc.join("notes");
            for (fname, p) in sorted_md_entries(&ad_hoc_notes) {
                let rel = format!("tools/codex/{root_name}/extensions/ad_hoc/notes/{fname}");
                if insert_tool_file(&mut files, &mut redacted_files, cfg.tool_secret_policy, rel, &p)? {
                    counts.codex_md += 1;
                }
            }
            let skills_dir = root.join("skills");
            for (skill_name, skill_dir) in sorted_dir_entries(&skills_dir) {
                let skill_md = skill_dir.join("SKILL.md");
                if non_symlink_file(&skill_md).is_some() {
                    let rel = format!("tools/codex/{root_name}/skills/{skill_name}/SKILL.md");
                    if insert_tool_file(
                        &mut files,
                        &mut redacted_files,
                        cfg.tool_secret_policy,
                        rel,
                        &skill_md,
                    )? {
                        counts.codex_md += 1;
                    }
                }
            }
            let rollout_dir = root.join("rollout_summaries");
            for (fname, p) in sorted_md_entries(&rollout_dir) {
                let rel = format!("tools/codex/{root_name}/rollout_summaries/{fname}");
                if insert_tool_file(&mut files, &mut redacted_files, cfg.tool_secret_policy, rel, &p)? {
                    counts.codex_md += 1;
                }
            }
        }
    }

    if cfg.include_antigravity_md {
        let gemini_base = paths.home.join(".gemini");
        for root_name in ["antigravity", "antigravity-cli"] {
            let root = gemini_base.join(root_name);
            if !non_symlink_dir(&root) {
                continue;
            }
            let brain_dir = root.join("brain");
            for (cid, cid_dir) in sorted_dir_entries(&brain_dir) {
                for (fname, p) in sorted_md_entries(&cid_dir) {
                    let rel = format!("tools/antigravity/{root_name}/brain/{cid}/{fname}");
                    if insert_tool_file(
                        &mut files,
                        &mut redacted_files,
                        cfg.tool_secret_policy,
                        rel,
                        &p,
                    )? {
                        counts.antigravity_md += 1;
                    }
                }
            }
            let know_dir = root.join("knowledge");
            if non_symlink_dir(&know_dir) {
                let mut found = Vec::new();
                walk_md_non_symlink(&know_dir, &know_dir, &mut found);
                for (sub_rel, p) in found {
                    let rel = format!("tools/antigravity/{root_name}/knowledge/{sub_rel}");
                    if insert_tool_file(
                        &mut files,
                        &mut redacted_files,
                        cfg.tool_secret_policy,
                        rel,
                        &p,
                    )? {
                        counts.antigravity_md += 1;
                    }
                }
            }
        }
    }

    counts.total_files = files.len();
    Ok(CollectedFiles {
        files,
        counts,
        redacted_files,
    })
}

fn build_git_cmd(cwd: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("LC_ALL", "C");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15 -o StrictHostKeyChecking=accept-new",
        );
    }
    cmd
}

struct CmdOut {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<CmdOut, AppError> {
    let mut cmd = build_git_cmd(cwd);
    cmd.args(args);
    let out = cmd
        .output()
        .map_err(|e| AppError::Io(format!("git の実行に失敗しました: {e}")))?;
    Ok(CmdOut {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn run_git_checked(cwd: Option<&Path>, args: &[&str], err_prefix: &str) -> Result<String, AppError> {
    let res = run_git(cwd, args)?;
    if !res.success {
        let detail = res.stderr.trim();
        let detail_alt = if detail.is_empty() {
            res.stdout.trim()
        } else {
            detail
        };
        return Err(AppError::Io(format!("{err_prefix}: {detail_alt}")));
    }
    Ok(res.stdout)
}

fn run_gh(args: &[&str]) -> Result<CmdOut, AppError> {
    let mut cmd = Command::new("gh");
    cmd.args(args);
    cmd.env("GH_PROMPT_DISABLED", "1");
    cmd.env("LC_ALL", "C");
    let out = cmd
        .output()
        .map_err(|e| AppError::Io(format!("gh の実行に失敗しました: {e}")))?;
    Ok(CmdOut {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

pub fn resolve_remote_url(repo: &str) -> String {
    let trimmed = repo.trim();
    if is_owner_repo_slug(trimmed) {
        let proto = run_gh(&["config", "get", "git_protocol"])
            .ok()
            .filter(|o| o.success)
            .map(|o| o.stdout.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if proto == "ssh" {
            format!("git@github.com:{trimmed}.git")
        } else {
            format!("https://github.com/{trimmed}.git")
        }
    } else {
        trimmed.to_string()
    }
}

pub fn check_github_env(paths: &Paths, cfg_opt: Option<&GitHubBackupConfig>) -> GitHubEnvInfo {
    let mut info = GitHubEnvInfo::default();
    if let Ok(out) = run_git(None, &["--version"]) {
        if out.success {
            info.git_available = true;
            info.git_version = out.stdout.trim().to_string();
        }
    }
    if let Ok(out) = run_gh(&["--version"]) {
        if out.success {
            info.gh_available = true;
        }
    }
    if info.gh_available {
        if let Ok(out) = run_gh(&["api", "user", "--jq", ".login"]) {
            if out.success && !out.stdout.trim().is_empty() {
                info.gh_authenticated = true;
                info.gh_user = out.stdout.trim().to_string();
            }
        }
        if let Ok(out) = run_gh(&["config", "get", "git_protocol"]) {
            if out.success && !out.stdout.trim().is_empty() {
                info.gh_protocol = out.stdout.trim().to_string();
            }
        }
    }

    let cfg_storage;
    let effective_cfg = match cfg_opt {
        Some(c) => Some(c),
        None => {
            cfg_storage = load_github_config(paths).ok();
            cfg_storage.as_ref()
        }
    };

    if let Some(cfg) = effective_cfg {
        if !cfg.repo.trim().is_empty() {
            info.repo_resolved_url = resolve_remote_url(&cfg.repo);
            if info.gh_available {
                if let Some(slug) = extract_github_slug(&cfg.repo) {
                    if let Ok(out) = run_gh(&["repo", "view", &slug, "--json", "isPrivate,url"]) {
                        if out.success {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out.stdout) {
                                let is_priv = v.get("isPrivate").and_then(|x| x.as_bool());
                                info.repo_is_private = is_priv;
                                info.repo_web_url = v
                                    .get("url")
                                    .and_then(|x| x.as_str())
                                    .map(str::to_string);
                                if is_priv == Some(false) {
                                    info.warning = Some(format!(
                                        "警告: 接続先リポジトリ {slug} は公開 (Public) です。Private リポジトリの利用を強く推奨します。"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    info
}

pub fn repo_web_url(repo: &str) -> Option<String> {
    extract_github_slug(repo).map(|slug| format!("https://github.com/{slug}"))
}

fn parse_repo_list_json(raw: &str) -> Result<Vec<GitHubRepoItem>, AppError> {
    let items: Vec<serde_json::Value> = serde_json::from_str(raw)
        .map_err(|e| AppError::Io(format!("gh repo list の JSON 解析に失敗しました: {e}")))?;
    let mut out = Vec::with_capacity(items.len());
    for v in items {
        let name_with_owner = v
            .get("nameWithOwner")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if name_with_owner.is_empty() {
            continue;
        }
        let is_private = v.get("isPrivate").and_then(|x| x.as_bool()).unwrap_or(false);
        let description = v
            .get("description")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let default_branch = v
            .get("defaultBranchRef")
            .and_then(|x| x.get("name"))
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("main")
            .to_string();
        let url = v
            .get("url")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("https://github.com/{name_with_owner}"));
        out.push(GitHubRepoItem {
            name_with_owner,
            is_private,
            description,
            default_branch,
            url,
        });
    }
    out.sort_by(|a, b| {
        let a_pref = a
            .name_with_owner
            .to_ascii_lowercase()
            .ends_with("/agent-memory-backup");
        let b_pref = b
            .name_with_owner
            .to_ascii_lowercase()
            .ends_with("/agent-memory-backup");
        b.is_private
            .cmp(&a.is_private)
            .then_with(|| b_pref.cmp(&a_pref))
            .then_with(|| {
                a.name_with_owner
                    .to_ascii_lowercase()
                    .cmp(&b.name_with_owner.to_ascii_lowercase())
            })
    });
    Ok(out)
}

pub fn list_user_repos(limit: usize) -> Result<Vec<GitHubRepoItem>, AppError> {
    let auth = run_gh(&["api", "user", "--jq", ".login"])?;
    if !auth.success || auth.stdout.trim().is_empty() {
        return Err(AppError::Config(
            "GitHub CLI (gh) でログインしていません。ステップ 1 の「GitHub にログイン…」から認証してください".into(),
        ));
    }
    let lim = limit.clamp(1, 100).to_string();
    let out = run_gh(&[
        "repo",
        "list",
        "--limit",
        &lim,
        "--json",
        "nameWithOwner,isPrivate,description,defaultBranchRef,url",
    ])?;
    if !out.success {
        let msg = if out.stderr.trim().is_empty() {
            out.stdout.trim()
        } else {
            out.stderr.trim()
        };
        return Err(AppError::Io(format!(
            "リポジトリ一覧の取得に失敗しました: {msg}"
        )));
    }
    parse_repo_list_json(&out.stdout)
}

fn run_systemctl_user(args: &[&str]) -> Option<CmdOut> {
    let mut cmd = Command::new("systemctl");
    cmd.arg("--user");
    cmd.args(args);
    cmd.env("LC_ALL", "C");
    cmd.output().ok().map(|out| CmdOut {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

pub fn check_watcher_service_state() -> WatcherServiceState {
    if let Some(out) = run_systemctl_user(&["is-active", "agent-memory-github-backup.service"]) {
        if out.success && out.stdout.trim() == "active" {
            return WatcherServiceState::Active;
        }
    } else {
        return WatcherServiceState::Unknown;
    }

    if let Some(out) = run_systemctl_user(&["is-active", "agent-memory-github-backup.path"]) {
        if out.success && out.stdout.trim() == "active" {
            return WatcherServiceState::PathWaiting;
        }
    }

    if let Some(out) =
        run_systemctl_user(&["list-unit-files", "agent-memory-github-backup.service"])
    {
        if out.stdout.contains("agent-memory-github-backup.service") {
            return WatcherServiceState::Inactive;
        }
        if out.success {
            return WatcherServiceState::NotInstalled;
        }
    }

    WatcherServiceState::Unknown
}

pub fn create_private_repo(repo_name: &str, description: &str) -> Result<(String, String), AppError> {
    let trimmed = repo_name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(AppError::Config(format!(
            "リポジトリ名が不正です: '{repo_name}'"
        )));
    }
    let valid = if let Some((owner, name)) = trimmed.split_once('/') {
        !name.contains('/') && is_valid_slug_part(owner) && is_valid_slug_part(name)
    } else {
        is_valid_slug_part(trimmed)
    };
    if !valid {
        return Err(AppError::Config(format!(
            "リポジトリ名は `repo-name` または `owner/repo-name` 形式で指定してください: '{repo_name}'"
        )));
    }

    let auth = run_gh(&["api", "user", "--jq", ".login"])?;
    if !auth.success || auth.stdout.trim().is_empty() {
        return Err(AppError::Config(
            "GitHub CLI (gh) でログインしていません。`gh auth login` を実行してください".into(),
        ));
    }

    let desc = one_line(description);
    let mut args = vec!["repo", "create", trimmed, "--private"];
    if !desc.is_empty() {
        args.push("--description");
        args.push(&desc);
    }
    let created = run_gh(&args)?;
    if !created.success {
        let msg = if created.stderr.trim().is_empty() {
            created.stdout.trim()
        } else {
            created.stderr.trim()
        };
        return Err(AppError::Io(format!(
            "Private リポジトリの作成に失敗しました: {msg}"
        )));
    }

    let owner = auth.stdout.trim();
    let lookup_slug = if trimmed.contains('/') {
        trimmed.to_string()
    } else {
        format!("{owner}/{trimmed}")
    };
    let view = run_gh(&[
        "repo",
        "view",
        &lookup_slug,
        "--json",
        "nameWithOwner,isPrivate,url",
    ])?;
    if !view.success {
        return Ok((lookup_slug.clone(), created.stdout.trim().to_string()));
    }
    let val: serde_json::Value = serde_json::from_str(&view.stdout).unwrap_or_default();
    let is_priv = val.get("isPrivate").and_then(|x| x.as_bool());
    if is_priv != Some(true) {
        return Err(AppError::Config(format!(
            "作成されたリポジトリが Private ではありません: {lookup_slug}"
        )));
    }
    let nwo = val
        .get("nameWithOwner")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&lookup_slug)
        .to_string();
    let url = val
        .get("url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Ok((nwo, url))
}

fn git_head_exists(mirror: &Path) -> bool {
    run_git(Some(mirror), &["rev-parse", "--verify", "HEAD"])
        .map(|o| o.success)
        .unwrap_or(false)
}

fn git_remote_branch_exists(mirror: &Path, branch: &str) -> bool {
    let refname = format!("refs/remotes/origin/{branch}");
    run_git(Some(mirror), &["rev-parse", "--verify", &refname])
        .map(|o| o.success)
        .unwrap_or(false)
}

fn count_ahead_commits(mirror: &Path, branch: &str) -> usize {
    if !git_head_exists(mirror) {
        return 0;
    }
    let range = if git_remote_branch_exists(mirror, branch) {
        format!("origin/{branch}..HEAD")
    } else {
        "HEAD".to_string()
    };
    run_git(Some(mirror), &["rev-list", "--count", &range])
        .ok()
        .filter(|o| o.success)
        .and_then(|o| o.stdout.trim().parse::<usize>().ok())
        .unwrap_or(0)
}

fn git_identity_args(mirror: &Path) -> Vec<&'static str> {
    let has_name = run_git(Some(mirror), &["config", "--get", "user.name"])
        .map(|o| o.success && !o.stdout.trim().is_empty())
        .unwrap_or(false);
    let has_email = run_git(Some(mirror), &["config", "--get", "user.email"])
        .map(|o| o.success && !o.stdout.trim().is_empty())
        .unwrap_or(false);
    let mut args = Vec::new();
    if !has_name {
        args.extend_from_slice(&["-c", "user.name=agent-memory"]);
    }
    if !has_email {
        args.extend_from_slice(&["-c", "user.email=agent-memory@local"]);
    }
    args
}

fn clean_working_tree_except_git(mirror: &Path) {
    let Ok(rd) = fs::read_dir(mirror) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.file_name().and_then(|s| s.to_str()) == Some(".git") {
            continue;
        }
        if p.is_dir() && !p.is_symlink() {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
}

fn ensure_mirror_repo(mirror: &Path, remote_url: &str, branch: &str) -> Result<(), AppError> {
    ensure_private_dir(mirror)?;
    if !mirror.join(".git").exists() {
        let init_res = run_git(Some(mirror), &["init", "-b", branch])?;
        if !init_res.success {
            run_git_checked(Some(mirror), &["init"], "git init に失敗しました")?;
            let head_ref = format!("refs/heads/{branch}");
            run_git_checked(
                Some(mirror),
                &["symbolic-ref", "HEAD", &head_ref],
                "初期ブランチの設定に失敗しました",
            )?;
        }
    }
    let _ = run_git(Some(mirror), &["config", "core.quotepath", "false"]);
    let cur_origin = run_git(Some(mirror), &["remote", "get-url", "origin"])?;
    if !cur_origin.success {
        run_git_checked(
            Some(mirror),
            &["remote", "add", "origin", remote_url],
            "Git リモートの追加に失敗しました",
        )?;
    } else if cur_origin.stdout.trim() != remote_url {
        run_git_checked(
            Some(mirror),
            &["remote", "set-url", "origin", remote_url],
            "Git リモート URL の更新に失敗しました",
        )?;
    }

    let head_ok = git_head_exists(mirror);
    if !head_ok {
        let head_ref = format!("refs/heads/{branch}");
        let _ = run_git(Some(mirror), &["symbolic-ref", "HEAD", &head_ref]);
        let _ = run_git(Some(mirror), &["fetch", "--depth=50", "origin", branch]);
        let remote_ref = format!("origin/{branch}");
        if git_remote_branch_exists(mirror, branch) {
            run_git_checked(
                Some(mirror),
                &["checkout", "-B", branch, &remote_ref],
                "既存リモートブランチのチェックアウトに失敗しました",
            )?;
        }
    } else {
        let cur_branch = run_git(Some(mirror), &["symbolic-ref", "--short", "HEAD"])
            .ok()
            .filter(|o| o.success)
            .map(|o| o.stdout.trim().to_string())
            .unwrap_or_default();
        if cur_branch != branch {
            let local_ref = format!("refs/heads/{branch}");
            let has_local = run_git(Some(mirror), &["rev-parse", "--verify", &local_ref])
                .map(|o| o.success)
                .unwrap_or(false);
            if has_local {
                run_git_checked(
                    Some(mirror),
                    &["checkout", branch],
                    "バックアップブランチへの切り替えに失敗しました",
                )?;
            } else {
                let _ = run_git(Some(mirror), &["fetch", "--depth=50", "origin", branch]);
                let remote_ref = format!("origin/{branch}");
                if git_remote_branch_exists(mirror, branch) {
                    run_git_checked(
                        Some(mirror),
                        &["checkout", "-B", branch, &remote_ref],
                        "リモートブランチへの切り替えに失敗しました",
                    )?;
                } else {
                    run_git_checked(
                        Some(mirror),
                        &["checkout", "--orphan", branch],
                        "新規ブランチの作成に失敗しました",
                    )?;
                    let _ = run_git(Some(mirror), &["rm", "-rf", "--cached", "."]);
                    clean_working_tree_except_git(mirror);
                }
            }
        }
    }
    Ok(())
}

fn collect_existing_files_under(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&p);
            continue;
        }
        if meta.is_dir() {
            collect_existing_files_under(base, &p, out);
            if fs::read_dir(&p).map(|mut it| it.next().is_none()).unwrap_or(false) {
                let _ = fs::remove_dir(&p);
            }
        } else if meta.is_file() {
            out.push(p);
        }
    }
}

fn prune_empty_dirs(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() && !p.is_symlink() {
            prune_empty_dirs(&p);
            if fs::read_dir(&p).map(|mut it| it.next().is_none()).unwrap_or(false) {
                let _ = fs::remove_dir(&p);
            }
        }
    }
}

fn write_mirror_file_if_changed(target: &Path, content: &[u8]) -> Result<(), AppError> {
    if let Ok(existing) = fs::read(target) {
        if existing == content {
            return Ok(());
        }
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let pid = std::process::id();
    let tmp = reserve_file(parent, |suf| format!(".{fname}.{pid}{suf}.tmp"))?;
    let res = (|| -> Result<(), std::io::Error> {
        let mut f = OpenOptions::new().write(true).truncate(true).open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        set_mode_if_supported(&tmp, 0o600)?;
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res?;
    Ok(())
}

fn sync_mirror_tree(mirror: &Path, collected: &CollectedFiles) -> Result<(), AppError> {
    let mut target_files = collected.files.clone();
    target_files.insert(
        ".gitignore".to_string(),
        b".DS_Store\n*.tmp\n*.swp\n".to_vec(),
    );

    for root_sub in ["shared", "tools"] {
        let sub_dir = mirror.join(root_sub);
        if sub_dir.exists() {
            let mut existing = Vec::new();
            collect_existing_files_under(mirror, &sub_dir, &mut existing);
            for p in existing {
                if let Ok(rel) = p.strip_prefix(mirror) {
                    let rel_s = rel.to_string_lossy().replace('\\', "/");
                    if !target_files.contains_key(&rel_s) {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
            prune_empty_dirs(&sub_dir);
        }
    }

    for (rel, bytes) in &target_files {
        write_mirror_file_if_changed(&mirror.join(rel), bytes)?;
    }
    Ok(())
}

fn write_mirror_metadata(mirror: &Path, branch: &str, collected: &CollectedFiles) -> Result<(), AppError> {
    let now = stamp_now();
    let manifest = serde_json::to_string_pretty(&serde_json::json!({
        "format": BACKUP_MANIFEST_FORMAT,
        "schema_version": BACKUP_SCHEMA_VERSION,
        "updated_at": now,
        "app_version": env!("CARGO_PKG_VERSION"),
        "branch": branch,
        "counts": collected.counts,
        "redacted_files": collected.redacted_files,
    }))
    .unwrap_or_else(|_| "{}".to_string())
        + "\n";
    write_mirror_file_if_changed(&mirror.join("manifest.json"), manifest.as_bytes())?;

    let c = &collected.counts;
    let readme = format!(
        "# AI 共有記憶 バックアップ (agent-memory)\n\n\
         このリポジトリは `agent-memory` によって自動管理されています。\n\n\
         ## バックアップ対象\n\n\
         - `shared/notes/` — 共有ノート ({} 件)\n\
         - `shared/history/` — 変更履歴 ({} 件)\n\
         - `shared/trash/` — ゴミ箱 ({} 件)\n\
         - `shared/config.json` — 除外設定 ({})\n\
         - `tools/claude/` — Claude Code Markdown 記憶 ({} 件)\n\
         - `tools/codex/` — Codex Markdown 記憶 ({} 件)\n\
         - `tools/antigravity/` — Antigravity Markdown 記憶 ({} 件)\n\n\
         合計 {} 件（最終更新: {now}）\n",
        c.shared_notes,
        c.history,
        c.trash,
        if c.config_included { "あり" } else { "なし" },
        c.claude_md,
        c.codex_md,
        c.antigravity_md,
        c.total_files,
    );
    write_mirror_file_if_changed(&mirror.join("README.md"), readme.as_bytes())?;
    Ok(())
}

fn summarize_porcelain(status_stdout: &str) -> (usize, usize, usize, usize) {
    let mut added = 0usize;
    let mut modified = 0usize;
    let mut deleted = 0usize;
    let mut total = 0usize;
    for line in status_stdout.lines() {
        if line.len() < 3 {
            continue;
        }
        total += 1;
        let xy = &line.as_bytes()[..2];
        if xy == b"??" || xy.contains(&b'A') {
            added += 1;
        } else if xy.contains(&b'D') {
            deleted += 1;
        } else {
            modified += 1;
        }
    }
    (total, added, modified, deleted)
}

fn push_with_rebase(mirror: &Path, branch: &str) -> Result<(), AppError> {
    let first = run_git(Some(mirror), &["push", "-u", "origin", branch])?;
    if first.success {
        return Ok(());
    }

    let first_err = if first.stderr.trim().is_empty() {
        first.stdout.trim().to_string()
    } else {
        first.stderr.trim().to_string()
    };

    let fetch = run_git(Some(mirror), &["fetch", "origin", branch])?;
    if fetch.success && git_remote_branch_exists(mirror, branch) {
        let ahead_behind = run_git(
            Some(mirror),
            &["rev-list", "--left-right", "--count", &format!("HEAD...origin/{branch}")],
        )?;
        let behind = ahead_behind
            .stdout
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        if behind > 0 {
            let id_args = git_identity_args(mirror);
            let remote_ref = format!("origin/{branch}");
            let mut rebase_args = id_args.clone();
            rebase_args.extend(["rebase", &remote_ref]);
            let mut rebase = run_git(Some(mirror), &rebase_args)?;
            let mut resolved_ok = rebase.success;
            if !resolved_ok {
                for _ in 0..20 {
                    let unmerged = run_git(
                        Some(mirror),
                        &["diff", "--name-only", "--diff-filter=U"],
                    )?;
                    let conflicts: Vec<&str> = unmerged
                        .stdout
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    let metadata_only = !conflicts.is_empty()
                        && conflicts
                            .iter()
                            .all(|f| matches!(*f, "README.md" | "manifest.json"));
                    if !metadata_only {
                        break;
                    }
                    // rebase 中の --theirs はローカル側のリプレイ対象コミットを指す
                    for f in &conflicts {
                        let _ = run_git(Some(mirror), &["checkout", "--theirs", "--", f]);
                        let _ = run_git(Some(mirror), &["add", "--", f]);
                    }
                    let mut cont_cmd = build_git_cmd(Some(mirror));
                    cont_cmd.env("GIT_EDITOR", "true");
                    for a in &id_args {
                        cont_cmd.arg(a);
                    }
                    cont_cmd.args(["rebase", "--continue"]);
                    let cont_out = cont_cmd
                        .output()
                        .map_err(|e| AppError::Io(format!("git rebase --continue 失敗: {e}")))?;
                    rebase = CmdOut {
                        success: cont_out.status.success(),
                        stdout: String::from_utf8_lossy(&cont_out.stdout).into_owned(),
                        stderr: String::from_utf8_lossy(&cont_out.stderr).into_owned(),
                    };
                    if rebase.success {
                        resolved_ok = true;
                        break;
                    }
                }
            }
            if !resolved_ok {
                let _ = run_git(Some(mirror), &["rebase", "--abort"]);
                let detail = if rebase.stderr.trim().is_empty() {
                    rebase.stdout.trim()
                } else {
                    rebase.stderr.trim()
                };
                return Err(AppError::Io(format!(
                    "リモートの変更と競合したためプッシュできませんでした（自動 rebase を中止しました）: {detail}"
                )));
            }
            let retry = run_git(Some(mirror), &["push", "-u", "origin", branch])?;
            if retry.success {
                return Ok(());
            }
            let retry_err = if retry.stderr.trim().is_empty() {
                retry.stdout.trim()
            } else {
                retry.stderr.trim()
            };
            return Err(AppError::Io(format!("git push に失敗しました: {retry_err}")));
        }
    }

    Err(AppError::Io(format!("git push に失敗しました: {first_err}")))
}

fn read_and_clear_pending(paths: &Paths) -> Option<PendingEvent> {
    let p = paths.github_pending_file();
    let text = fs::read_to_string(&p).ok();
    let _ = fs::remove_file(&p);
    text.and_then(|t| serde_json::from_str::<PendingEvent>(&t).ok())
}

fn sync_inner(paths: &Paths, opts: &SyncOptions) -> Result<SyncReport, AppError> {
    let cfg = load_github_config(paths)?;
    let now = stamp_now();
    let mut prev_status = read_github_status(paths);

    if !cfg.enabled {
        let _ = fs::remove_file(paths.github_pending_file());
        let st = GitHubSyncStatus {
            last_attempt_at: now,
            last_status: "disabled".to_string(),
            last_trigger: opts.trigger.clone(),
            last_reason: opts.reason.clone(),
            last_error: String::new(),
            ..prev_status
        };
        let _ = write_github_status(paths, &st);
        return Ok(SyncReport {
            deferred: false,
            committed: false,
            pushed: false,
            commit_sha: if st.last_commit.is_empty() {
                None
            } else {
                Some(st.last_commit.clone())
            },
            changed_files: 0,
            redacted_files: 0,
            counts: BackupCounts::default(),
            status: st,
        });
    }

    let mut cur_trigger = opts.trigger.clone();
    let mut cur_reason = opts.reason.clone();
    let mut total_committed = false;
    let mut total_pushed = false;
    let mut total_changed = 0usize;
    let mut last_sha: Option<String> = None;
    let mut last_counts = BackupCounts::default();
    let mut last_redacted = 0usize;

    for pass in 0..MAX_COALESCE_PASSES {
        if let Some(ev) = read_and_clear_pending(paths) {
            if pass > 0 || (cur_trigger == "background" && !ev.trigger.is_empty()) {
                cur_trigger = ev.trigger;
                cur_reason = ev.reason;
            }
        }

        let mirror = paths.github_mirror_dir();
        let remote_url = resolve_remote_url(&cfg.repo);

        let collected = match collect_backup_files(paths, &cfg) {
            Ok(c) => c,
            Err(e) => {
                let pending = count_ahead_commits(&mirror, &cfg.branch);
                let st = GitHubSyncStatus {
                    last_attempt_at: stamp_now(),
                    last_success_at: prev_status.last_success_at.clone(),
                    last_status: "error".to_string(),
                    last_commit: prev_status.last_commit.clone(),
                    last_trigger: cur_trigger.clone(),
                    last_reason: cur_reason.clone(),
                    last_error: e.to_string(),
                    pending_commits: pending,
                    changed_files: 0,
                    redacted_files: 0,
                    total_files: prev_status.total_files,
                };
                let _ = write_github_status(paths, &st);
                append_github_log(paths, "error", &cur_trigger, &st.last_commit, 0, &e.to_string());
                return Err(e);
            }
        };

        last_counts = collected.counts.clone();
        last_redacted = collected.redacted_files;

        if let Err(e) = ensure_mirror_repo(&mirror, &remote_url, &cfg.branch)
            .and_then(|()| sync_mirror_tree(&mirror, &collected))
        {
            let pending = count_ahead_commits(&mirror, &cfg.branch);
            let st = GitHubSyncStatus {
                last_attempt_at: stamp_now(),
                last_success_at: prev_status.last_success_at.clone(),
                last_status: "error".to_string(),
                last_commit: prev_status.last_commit.clone(),
                last_trigger: cur_trigger.clone(),
                last_reason: cur_reason.clone(),
                last_error: e.to_string(),
                pending_commits: pending,
                changed_files: 0,
                redacted_files: last_redacted,
                total_files: collected.counts.total_files,
            };
            let _ = write_github_status(paths, &st);
            append_github_log(paths, "error", &cur_trigger, &st.last_commit, 0, &e.to_string());
            return Err(e);
        }

        let unborn = !git_head_exists(&mirror);
        let st_out = run_git_checked(
            Some(&mirror),
            &["status", "--porcelain", "--", "shared", "tools", ".gitignore"],
            "git status の取得に失敗しました",
        )?;
        let (changed_count, added, modified, deleted) = summarize_porcelain(&st_out);

        let mut committed_this_pass = false;
        if changed_count > 0 || unborn {
            write_mirror_metadata(&mirror, &cfg.branch, &collected)?;
            run_git_checked(Some(&mirror), &["add", "-A"], "git add に失敗しました")?;
            let full_st = run_git_checked(
                Some(&mirror),
                &["status", "--porcelain"],
                "git status の取得に失敗しました",
            )?;
            if !full_st.trim().is_empty() || unborn {
                let subj_trigger = one_line(&cur_trigger);
                let subj_reason = one_line(&cur_reason);
                let subject: String = format!(
                    "backup({}): {} (+{} ~{} -{})",
                    if subj_trigger.is_empty() { "sync" } else { &subj_trigger },
                    if subj_reason.is_empty() { "記憶の更新" } else { &subj_reason },
                    added,
                    modified,
                    deleted
                )
                .chars()
                .take(120)
                .collect();
                let c = &collected.counts;
                let body = format!(
                    "shared_notes: {}\nhistory: {}\ntrash: {}\nconfig: {}\nclaude_md: {}\ncodex_md: {}\nantigravity_md: {}\nredacted_files: {}",
                    c.shared_notes,
                    c.history,
                    c.trash,
                    if c.config_included { "yes" } else { "no" },
                    c.claude_md,
                    c.codex_md,
                    c.antigravity_md,
                    collected.redacted_files,
                );
                let mut commit_args = git_identity_args(&mirror);
                commit_args.extend(["commit", "-m", &subject, "-m", &body]);
                run_git_checked(Some(mirror.as_path()), &commit_args, "git commit に失敗しました")?;
                committed_this_pass = true;
                total_committed = true;
                total_changed += changed_count.max(1);
            }
        }

        let head_sha = if git_head_exists(&mirror) {
            Some(
                run_git_checked(Some(&mirror), &["rev-parse", "HEAD"], "HEAD 取得に失敗しました")?
                    .trim()
                    .to_string(),
            )
        } else {
            None
        };
        if let Some(ref s) = head_sha {
            last_sha = Some(s.clone());
        }

        let needs_push = opts.push
            && (committed_this_pass
                || (git_head_exists(&mirror) && !git_remote_branch_exists(&mirror, &cfg.branch))
                || count_ahead_commits(&mirror, &cfg.branch) > 0);

        if needs_push {
            if let Err(e) = push_with_rebase(&mirror, &cfg.branch) {
                let pending = count_ahead_commits(&mirror, &cfg.branch);
                let sha_now = run_git(Some(&mirror), &["rev-parse", "HEAD"])
                    .ok()
                    .filter(|o| o.success)
                    .map(|o| o.stdout.trim().to_string())
                    .unwrap_or_default();
                let st = GitHubSyncStatus {
                    last_attempt_at: stamp_now(),
                    last_success_at: prev_status.last_success_at.clone(),
                    last_status: "error".to_string(),
                    last_commit: sha_now.clone(),
                    last_trigger: cur_trigger.clone(),
                    last_reason: cur_reason.clone(),
                    last_error: e.to_string(),
                    pending_commits: pending,
                    changed_files: changed_count,
                    redacted_files: last_redacted,
                    total_files: collected.counts.total_files,
                };
                let _ = write_github_status(paths, &st);
                append_github_log(paths, "error", &cur_trigger, &sha_now, changed_count, &e.to_string());
                return Err(e);
            }
            total_pushed = true;
            if let Ok(sha) = run_git_checked(Some(&mirror), &["rev-parse", "HEAD"], "HEAD 取得に失敗しました") {
                last_sha = Some(sha.trim().to_string());
            }
        }

        let pending_after = count_ahead_commits(&mirror, &cfg.branch);
        let sha_str = last_sha.clone().unwrap_or_default();
        let moment = stamp_now();
        let status_code = if committed_this_pass || total_pushed {
            "ok"
        } else {
            "noop"
        };
        let new_status = GitHubSyncStatus {
            last_attempt_at: moment.clone(),
            last_success_at: if status_code == "ok" || prev_status.last_success_at.is_empty() {
                moment
            } else {
                prev_status.last_success_at.clone()
            },
            last_status: status_code.to_string(),
            last_commit: sha_str.clone(),
            last_trigger: cur_trigger.clone(),
            last_reason: cur_reason.clone(),
            last_error: String::new(),
            pending_commits: pending_after,
            changed_files: changed_count,
            redacted_files: last_redacted,
            total_files: collected.counts.total_files,
        };
        let _ = write_github_status(paths, &new_status);
        if committed_this_pass || total_pushed || prev_status.last_status == "error" {
            let msg = if committed_this_pass {
                cur_reason.as_str()
            } else if total_pushed {
                "未送信コミットをプッシュ"
            } else {
                "エラーから復旧（変更なし）"
            };
            append_github_log(paths, status_code, &cur_trigger, &sha_str, changed_count, msg);
        }
        prev_status = new_status;

        if !paths.github_pending_file().exists() {
            break;
        }
    }

    Ok(SyncReport {
        deferred: false,
        committed: total_committed,
        pushed: total_pushed,
        commit_sha: last_sha,
        changed_files: total_changed,
        redacted_files: last_redacted,
        counts: last_counts,
        status: prev_status,
    })
}

pub fn sync_with_lock(paths: &Paths, opts: &SyncOptions) -> Result<SyncReport, AppError> {
    let Some(_guard) = acquire_lock(paths, opts.background)? else {
        return Ok(SyncReport {
            deferred: true,
            committed: false,
            pushed: false,
            commit_sha: None,
            changed_files: 0,
            redacted_files: 0,
            counts: BackupCounts::default(),
            status: read_github_status(paths),
        });
    };
    sync_inner(paths, opts)
}

fn resolve_agent_memory_exe() -> PathBuf {
    if let Some(p) = std::env::var_os("AGENT_MEMORY_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Ok(cur) = std::env::current_exe() {
        let fname = cur.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if (fname == "agent-memory" || fname == "agent-memory-bin") && cur.is_file() {
            return cur;
        }
        if let Some(parent) = cur.parent() {
            for cand in ["agent-memory", "agent-memory-bin"] {
                let p = parent.join(cand);
                if p.is_file() {
                    return p;
                }
            }
        }
    }
    PathBuf::from("agent-memory")
}

/// 記憶更新時に呼び出す非同期・非破壊の自動バックアップ発火フック。
pub fn trigger_auto_backup(paths: &Paths, trigger: &str, reason: &str) {
    if std::env::var_os("AGENT_MEMORY_DISABLE_AUTO_BACKUP").is_some_and(|v| !v.is_empty()) {
        return;
    }
    if !paths.github_config().is_file() {
        return;
    }
    let Ok(cfg) = load_github_config(paths) else {
        return;
    };
    if !cfg.enabled || !cfg.auto_backup || cfg.repo.trim().is_empty() {
        return;
    }

    let clean_trigger = {
        let t = one_line(trigger);
        if t.is_empty() { "update".to_string() } else { t }
    };
    let clean_reason = {
        let r = one_line(reason);
        if r.is_empty() { "記憶の更新".to_string() } else { r }
    };

    if std::env::var_os("AGENT_MEMORY_SYNC_BACKUP").is_some_and(|v| !v.is_empty()) {
        let _ = sync_with_lock(
            paths,
            &SyncOptions {
                push: true,
                background: false,
                trigger: clean_trigger,
                reason: clean_reason,
            },
        );
        return;
    }

    if ensure_private_dir(&paths.state()).is_ok() {
        let payload = serde_json::to_string(&PendingEvent {
            trigger: clean_trigger.clone(),
            reason: clean_reason.clone(),
            ts: stamp_now(),
        })
        .unwrap_or_default();
        let _ = atomic_write_text(&paths.github_pending_file(), &payload, 0o600);
    }

    let exe = resolve_agent_memory_exe();
    let mut cmd = Command::new(exe);
    cmd.args([
        "github",
        "sync",
        "--background",
        "--trigger",
        &clean_trigger,
        "--reason",
        &clean_reason,
    ]);
    cmd.env("AGENT_MEMORY_HOME", &paths.data);
    cmd.env("AGENT_MEMORY_CACHE", &paths.cache);
    cmd.env("AGENT_MEMORY_SOURCES_HOME", &paths.home);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    if let Ok(mut child) = cmd.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn validate_single_md_name(name: &str, label: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name != name.trim()
        || name.starts_with('.')
        || !name.ends_with(".md")
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
        || name.chars().any(char::is_control)
    {
        return Err(AppError::Note(format!(
            "{label} のファイル名が不正です: '{name}'"
        )));
    }
    Ok(())
}

fn read_git_tree_blobs(mirror: &Path, rev: &str) -> Result<Vec<(String, Vec<u8>)>, AppError> {
    let out = Command::new("git")
        .current_dir(mirror)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .args(["ls-tree", "-r", "-z", "--full-tree", rev])
        .output()
        .map_err(|e| AppError::Io(format!("git ls-tree の実行に失敗しました: {e}")))?;
    if !out.status.success() {
        return Err(AppError::Io(format!(
            "git ls-tree に失敗しました: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }

    let mut targets: Vec<(String, String)> = Vec::new();
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let header = String::from_utf8_lossy(&rec[..tab_pos]);
        let path = String::from_utf8_lossy(&rec[tab_pos + 1..]).into_owned();
        let mut cols = header.split_whitespace();
        let mode = cols.next().unwrap_or("");
        let kind = cols.next().unwrap_or("");
        let sha = cols.next().unwrap_or("");
        if kind != "blob" || mode == "120000" {
            continue;
        }
        if !(path.starts_with("shared/") || path.starts_with("tools/")) {
            continue;
        }
        validate_rel_path(&path)?;
        targets.push((sha.to_string(), path));
    }

    if targets.is_empty() {
        return Ok(Vec::new());
    }

    let mut child = build_git_cmd(Some(mirror))
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::Io(format!("git cat-file の起動に失敗しました: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        for (sha, _) in &targets {
            writeln!(stdin, "{sha}")?;
        }
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::Io("git cat-file の stdout を取得できません".into()))?;
    let mut reader = BufReader::new(stdout);
    let mut results = Vec::with_capacity(targets.len());

    for (_, path) in targets {
        let mut hdr = String::new();
        let n = reader.read_line(&mut hdr)?;
        if n == 0 {
            return Err(AppError::Io("git cat-file の出力が途中で終了しました".into()));
        }
        let parts: Vec<&str> = hdr.trim_end().split_whitespace().collect();
        if parts.len() < 3 || parts[1] != "blob" {
            return Err(AppError::Io(format!(
                "git オブジェクトの読み取りに失敗しました ({path}): {hdr}"
            )));
        }
        let size: usize = parts[2].parse().map_err(|_| {
            AppError::Io(format!("git オブジェクトサイズを解釈できません: {hdr}"))
        })?;
        if size as u64 > MAX_BACKUP_FILE_BYTES {
            return Err(AppError::Note(format!(
                "復元対象ファイルが上限サイズを超えています: {path}"
            )));
        }
        let mut buf = vec![0u8; size];
        reader.read_exact(&mut buf)?;
        let mut nl = [0u8; 1];
        let _ = reader.read_exact(&mut nl);
        results.push((path, buf));
    }

    let status = child.wait()?;
    if !status.success() {
        return Err(AppError::Io("git cat-file が異常終了しました".into()));
    }
    Ok(results)
}

fn backup_existing_tool_file(paths: &Paths, target: &Path) -> Result<(), AppError> {
    if !target.is_file() {
        return Ok(());
    }
    let backup_dir = paths.backups().join("github-restore");
    ensure_private_dir(&backup_dir)?;
    let stamp = file_stamp_now();
    let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("note.md");
    let dst = reserve_file(&backup_dir, |suf| format!("{fname}.{stamp}{suf}"))?;
    fs::copy(target, &dst)?;
    set_mode_if_supported(&dst, 0o600)?;
    let meta_path = dst.with_file_name(format!(
        "{}.meta.json",
        dst.file_name().and_then(|s| s.to_str()).unwrap_or("")
    ));
    let meta_obj = serde_json::json!({
        "target_path": target.canonicalize().unwrap_or_else(|_| target.to_path_buf()).to_string_lossy(),
        "display_name": target.to_string_lossy(),
        "saved_at": stamp,
    });
    atomic_write_text(
        &meta_path,
        &(serde_json::to_string_pretty(&meta_obj).unwrap_or_default() + "\n"),
        0o600,
    )?;
    Ok(())
}

fn backup_existing_config_file(paths: &Paths) -> Result<(), AppError> {
    let cfg_path = paths.config();
    if !cfg_path.is_file() {
        return Ok(());
    }
    let backup_dir = paths.backups().join("config");
    ensure_private_dir(&backup_dir)?;
    let stamp = file_stamp_now();
    let dst = reserve_file(&backup_dir, |suf| format!("config.json.{stamp}{suf}"))?;
    fs::copy(&cfg_path, &dst)?;
    set_mode_if_supported(&dst, 0o600)?;
    Ok(())
}

fn normalize_nl(s: &str) -> String {
    let mut out = s.replace("\r\n", "\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn find_free_stem(dir: &Path, base: &str) -> Result<String, AppError> {
    for idx in 0..1000 {
        let suffix = if idx == 0 {
            "-restored".to_string()
        } else {
            format!("-restored-{}", idx + 1)
        };
        let cand = normalize_name(&format!("{base}{suffix}"))?;
        if !dir.join(format!("{cand}.md")).exists() {
            return Ok(cand);
        }
    }
    Err(AppError::Note(format!(
        "別名復元用の空きファイル名が見つかりません: {base}"
    )))
}

fn find_free_md_filename(dir: &Path, fname: &str) -> Result<String, AppError> {
    let stem = fname.strip_suffix(".md").unwrap_or(fname);
    for idx in 0..1000 {
        let suffix = if idx == 0 {
            "-restored".to_string()
        } else {
            format!("-restored-{}", idx + 1)
        };
        let cand = format!("{stem}{suffix}.md");
        if !dir.join(&cand).exists() {
            return Ok(cand);
        }
    }
    Err(AppError::Note(format!(
        "別名復元用の空きファイル名が見つかりません: {fname}"
    )))
}

fn apply_text_restore(
    target: &Path,
    incoming_text: &str,
    conflict: ConflictPolicy,
    dry_run: bool,
    counts: &mut CategoryImportCounts,
    mut on_overwrite_backup: impl FnMut(&Path) -> Result<(), AppError>,
    mut on_rename_target: impl FnMut(&Path) -> Result<PathBuf, AppError>,
) -> Result<(), AppError> {
    let norm_in = normalize_nl(incoming_text);
    if target.is_file() {
        let existing = normalize_nl(&read_lossy(target)?);
        if existing == norm_in {
            counts.unchanged += 1;
            return Ok(());
        }
        match conflict {
            ConflictPolicy::Skip => counts.skipped += 1,
            ConflictPolicy::Overwrite => {
                if !dry_run {
                    on_overwrite_backup(target)?;
                    atomic_write_text(target, &norm_in, 0o600)?;
                }
                counts.overwritten += 1;
            }
            ConflictPolicy::Rename => {
                let alt = on_rename_target(target)?;
                if !dry_run {
                    if let Some(p) = alt.parent() {
                        fs::create_dir_all(p)?;
                    }
                    atomic_write_text(&alt, &norm_in, 0o600)?;
                }
                counts.renamed += 1;
            }
        }
    } else {
        if !dry_run {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            atomic_write_text(target, &norm_in, 0o600)?;
        }
        counts.added += 1;
    }
    Ok(())
}

fn validate_codex_subpath(parts: &[&str]) -> Result<(), AppError> {
    match parts {
        [top] if matches!(*top, "memory_summary.md" | "MEMORY.md" | "raw_memories.md") => Ok(()),
        ["extensions", "ad_hoc", fname] => validate_single_md_name(fname, "Codex"),
        ["extensions", "ad_hoc", "notes", fname] => validate_single_md_name(fname, "Codex"),
        ["skills", skill, "SKILL.md"] if is_valid_slug_part(skill) => Ok(()),
        ["rollout_summaries", fname] => validate_single_md_name(fname, "Codex"),
        _ => Err(AppError::Note(format!(
            "復元対象の Codex パス形式が不正です: {}",
            parts.join("/")
        ))),
    }
}

pub fn restore_from_github(paths: &Paths, opts: &RestoreOptions) -> Result<RestoreReport, AppError> {
    let Some(_guard) = acquire_lock(paths, false)? else {
        return Err(AppError::Io("バックアップロックを取得できません".into()));
    };
    let cfg = load_github_config(paths)?;
    if cfg.repo.trim().is_empty() {
        return Err(AppError::Config(
            "GitHub リポジトリが設定されていません".into(),
        ));
    }

    let mirror = paths.github_mirror_dir();
    let remote_url = resolve_remote_url(&cfg.repo);
    ensure_mirror_repo(&mirror, &remote_url, &cfg.branch)?;
    run_git_checked(
        Some(&mirror),
        &["fetch", "origin", &cfg.branch],
        "GitHub からの fetch に失敗しました",
    )?;
    if !git_remote_branch_exists(&mirror, &cfg.branch) {
        return Err(AppError::Note(format!(
            "リモートブランチ origin/{} にまだバックアップがありません",
            cfg.branch
        )));
    }
    let rev = format!("origin/{}", cfg.branch);
    let sha = run_git_checked(Some(&mirror), &["rev-parse", &rev], "リビジョン取得に失敗しました")?
        .trim()
        .to_string();
    let blobs = read_git_tree_blobs(&mirror, &rev)?;

    let mut report = RestoreReport {
        dry_run: opts.dry_run,
        commit_sha: Some(sha),
        shared_notes: CategoryImportCounts::default(),
        history: CategoryImportCounts::default(),
        trash: CategoryImportCounts::default(),
        config: ConfigImportStatus::None,
        claude: CategoryImportCounts::default(),
        codex: CategoryImportCounts::default(),
        antigravity: CategoryImportCounts::default(),
        renamed_notes: Vec::new(),
        indexed_total: None,
    };

    enum PendingRestoreItem {
        SharedNote { stem: String, text: String },
        Archive { is_history: bool, fname: String, text: String },
        Config { text: String },
        Tool { kind: &'static str, target: PathBuf, text: String, is_codex_skill: bool },
    }

    let mut staged = Vec::new();
    for (rel, bytes) in blobs {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let parts: Vec<&str> = rel.split('/').collect();
        match parts.as_slice() {
            ["shared", "notes", fname] if opts.include_shared_notes => {
                validate_single_md_name(fname, "共有ノート")?;
                let stem = normalize_name(fname.strip_suffix(".md").unwrap_or(fname))?;
                let kinds = find_secrets(&text);
                if !kinds.is_empty() {
                    return Err(AppError::Note(format!(
                        "秘密情報が含まれているため復元できません ({rel}): {}",
                        kinds.join(", ")
                    )));
                }
                staged.push(PendingRestoreItem::SharedNote { stem, text });
            }
            ["shared", "history", fname] if opts.include_history => {
                validate_single_md_name(fname, "変更履歴")?;
                let kinds = find_secrets(&text);
                if !kinds.is_empty() {
                    return Err(AppError::Note(format!(
                        "秘密情報が含まれているため復元できません ({rel}): {}",
                        kinds.join(", ")
                    )));
                }
                staged.push(PendingRestoreItem::Archive {
                    is_history: true,
                    fname: (*fname).to_string(),
                    text,
                });
            }
            ["shared", "trash", fname] if opts.include_trash => {
                validate_single_md_name(fname, "ゴミ箱")?;
                let kinds = find_secrets(&text);
                if !kinds.is_empty() {
                    return Err(AppError::Note(format!(
                        "秘密情報が含まれているため復元できません ({rel}): {}",
                        kinds.join(", ")
                    )));
                }
                staged.push(PendingRestoreItem::Archive {
                    is_history: false,
                    fname: (*fname).to_string(),
                    text,
                });
            }
            ["shared", "config.json"] if opts.include_config => {
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    AppError::Config(format!("リモート config.json が不正です: {e}"))
                })?;
                let mut srcs = Vec::new();
                if let Some(arr) = parsed.get("exclude_sources").and_then(|v| v.as_array()) {
                    for s in arr.iter().filter_map(|v| v.as_str()) {
                        if !crate::adapters::SOURCE_ORDER.contains(&s) {
                            return Err(AppError::Config(format!(
                                "リモート config.json に未知のソースがあります: {s}"
                            )));
                        }
                        if !srcs.iter().any(|x| x == s) {
                            srcs.push(s.to_string());
                        }
                    }
                }
                srcs.sort();
                let mut projs = Vec::new();
                if let Some(arr) = parsed.get("exclude_projects").and_then(|v| v.as_array()) {
                    for p in arr.iter().filter_map(|v| v.as_str()) {
                        if !p.starts_with('/') {
                            return Err(AppError::Config(format!(
                                "リモート config.json のプロジェクトパスが不正です: {p}"
                            )));
                        }
                        let norm = p.trim_end_matches('/').to_string();
                        if !norm.is_empty() && !projs.iter().any(|x| x == &norm) {
                            projs.push(norm);
                        }
                    }
                }
                projs.sort();
                let normalized = serde_json::to_string_pretty(&serde_json::json!({
                    "exclude_sources": srcs,
                    "exclude_projects": projs,
                }))
                .unwrap_or_else(|_| "{}".to_string())
                    + "\n";
                staged.push(PendingRestoreItem::Config { text: normalized });
            }
            ["tools", "claude", slug, "memory", fname] if opts.include_claude_md => {
                if !is_valid_slug_part(slug) {
                    return Err(AppError::Note(format!("不正な Claude slug です: {slug}")));
                }
                validate_single_md_name(fname, "Claude")?;
                let kinds = find_secrets(&text);
                if !kinds.is_empty() {
                    return Err(AppError::Note(format!(
                        "秘密情報が含まれているため復元できません ({rel}): {}",
                        kinds.join(", ")
                    )));
                }
                let target = paths
                    .home
                    .join(".claude/projects")
                    .join(slug)
                    .join("memory")
                    .join(fname);
                staged.push(PendingRestoreItem::Tool {
                    kind: "claude",
                    target,
                    text,
                    is_codex_skill: false,
                });
            }
            ["tools", "codex", root_name, rest @ ..]
                if opts.include_codex_md && matches!(*root_name, "memories_v2" | "memories") =>
            {
                validate_codex_subpath(rest)?;
                let kinds = find_secrets(&text);
                if !kinds.is_empty() {
                    return Err(AppError::Note(format!(
                        "秘密情報が含まれているため復元できません ({rel}): {}",
                        kinds.join(", ")
                    )));
                }
                let mut target = paths.home.join(".codex").join(root_name);
                for seg in rest {
                    target = target.join(seg);
                }
                let is_skill = matches!(rest, ["skills", _, "SKILL.md"]);
                staged.push(PendingRestoreItem::Tool {
                    kind: "codex",
                    target,
                    text,
                    is_codex_skill: is_skill,
                });
            }
            ["tools", "antigravity", root_name, "brain", cid, fname]
                if opts.include_antigravity_md
                    && matches!(*root_name, "antigravity" | "antigravity-cli") =>
            {
                if !is_valid_slug_part(cid) {
                    return Err(AppError::Note(format!("不正な Antigravity ID です: {cid}")));
                }
                validate_single_md_name(fname, "Antigravity")?;
                let kinds = find_secrets(&text);
                if !kinds.is_empty() {
                    return Err(AppError::Note(format!(
                        "秘密情報が含まれているため復元できません ({rel}): {}",
                        kinds.join(", ")
                    )));
                }
                let target = paths
                    .home
                    .join(".gemini")
                    .join(root_name)
                    .join("brain")
                    .join(cid)
                    .join(fname);
                staged.push(PendingRestoreItem::Tool {
                    kind: "antigravity",
                    target,
                    text,
                    is_codex_skill: false,
                });
            }
            ["tools", "antigravity", root_name, "knowledge", rest @ ..]
                if opts.include_antigravity_md
                    && matches!(*root_name, "antigravity" | "antigravity-cli")
                    && !rest.is_empty() =>
            {
                if let Some(last) = rest.last() {
                    validate_single_md_name(last, "Antigravity knowledge")?;
                }
                let kinds = find_secrets(&text);
                if !kinds.is_empty() {
                    return Err(AppError::Note(format!(
                        "秘密情報が含まれているため復元できません ({rel}): {}",
                        kinds.join(", ")
                    )));
                }
                let mut target = paths.home.join(".gemini").join(root_name).join("knowledge");
                for seg in rest {
                    target = target.join(seg);
                }
                staged.push(PendingRestoreItem::Tool {
                    kind: "antigravity",
                    target,
                    text,
                    is_codex_skill: false,
                });
            }
            _ => {}
        }
    }

    if !opts.dry_run {
        ensure_private_dir(&paths.data)?;
        if opts.include_history {
            ensure_private_dir(&paths.history())?;
        }
        if opts.include_trash {
            ensure_private_dir(&paths.trash())?;
        }
        if opts.include_shared_notes {
            ensure_private_dir(&paths.notes())?;
        }
    }

    // 1. history/trash を先に反映し、notes 上書き退避との競合を防ぐ
    for item in &staged {
        if let PendingRestoreItem::Archive {
            is_history,
            fname,
            text,
        } = item
        {
            let dir = if *is_history {
                paths.history()
            } else {
                paths.trash()
            };
            let target = dir.join(fname);
            let counts = if *is_history {
                &mut report.history
            } else {
                &mut report.trash
            };
            apply_text_restore(
                &target,
                text,
                opts.conflict,
                opts.dry_run,
                counts,
                |_| Ok(()),
                |orig| {
                    let parent = orig.parent().unwrap_or(&dir);
                    let f = orig.file_name().and_then(|s| s.to_str()).unwrap_or("archive.md");
                    Ok(parent.join(find_free_md_filename(parent, f)?))
                },
            )?;
        }
    }

    // 2. shared notes
    for item in &staged {
        if let PendingRestoreItem::SharedNote { stem, text } = item {
            let target = paths.notes().join(format!("{stem}.md"));
            let norm_in = normalize_nl(text);
            if target.is_file() {
                let existing = normalize_nl(&read_lossy(&target)?);
                if existing == norm_in {
                    report.shared_notes.unchanged += 1;
                    continue;
                }
                match opts.conflict {
                    ConflictPolicy::Skip => report.shared_notes.skipped += 1,
                    ConflictPolicy::Overwrite => {
                        if !opts.dry_run {
                            let archived = stamped_file(&paths.history(), stem)?;
                            fs::copy(&target, &archived)?;
                            set_mode_if_supported(&archived, 0o600)?;
                            atomic_write_text(&target, &norm_in, 0o600)?;
                        }
                        report.shared_notes.overwritten += 1;
                    }
                    ConflictPolicy::Rename => {
                        let new_stem = find_free_stem(&paths.notes(), stem)?;
                        if !opts.dry_run {
                            let (mut meta, body) = parse_frontmatter(&norm_in);
                            meta.insert("name", FmValue::Str(new_stem.clone()));
                            let rewritten = normalize_nl(&dump(&meta, &body));
                            atomic_write_text(
                                &paths.notes().join(format!("{new_stem}.md")),
                                &rewritten,
                                0o600,
                            )?;
                        }
                        report.renamed_notes.push((stem.clone(), new_stem));
                        report.shared_notes.renamed += 1;
                    }
                }
            } else {
                if !opts.dry_run {
                    atomic_write_text(&target, &norm_in, 0o600)?;
                }
                report.shared_notes.added += 1;
            }
        }
    }

    // 3. config.json
    let mut config_changed = false;
    for item in &staged {
        if let PendingRestoreItem::Config { text } = item {
            let cfg_path = paths.config();
            if cfg_path.is_file() {
                let existing = normalize_nl(&read_lossy(&cfg_path)?);
                if existing == *text {
                    report.config = ConfigImportStatus::Unchanged;
                } else if opts.conflict == ConflictPolicy::Overwrite {
                    if !opts.dry_run {
                        backup_existing_config_file(paths)?;
                        atomic_write_text(&cfg_path, text, 0o600)?;
                    }
                    report.config = ConfigImportStatus::Imported;
                    config_changed = true;
                } else {
                    report.config = ConfigImportStatus::Skipped;
                }
            } else {
                if !opts.dry_run {
                    atomic_write_text(&cfg_path, text, 0o600)?;
                }
                report.config = ConfigImportStatus::Imported;
                config_changed = true;
            }
        }
    }

    // 4. tool-specific Markdown
    for item in &staged {
        if let PendingRestoreItem::Tool {
            kind,
            target,
            text,
            is_codex_skill,
        } = item
        {
            let counts = match *kind {
                "claude" => &mut report.claude,
                "codex" => &mut report.codex,
                _ => &mut report.antigravity,
            };
            apply_text_restore(
                target,
                text,
                opts.conflict,
                opts.dry_run,
                counts,
                |p| backup_existing_tool_file(paths, p),
                |orig| {
                    if *is_codex_skill {
                        let skill_dir = orig.parent().unwrap_or_else(|| Path::new("."));
                        let skills_root = skill_dir.parent().unwrap_or_else(|| Path::new("."));
                        let skill_name = skill_dir
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("skill");
                        for idx in 0..1000 {
                            let cand = if idx == 0 {
                                format!("{skill_name}-restored")
                            } else {
                                format!("{skill_name}-restored-{}", idx + 1)
                            };
                            let p = skills_root.join(cand).join("SKILL.md");
                            if !p.exists() {
                                return Ok(p);
                            }
                        }
                        Err(AppError::Note("空きスキル名が見つかりません".into()))
                    } else {
                        let parent = orig.parent().unwrap_or_else(|| Path::new("."));
                        let f = orig.file_name().and_then(|s| s.to_str()).unwrap_or("note.md");
                        Ok(parent.join(find_free_md_filename(parent, f)?))
                    }
                },
            )?;
        }
    }

    if !opts.dry_run && opts.reindex {
        let idx = Index::open(paths)?;
        idx.refresh(config_changed, true)?;
        report.indexed_total = Some(idx.stats().total);
    }

    Ok(report)
}

// --- inotify リアルタイム監視デーモン ---------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchKind {
    DataRoot,
    SharedDir,
    CreateOnlyDir,
    ToolMemoryDir,
    StorageConfigDir,
}

impl WatchKind {
    fn mask(self) -> u32 {
        match self {
            Self::DataRoot | Self::SharedDir | Self::ToolMemoryDir | Self::StorageConfigDir => {
                libc::IN_CLOSE_WRITE
                    | libc::IN_MOVED_TO
                    | libc::IN_DELETE
                    | libc::IN_MOVED_FROM
                    | libc::IN_CREATE
                    | libc::IN_DELETE_SELF
                    | libc::IN_MOVE_SELF
                    | libc::IN_DONT_FOLLOW
            }
            Self::CreateOnlyDir => {
                libc::IN_CREATE
                    | libc::IN_MOVED_TO
                    | libc::IN_DELETE_SELF
                    | libc::IN_MOVE_SELF
                    | libc::IN_DONT_FOLLOW
            }
        }
    }
}

struct InotifyWatcher {
    fd: i32,
    wd_to_info: HashMap<i32, (PathBuf, WatchKind)>,
    path_to_wd: HashMap<PathBuf, i32>,
}

impl Drop for InotifyWatcher {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe { libc::close(self.fd) };
        }
    }
}

impl InotifyWatcher {
    fn new() -> Result<Self, AppError> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(AppError::Io(format!(
                "inotify の初期化に失敗しました: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(Self {
            fd,
            wd_to_info: HashMap::new(),
            path_to_wd: HashMap::new(),
        })
    }

    fn reset(&mut self) {
        let wds: Vec<i32> = self.wd_to_info.keys().copied().collect();
        for wd in wds {
            unsafe { libc::inotify_rm_watch(self.fd, wd) };
        }
        self.wd_to_info.clear();
        self.path_to_wd.clear();
    }

    fn watch(&mut self, path: &Path, kind: WatchKind) {
        if !non_symlink_dir(path) {
            return;
        }
        if let Some(&existing_wd) = self.path_to_wd.get(path) {
            if self.wd_to_info.get(&existing_wd).map(|x| x.1) == Some(kind) {
                return;
            }
        }
        let Ok(cpath) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else {
            return;
        };
        let wd = unsafe { libc::inotify_add_watch(self.fd, cpath.as_ptr(), kind.mask()) };
        if wd >= 0 {
            if let Some((old_path, _)) = self.wd_to_info.insert(wd, (path.to_path_buf(), kind)) {
                if old_path != path {
                    self.path_to_wd.remove(&old_path);
                }
            }
            self.path_to_wd.insert(path.to_path_buf(), wd);
        }
    }

    fn register_all(&mut self, paths: &Paths, cfg: &GitHubBackupConfig) {
        self.reset();
        if let Some(cfg_dir) = paths.storage_config().parent() {
            self.watch(cfg_dir, WatchKind::StorageConfigDir);
        }
        self.watch(&paths.data, WatchKind::DataRoot);
        if !cfg.enabled || !cfg.auto_backup {
            return;
        }
        if cfg.include_shared_notes {
            self.watch(&paths.notes(), WatchKind::SharedDir);
        }
        if cfg.include_history {
            self.watch(&paths.history(), WatchKind::SharedDir);
        }
        if cfg.include_trash {
            self.watch(&paths.trash(), WatchKind::SharedDir);
        }

        if cfg.include_claude_md {
            let claude = paths.home.join(".claude");
            let projects = claude.join("projects");
            self.watch(&claude, WatchKind::CreateOnlyDir);
            self.watch(&projects, WatchKind::CreateOnlyDir);
            for (_, slug_dir) in sorted_dir_entries(&projects) {
                self.watch(&slug_dir, WatchKind::CreateOnlyDir);
                self.watch(&slug_dir.join("memory"), WatchKind::ToolMemoryDir);
            }
        }

        if cfg.include_codex_md {
            let codex = paths.home.join(".codex");
            self.watch(&codex, WatchKind::CreateOnlyDir);
            for root_name in ["memories_v2", "memories"] {
                let r = codex.join(root_name);
                self.watch(&r, WatchKind::ToolMemoryDir);
                self.watch(&r.join("extensions"), WatchKind::CreateOnlyDir);
                let ad_hoc = r.join("extensions/ad_hoc");
                self.watch(&ad_hoc, WatchKind::ToolMemoryDir);
                self.watch(&ad_hoc.join("notes"), WatchKind::ToolMemoryDir);
                let skills = r.join("skills");
                self.watch(&skills, WatchKind::CreateOnlyDir);
                for (_, sdir) in sorted_dir_entries(&skills) {
                    self.watch(&sdir, WatchKind::ToolMemoryDir);
                }
                self.watch(&r.join("rollout_summaries"), WatchKind::ToolMemoryDir);
            }
        }

        if cfg.include_antigravity_md {
            let gemini = paths.home.join(".gemini");
            self.watch(&gemini, WatchKind::CreateOnlyDir);
            for root_name in ["antigravity", "antigravity-cli"] {
                let r = gemini.join(root_name);
                self.watch(&r, WatchKind::CreateOnlyDir);
                let brain = r.join("brain");
                self.watch(&brain, WatchKind::CreateOnlyDir);
                for (_, cid_dir) in sorted_dir_entries(&brain) {
                    self.watch(&cid_dir, WatchKind::ToolMemoryDir);
                }
                let know = r.join("knowledge");
                self.watch_recursive_knowledge(&know);
            }
        }
    }

    fn watch_recursive_knowledge(&mut self, dir: &Path) {
        if !non_symlink_dir(dir) {
            return;
        }
        self.watch(dir, WatchKind::ToolMemoryDir);
        for (_, sub) in sorted_dir_entries(dir) {
            self.watch_recursive_knowledge(&sub);
        }
    }
}

fn is_ignored_watch_name(name: &str) -> bool {
    name.is_empty()
        || name.starts_with('.')
        || name.ends_with(".tmp")
        || name.ends_with(".swp")
        || name.ends_with('~')
}

fn is_relevant_tool_event(paths: &Paths, dir: &Path, name: &str) -> bool {
    if !name.ends_with(".md") {
        return false;
    }
    let claude_root = paths.home.join(".claude/projects");
    if dir.starts_with(&claude_root) {
        return dir.file_name().and_then(|s| s.to_str()) == Some("memory");
    }
    let codex_root = paths.home.join(".codex");
    if dir.starts_with(&codex_root) {
        for rname in ["memories_v2", "memories"] {
            let r = codex_root.join(rname);
            if dir == r {
                return matches!(name, "memory_summary.md" | "MEMORY.md" | "raw_memories.md");
            }
            if dir == r.join("extensions/ad_hoc")
                || dir == r.join("extensions/ad_hoc/notes")
                || dir == r.join("rollout_summaries")
            {
                return true;
            }
            if dir.parent() == Some(&r.join("skills")) {
                return name == "SKILL.md";
            }
        }
        return false;
    }
    let gemini_root = paths.home.join(".gemini");
    if dir.starts_with(&gemini_root) {
        for rname in ["antigravity", "antigravity-cli"] {
            let r = gemini_root.join(rname);
            if dir.parent() == Some(&r.join("brain")) {
                return true;
            }
            let know = r.join("knowledge");
            if dir == know || dir.starts_with(&know) {
                return true;
            }
        }
    }
    false
}

pub fn watch_and_backup(paths: &Paths) -> Result<i32, AppError> {
    WATCH_STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_watch_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }

    let mut cur_paths = paths.clone();
    if !cur_paths.github_config().is_file() {
        return Ok(0);
    }
    let mut cfg = load_github_config(&cur_paths)?;
    let mut watcher = InotifyWatcher::new()?;
    watcher.register_all(&cur_paths, &cfg);

    if cfg.enabled && cfg.auto_backup {
        let _ = sync_with_lock(
            &cur_paths,
            &SyncOptions {
                push: true,
                background: false,
                trigger: "watch-startup".to_string(),
                reason: "ウォッチャー起動時同期".to_string(),
            },
        );
    }

    let mut dirty_reason: Option<String> = None;
    let mut dirty_since: Option<Instant> = None;
    let mut last_retry = Instant::now();
    let mut buf = [0u64; 512];

    while !WATCH_STOP.load(Ordering::SeqCst) {
        if !cur_paths.github_config().is_file() {
            break;
        }

        let mut pfd = libc::pollfd {
            fd: watcher.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, 1000) };
        if prc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(AppError::Io(format!("poll エラー: {err}")));
        }

        if prc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let mut need_rescan = false;
            let mut config_touched = false;
            let mut storage_touched = false;

            loop {
                let n = unsafe {
                    libc::read(
                        watcher.fd,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        std::mem::size_of_val(&buf),
                    )
                };
                if n <= 0 {
                    break;
                }
                let bytes = unsafe {
                    std::slice::from_raw_parts(buf.as_ptr() as *const u8, n as usize)
                };
                let mut offset = 0usize;
                let hdr_size = std::mem::size_of::<libc::inotify_event>();
                while offset + hdr_size <= bytes.len() {
                    let ev = unsafe {
                        std::ptr::read_unaligned(bytes[offset..].as_ptr() as *const libc::inotify_event)
                    };
                    let name_len = ev.len as usize;
                    let next_off = (offset + hdr_size + name_len).min(bytes.len());
                    let name = if name_len > 0 && offset + hdr_size < next_off {
                        let raw_name = &bytes[offset + hdr_size..next_off];
                        CStr::from_bytes_until_nul(raw_name)
                            .ok()
                            .and_then(|c| c.to_str().ok())
                            .unwrap_or("")
                            .to_string()
                    } else {
                        String::new()
                    };
                    offset = next_off;

                    if (ev.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF)) != 0 {
                        need_rescan = true;
                        continue;
                    }
                    let Some((dir_path, kind)) = watcher.wd_to_info.get(&ev.wd).cloned() else {
                        continue;
                    };

                    if (ev.mask & libc::IN_ISDIR) != 0 {
                        if !is_ignored_watch_name(&name) {
                            need_rescan = true;
                            let relevant_dir = matches!(
                                name.as_str(),
                                "memory"
                                    | "memories"
                                    | "memories_v2"
                                    | "extensions"
                                    | "ad_hoc"
                                    | "notes"
                                    | "skills"
                                    | "rollout_summaries"
                                    | "brain"
                                    | "knowledge"
                            ) || dir_path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .is_some_and(|p| matches!(p, "brain" | "skills" | "knowledge"))
                                || kind == WatchKind::ToolMemoryDir;
                            if relevant_dir {
                                dirty_reason = Some(format!("記憶ディレクトリの作成 ({name})"));
                                dirty_since = Some(Instant::now());
                            }
                        }
                        continue;
                    }

                    if is_ignored_watch_name(&name) {
                        continue;
                    }

                    match kind {
                        WatchKind::DataRoot => {
                            if name == "github-backup.json" {
                                config_touched = true;
                            } else if name == "config.json" {
                                dirty_reason = Some("除外設定 config.json の変更".into());
                                dirty_since = Some(Instant::now());
                            }
                        }
                        WatchKind::SharedDir => {
                            if name.ends_with(".md") {
                                dirty_reason = Some(format!("共有記憶の更新 ({name})"));
                                dirty_since = Some(Instant::now());
                            }
                        }
                        WatchKind::ToolMemoryDir => {
                            if is_relevant_tool_event(&cur_paths, &dir_path, &name) {
                                dirty_reason = Some(format!("ツール記憶の更新 ({name})"));
                                dirty_since = Some(Instant::now());
                            }
                        }
                        WatchKind::StorageConfigDir => {
                            if name == "storage.json" {
                                storage_touched = true;
                            }
                        }
                        WatchKind::CreateOnlyDir => {}
                    }
                }
            }

            if storage_touched && !Paths::is_data_dir_overridden_by_env() {
                let next_data = Paths::read_configured_data_dir(
                    &cur_paths.storage_config(),
                    &cur_paths.home,
                )
                .unwrap_or_else(|| cur_paths.default_data_dir());
                if next_data != cur_paths.data {
                    cur_paths.data = next_data;
                    config_touched = true;
                    need_rescan = true;
                }
            }

            if config_touched {
                if !cur_paths.github_config().is_file() {
                    break;
                }
                if let Ok(new_cfg) = load_github_config(&cur_paths) {
                    cfg = new_cfg;
                    need_rescan = true;
                    dirty_since = Some(Instant::now());
                    dirty_reason = Some("バックアップ設定の更新".into());
                }
            }
            if need_rescan {
                watcher.register_all(&cur_paths, &cfg);
            }
        }

        if let Some(since) = dirty_since {
            if since.elapsed() >= Duration::from_secs(cfg.watch_debounce_secs) {
                dirty_since = None;
                let reason = dirty_reason.take().unwrap_or_else(|| "ファイル変更".into());
                if cfg.enabled && cfg.auto_backup {
                    let _ = sync_with_lock(
                        &cur_paths,
                        &SyncOptions {
                            push: true,
                            background: false,
                            trigger: "watch".to_string(),
                            reason,
                        },
                    );
                }
                last_retry = Instant::now();
            }
        } else if last_retry.elapsed() >= WATCH_RETRY_INTERVAL {
            last_retry = Instant::now();
            if cfg.enabled && cfg.auto_backup {
                let st = read_github_status(&cur_paths);
                if st.pending_commits > 0 || st.last_status == "error" {
                    let _ = sync_with_lock(
                        &cur_paths,
                        &SyncOptions {
                            push: true,
                            background: false,
                            trigger: "watch-retry".to_string(),
                            reason: "未送信分の再試行".to_string(),
                        },
                    );
                }
            }
        }
    }

    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::save_note;
    use tempfile::TempDir;

    fn make_paths() -> (TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        fs::create_dir_all(base.join("home")).unwrap();
        let paths = Paths {
            home: base.join("home"),
            data: base.join("data"),
            cache: base.join("cache"),
        };
        (tmp, paths)
    }

    fn init_bare_remote(dir: &Path) -> PathBuf {
        let bare = dir.join("remote.git");
        fs::create_dir_all(&bare).unwrap();
        run_git_checked(Some(&bare), &["init", "--bare", "-b", "main"], "bare init").unwrap();
        bare
    }

    #[test]
    fn config_validation_and_permissions() {
        let (_t, paths) = make_paths();
        let mut cfg = GitHubBackupConfig {
            enabled: true,
            repo: "owner/repo".into(),
            branch: "main".into(),
            ..Default::default()
        };
        let saved = save_github_config(&paths, &cfg).unwrap();
        assert_eq!(saved.repo, "owner/repo");
        let mode = fs::metadata(paths.github_config()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(extract_github_slug("git@github.com:owner/repo.git").as_deref(), Some("owner/repo"));
        assert_eq!(extract_github_slug("https://github.com/owner/repo.git").as_deref(), Some("owner/repo"));

        // config.json (除外設定) とは独立
        assert!(!paths.config().exists());

        // 不正ブランチや秘密情報入り URL は拒否
        cfg.branch = "-bad".into();
        assert!(save_github_config(&paths, &cfg).is_err());
        cfg.branch = "main..other".into();
        assert!(save_github_config(&paths, &cfg).is_err());
        cfg.branch = "main".into();

        let fake_pat = format!("ghp_{}", "X".repeat(28));
        cfg.repo = format!("https://{fake_pat}@github.com/owner/repo.git");
        assert!(save_github_config(&paths, &cfg).is_err());

        cfg.repo = "https://user:pass@github.com/owner/repo.git".into();
        assert!(save_github_config(&paths, &cfg).is_err());
    }

    #[test]
    fn sync_commit_noop_and_delete_across_shared_and_tools() {
        let (tmp, paths) = make_paths();
        let bare = init_bare_remote(tmp.path());

        save_note(
            &paths,
            "shared-test",
            "共有ノートテスト",
            "共有ノートの本文です。",
            "project",
            "/etc/nixos",
            "codex",
            &[],
        )
        .unwrap();

        let claude_mem = paths.home.join(".claude/projects/-etc-nixos/memory");
        fs::create_dir_all(&claude_mem).unwrap();
        fs::write(claude_mem.join("tip.md"), "# Claude Tip\n\nBody\n").unwrap();

        let codex_notes = paths.home.join(".codex/memories_v2/extensions/ad_hoc/notes");
        fs::create_dir_all(&codex_notes).unwrap();
        fs::write(codex_notes.join("codex-note.md"), "# Codex Note\n\nBody\n").unwrap();

        let agy_brain = paths.home.join(".gemini/antigravity/brain/conv-1");
        let agy_gen = agy_brain.join(".system_generated/logs");
        fs::create_dir_all(&agy_gen).unwrap();
        fs::write(agy_brain.join("plan.md"), "# Antigravity Plan\n\nBody\n").unwrap();
        fs::write(agy_gen.join("ignored.md"), "should not be backed up").unwrap();

        save_github_config(
            &paths,
            &GitHubBackupConfig {
                enabled: true,
                repo: bare.to_string_lossy().into_owned(),
                branch: "main".into(),
                ..Default::default()
            },
        )
        .unwrap();

        let rep1 = sync_with_lock(
            &paths,
            &SyncOptions {
                push: true,
                background: false,
                trigger: "test".into(),
                reason: "initial".into(),
            },
        )
        .unwrap();
        assert!(rep1.committed);
        assert!(rep1.pushed);
        assert_eq!(rep1.counts.shared_notes, 1);
        assert_eq!(rep1.counts.claude_md, 1);
        assert_eq!(rep1.counts.codex_md, 1);
        assert_eq!(rep1.counts.antigravity_md, 1);

        let tree = run_git_checked(Some(&bare), &["ls-tree", "-r", "--name-only", "main"], "ls-tree").unwrap();
        assert!(tree.contains("shared/notes/shared-test.md"));
        assert!(tree.contains("tools/claude/-etc-nixos/memory/tip.md"));
        assert!(tree.contains("tools/codex/memories_v2/extensions/ad_hoc/notes/codex-note.md"));
        assert!(tree.contains("tools/antigravity/antigravity/brain/conv-1/plan.md"));
        assert!(!tree.contains("ignored.md"));

        // 変更なしのときは新規コミットを作らない (README.md / manifest.json の時刻ノイズを出さない)
        let rep2 = sync_with_lock(&paths, &SyncOptions::default()).unwrap();
        assert!(!rep2.committed);
        assert!(!rep2.pushed);
        assert_eq!(rep2.commit_sha, rep1.commit_sha);

        // ファイル削除が反映されること
        fs::remove_file(claude_mem.join("tip.md")).unwrap();
        let rep3 = sync_with_lock(&paths, &SyncOptions::default()).unwrap();
        assert!(rep3.committed);
        assert!(rep3.pushed);
        let tree3 = run_git_checked(Some(&bare), &["ls-tree", "-r", "--name-only", "main"], "ls-tree").unwrap();
        assert!(!tree3.contains("tools/claude/-etc-nixos/memory/tip.md"));
    }

    #[test]
    fn secret_handling_for_shared_and_tool_markdown() {
        let (tmp, paths) = make_paths();
        let bare = init_bare_remote(tmp.path());
        save_github_config(
            &paths,
            &GitHubBackupConfig {
                enabled: true,
                repo: bare.to_string_lossy().into_owned(),
                branch: "main".into(),
                tool_secret_policy: ToolSecretPolicy::Redact,
                ..Default::default()
            },
        )
        .unwrap();

        let fake_key = format!("sk-{}", "B".repeat(28));

        // 1. ツール固有 MD に秘密情報がある場合: 既定 Redact でミラー側のみ伏せ字化し原本は維持
        let claude_mem = paths.home.join(".claude/projects/-etc-nixos/memory");
        fs::create_dir_all(&claude_mem).unwrap();
        let claude_file = claude_mem.join("leak.md");
        fs::write(&claude_file, format!("# Leak\n\ntoken={fake_key}\n")).unwrap();

        let rep = sync_with_lock(&paths, &SyncOptions::default()).unwrap();
        assert!(rep.committed);
        assert_eq!(rep.redacted_files, 1);
        assert!(fs::read_to_string(&claude_file).unwrap().contains(&fake_key));
        let remote_blob = run_git_checked(
            Some(&bare),
            &["show", "main:tools/claude/-etc-nixos/memory/leak.md"],
            "show",
        )
        .unwrap();
        assert!(!remote_blob.contains(&fake_key));
        assert!(remote_blob.contains("[伏せ字:openai_or_anthropic_key]"));

        // 2. Abort ポリシーなら失敗
        save_github_config(
            &paths,
            &GitHubBackupConfig {
                enabled: true,
                repo: bare.to_string_lossy().into_owned(),
                branch: "main".into(),
                tool_secret_policy: ToolSecretPolicy::Abort,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(sync_with_lock(&paths, &SyncOptions::default()).is_err());

        // 3. 共有ノートに秘密情報が含まれる場合は fail-closed で中止
        fs::remove_file(&claude_file).unwrap();
        fs::create_dir_all(paths.notes()).unwrap();
        fs::write(paths.notes().join("bad.md"), format!("secret {fake_key}\n")).unwrap();
        assert!(sync_with_lock(&paths, &SyncOptions::default()).is_err());
    }

    #[test]
    fn remote_divergence_rebase_and_conflict_abort() {
        let (tmp, paths) = make_paths();
        let bare = init_bare_remote(tmp.path());

        save_note(
            &paths,
            "local-note",
            "ローカルノート",
            "ローカル本文",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        save_github_config(
            &paths,
            &GitHubBackupConfig {
                enabled: true,
                repo: bare.to_string_lossy().into_owned(),
                branch: "main".into(),
                ..Default::default()
            },
        )
        .unwrap();
        sync_with_lock(&paths, &SyncOptions::default()).unwrap();

        // 別端末から別ファイルを追加＋README.md/manifest.json も更新して push
        let peer_dir = tmp.path().join("peer");
        run_git_checked(
            None,
            &["clone", bare.to_str().unwrap(), peer_dir.to_str().unwrap()],
            "clone",
        )
        .unwrap();
        fs::create_dir_all(peer_dir.join("shared/notes")).unwrap();
        fs::write(peer_dir.join("shared/notes/remote-only.md"), "# Remote\n").unwrap();
        fs::write(peer_dir.join("README.md"), "# Peer Updated README\n").unwrap();
        fs::write(peer_dir.join("manifest.json"), "{\"peer\":true}\n").unwrap();
        run_git_checked(Some(&peer_dir), &["add", "-A"], "add").unwrap();
        run_git_checked(
            Some(&peer_dir),
            &["-c", "user.name=peer", "-c", "user.email=peer@local", "commit", "-m", "peer add"],
            "commit",
        )
        .unwrap();
        run_git_checked(Some(&peer_dir), &["push", "origin", "main"], "push").unwrap();

        // ローカルでも別ノートを追加して sync -> 自動 rebase + push 成功
        save_note(
            &paths,
            "local-note-2",
            "ローカルノート2",
            "本文2",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        let rep = sync_with_lock(&paths, &SyncOptions::default()).unwrap();
        assert!(rep.pushed);

        // 同一ファイルをリモートで書き換え、ローカルでも書き換えた場合は rebase を中止しエラー返却
        run_git_checked(Some(&peer_dir), &["pull", "--rebase", "origin", "main"], "pull").unwrap();
        fs::write(peer_dir.join("shared/notes/local-note.md"), "# Peer edit\n").unwrap();
        run_git_checked(Some(&peer_dir), &["add", "-A"], "add").unwrap();
        run_git_checked(
            Some(&peer_dir),
            &["-c", "user.name=peer", "-c", "user.email=peer@local", "commit", "-m", "peer conflict"],
            "commit",
        )
        .unwrap();
        run_git_checked(Some(&peer_dir), &["push", "origin", "main"], "push").unwrap();

        save_note(
            &paths,
            "local-note",
            "ローカル競合編集",
            "ローカル側変更",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        assert!(sync_with_lock(&paths, &SyncOptions::default()).is_err());
        assert!(!paths.github_mirror_dir().join(".git/rebase-merge").exists());
    }

    #[test]
    fn restore_from_github_supports_dry_run_skip_overwrite_and_rename() {
        let (tmp_src, src) = make_paths();
        let (_tmp_dst, dst) = make_paths();
        let bare = init_bare_remote(tmp_src.path());

        save_note(
            &src,
            "restore-note",
            "復元テスト",
            "リモートの本文です。",
            "project",
            "/etc/nixos",
            "codex",
            &[],
        )
        .unwrap();
        let claude_mem = src.home.join(".claude/projects/-etc-nixos/memory");
        fs::create_dir_all(&claude_mem).unwrap();
        fs::write(claude_mem.join("rule.md"), "# Remote Claude\n").unwrap();
        save_github_config(
            &src,
            &GitHubBackupConfig {
                enabled: true,
                repo: bare.to_string_lossy().into_owned(),
                branch: "main".into(),
                ..Default::default()
            },
        )
        .unwrap();
        sync_with_lock(&src, &SyncOptions::default()).unwrap();

        save_github_config(
            &dst,
            &GitHubBackupConfig {
                enabled: true,
                repo: bare.to_string_lossy().into_owned(),
                branch: "main".into(),
                ..Default::default()
            },
        )
        .unwrap();

        // dry-run では書き込まない
        let dry = restore_from_github(
            &dst,
            &RestoreOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(dry.shared_notes.added, 1);
        assert_eq!(dry.claude.added, 1);
        assert!(!dst.notes().join("restore-note.md").exists());

        // 初回復元
        let rep = restore_from_github(&dst, &RestoreOptions::default()).unwrap();
        assert_eq!(rep.shared_notes.added, 1);
        assert_eq!(rep.claude.added, 1);
        assert!(dst.notes().join("restore-note.md").is_file());
        assert!(dst.home.join(".claude/projects/-etc-nixos/memory/rule.md").is_file());

        // ローカル変更後に Skip / Rename / Overwrite を検証
        save_note(
            &dst,
            "restore-note",
            "ローカル変更",
            "ローカル上書き本文",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        let skip_rep = restore_from_github(&dst, &RestoreOptions::default()).unwrap();
        assert_eq!(skip_rep.shared_notes.skipped, 1);

        let ren_rep = restore_from_github(
            &dst,
            &RestoreOptions {
                conflict: ConflictPolicy::Rename,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ren_rep.shared_notes.renamed, 1);
        assert!(dst.notes().join("restore-note-restored.md").is_file());

        let ow_rep = restore_from_github(
            &dst,
            &RestoreOptions {
                conflict: ConflictPolicy::Overwrite,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ow_rep.shared_notes.overwritten, 1);
        assert!(fs::read_to_string(dst.notes().join("restore-note.md"))
            .unwrap()
            .contains("リモートの本文です。"));
    }

    #[test]
    fn parse_repo_list_sorts_private_and_default_name_first() {
        let raw = r#"[
            {"nameWithOwner":"alice/z-public","isPrivate":false,"description":"","defaultBranchRef":{"name":"main"},"url":"https://github.com/alice/z-public"},
            {"nameWithOwner":"alice/private-notes","isPrivate":true,"description":"Notes","defaultBranchRef":null,"url":"https://github.com/alice/private-notes"},
            {"nameWithOwner":"alice/agent-memory-backup","isPrivate":true,"description":"Backup","defaultBranchRef":{"name":"master"},"url":"https://github.com/alice/agent-memory-backup"},
            {"nameWithOwner":"alice/agent-memory-backup-public","isPrivate":false,"description":"Pub","defaultBranchRef":{"name":"main"},"url":""}
        ]"#;
        let list = parse_repo_list_json(raw).unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].name_with_owner, "alice/agent-memory-backup");
        assert!(list[0].is_private);
        assert_eq!(list[0].default_branch, "master");
        assert_eq!(list[1].name_with_owner, "alice/private-notes");
        assert_eq!(list[1].default_branch, "main");
        assert!(!list[2].is_private);
        assert!(!list[3].is_private);
        assert_eq!(
            list[2].url,
            "https://github.com/alice/agent-memory-backup-public"
        );
    }

    #[test]
    fn repo_web_url_handles_slugs_ssh_https_and_local_paths() {
        assert_eq!(
            repo_web_url("octocat/agent-memory-backup").as_deref(),
            Some("https://github.com/octocat/agent-memory-backup")
        );
        assert_eq!(
            repo_web_url("git@github.com:octocat/agent-memory-backup.git").as_deref(),
            Some("https://github.com/octocat/agent-memory-backup")
        );
        assert_eq!(
            repo_web_url("https://github.com/octocat/agent-memory-backup.git").as_deref(),
            Some("https://github.com/octocat/agent-memory-backup")
        );
        assert_eq!(repo_web_url("/tmp/bare-remote.git"), None);
        assert_eq!(repo_web_url("file:///tmp/bare.git"), None);
    }
}
