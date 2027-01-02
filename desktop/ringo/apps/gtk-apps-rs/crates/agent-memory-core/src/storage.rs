//! 共有記憶の保存先ディレクトリ設定・移行と外部 AI 記憶ソースの登録管理。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::frontmatter::parse as parse_frontmatter;
use crate::index::Index;
use crate::notes::{atomic_write_text, normalize_name, one_line};
use crate::paths::{ensure_private_dir, set_mode_if_supported, AppError, Paths};

const MAX_DETECT_DEPTH: usize = 8;
const MAX_DETECT_FILES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CustomSourceFormat {
    #[default]
    Auto,
    Claude,
    Codex,
    #[serde(rename = "opencode")]
    OpenCode,
    Antigravity,
    Markdown,
    AgentHome,
}

impl CustomSourceFormat {
    pub const ALL: [Self; 7] = [
        Self::Auto,
        Self::Claude,
        Self::Codex,
        Self::OpenCode,
        Self::Antigravity,
        Self::Markdown,
        Self::AgentHome,
    ];

    pub fn parse_str(raw: &str) -> Result<Self, AppError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "opencode" | "open_code" | "open-code" => Ok(Self::OpenCode),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "markdown" | "md" => Ok(Self::Markdown),
            "home" | "agent_home" | "agent-home" => Ok(Self::AgentHome),
            other => Err(AppError::Config(format!(
                "未知のソース形式です: '{other}' (auto / claude / codex / opencode / antigravity / markdown / home を指定してください)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Markdown => "markdown",
            Self::AgentHome => "agent_home",
        }
    }

    pub fn label_ja(self) -> &'static str {
        match self {
            Self::Auto => "自動判別",
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Antigravity => "Antigravity",
            Self::Markdown => "汎用 Markdown (Cursor/Windsurf/Obsidian 等)",
            Self::AgentHome => "ホームバックアップ (.claude/.codex 等一式)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomSourceConfig {
    pub id: String,
    pub label: String,
    pub path: String,
    #[serde(default)]
    pub format: CustomSourceFormat,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub project: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_sources: Vec<CustomSourceConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StorageMigrationMode {
    #[default]
    Move,
    Copy,
    SwitchOnly,
}

impl StorageMigrationMode {
    pub fn parse_str(raw: &str) -> Result<Self, AppError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "move" => Ok(Self::Move),
            "copy" => Ok(Self::Copy),
            "switch" | "switch_only" | "switch-only" => Ok(Self::SwitchOnly),
            other => Err(AppError::Config(format!(
                "未知の移行モードです: '{other}' (move / copy / switch を指定してください)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::Copy => "copy",
            Self::SwitchOnly => "switch_only",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageDirCounts {
    pub notes: usize,
    pub history: usize,
    pub trash: usize,
    pub backups: usize,
    pub has_config: bool,
    pub has_github_config: bool,
}

impl StorageDirCounts {
    pub fn total_items(&self) -> usize {
        self.notes
            + self.history
            + self.trash
            + self.backups
            + usize::from(self.has_config)
            + usize::from(self.has_github_config)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageInfo {
    pub current_data_dir: String,
    pub default_data_dir: String,
    pub configured_data_dir: Option<String>,
    pub cache_dir: String,
    pub storage_config_path: String,
    pub is_custom: bool,
    pub overridden_by_env: bool,
    pub counts: StorageDirCounts,
    pub custom_sources_count: usize,
    pub enabled_custom_sources_count: usize,
    pub config_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageTargetInspection {
    pub source_dir: String,
    pub target_dir: String,
    pub target_exists: bool,
    pub target_is_empty: bool,
    pub source_counts: StorageDirCounts,
    pub target_counts: StorageDirCounts,
    pub conflicting_files: usize,
    pub recommended_mode: StorageMigrationMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageChangeReport {
    pub old_data_dir: String,
    pub new_data_dir: String,
    pub mode: StorageMigrationMode,
    pub migrated_files: usize,
    pub skipped_existing: usize,
    pub removed_source_files: usize,
    pub indexed_total: Option<usize>,
    pub overridden_by_env: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetectedSourceInfo {
    pub path: String,
    pub detected_format: CustomSourceFormat,
    pub is_shared_archive: bool,
    pub summary: String,
    pub approx_items: usize,
    pub detected_agents: Vec<String>,
}

pub fn expand_user_path(raw: &str, home: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push(Component::RootDir),
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(Component::RootDir);
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

fn resolve_with_existing_prefix(path: &Path) -> PathBuf {
    let cleaned = lexical_clean(path);
    if let Ok(canon) = cleaned.canonicalize() {
        return canon;
    }
    let mut cur = cleaned.as_path();
    let mut tail = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if parent.exists() {
            let base = parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf());
            let mut out = base;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cur = parent;
    }
    cleaned
}

pub fn normalize_abs_dir_path(raw: &str, home: &Path) -> Result<PathBuf, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Config("ディレクトリパスを指定してください".into()));
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(AppError::Config(
            "ディレクトリパスに制御文字は使えません".into(),
        ));
    }
    let expanded = expand_user_path(trimmed, home);
    if !expanded.is_absolute() {
        return Err(AppError::Config(format!(
            "'/' または '~/' で始まる絶対パスを指定してください: {trimmed}"
        )));
    }
    Ok(resolve_with_existing_prefix(&expanded))
}

fn short_sha1(text: &str, n: usize) -> String {
    let mut h = Sha1::new();
    h.update(text.as_bytes());
    let hex = format!("{:x}", h.finalize());
    hex.chars().take(n).collect()
}

pub fn load_storage_settings(paths: &Paths) -> Result<StorageSettings, AppError> {
    let cfg_path = paths.storage_config();
    let text = match fs::read_to_string(&cfg_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StorageSettings::default());
        }
        Err(e) => {
            return Err(AppError::Config(format!(
                "保存先設定ファイルを読めません ({}): {e}",
                cfg_path.display()
            )));
        }
    };
    if text.trim().is_empty() {
        return Ok(StorageSettings::default());
    }
    let mut parsed: StorageSettings = serde_json::from_str(&text).map_err(|e| {
        AppError::Config(format!(
            "保存先設定ファイルの JSON が壊れています ({}): {e}",
            cfg_path.display()
        ))
    })?;
    if let Some(ref d) = parsed.data_dir {
        let t = d.trim();
        if t.is_empty() {
            parsed.data_dir = None;
        } else if !expand_user_path(t, &paths.home).is_absolute() {
            return Err(AppError::Config(format!(
                "storage.json の data_dir は絶対パスである必要があります: {t}"
            )));
        }
    }
    Ok(parsed)
}

pub fn load_storage_settings_lossy(paths: &Paths) -> StorageSettings {
    load_storage_settings(paths).unwrap_or_default()
}

pub fn save_storage_settings(paths: &Paths, settings: &StorageSettings) -> Result<(), AppError> {
    let cfg_path = paths.storage_config();
    if let Some(parent) = cfg_path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut text = serde_json::to_string_pretty(settings)
        .map_err(|e| AppError::Config(format!("保存先設定 JSON の生成に失敗しました: {e}")))?;
    text.push('\n');
    atomic_write_text(&cfg_path, &text, 0o600)?;
    Ok(())
}

/// `systemd.user.paths` 用に、カスタム保存先の `github-backup.json` の有無を固定パスマーカーへ反映する。
pub fn sync_github_watcher_marker(paths: &Paths) {
    let marker = paths.github_watcher_marker();
    if paths.github_config().is_file() {
        if let Some(parent) = marker.parent() {
            let _ = ensure_private_dir(parent);
        }
        let payload = format!("{}\n", paths.github_config().display());
        let _ = atomic_write_text(&marker, &payload, 0o600);
    } else if marker.exists() {
        let _ = fs::remove_file(&marker);
    }
}

fn count_md_in_dir(dir: &Path) -> usize {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            let p = e.path();
            p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md")
        })
        .count()
}

fn count_files_recursive(dir: &Path) -> usize {
    if !dir.is_dir() {
        return 0;
    }
    let mut total = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                total += 1;
            }
        }
    }
    total
}

pub fn count_storage_dir(dir: &Path) -> StorageDirCounts {
    StorageDirCounts {
        notes: count_md_in_dir(&dir.join("notes")),
        history: count_md_in_dir(&dir.join("history")),
        trash: count_md_in_dir(&dir.join("trash")),
        backups: count_files_recursive(&dir.join("backups")),
        has_config: dir.join("config.json").is_file(),
        has_github_config: dir.join("github-backup.json").is_file(),
    }
}

pub fn get_storage_info(paths: &Paths) -> StorageInfo {
    let (settings, cfg_err) = match load_storage_settings(paths) {
        Ok(s) => (s, None),
        Err(e) => (StorageSettings::default(), Some(e.to_string())),
    };
    let enabled_custom = settings.custom_sources.iter().filter(|s| s.enabled).count();
    StorageInfo {
        current_data_dir: paths.data.to_string_lossy().into_owned(),
        default_data_dir: paths.default_data_dir().to_string_lossy().into_owned(),
        configured_data_dir: settings.data_dir,
        cache_dir: paths.cache.to_string_lossy().into_owned(),
        storage_config_path: paths.storage_config().to_string_lossy().into_owned(),
        is_custom: paths.is_custom_data_dir(),
        overridden_by_env: Paths::is_data_dir_overridden_by_env(),
        counts: count_storage_dir(&paths.data),
        custom_sources_count: settings.custom_sources.len(),
        enabled_custom_sources_count: enabled_custom,
        config_error: cfg_err,
    }
}

fn collect_managed_files(root: &Path) -> Result<Vec<(PathBuf, PathBuf)>, AppError> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for sub in ["notes", "history", "trash"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            let rd = fs::read_dir(&dir)?;
            for entry in rd.flatten() {
                let p = entry.path();
                if p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
                    continue;
                }
                if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md") {
                    let rel = PathBuf::from(sub).join(entry.file_name());
                    out.push((rel, p));
                }
            }
        }
    }
    let backups_dir = root.join("backups");
    if backups_dir.is_dir() {
        let mut stack = vec![backups_dir];
        while let Some(cur) = stack.pop() {
            let rd = fs::read_dir(&cur)?;
            for entry in rd.flatten() {
                let p = entry.path();
                if p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
                    continue;
                }
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file() {
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.push((rel.to_path_buf(), p));
                    }
                }
            }
        }
    }
    for fname in ["config.json", "github-backup.json"] {
        let p = root.join(fname);
        if p.is_file() && !p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            out.push((PathBuf::from(fname), p));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (fs::File::open(a), fs::File::open(b)) else {
        return false;
    };
    let mut ba = Vec::new();
    let mut bb = Vec::new();
    fa.read_to_end(&mut ba).is_ok() && fb.read_to_end(&mut bb).is_ok() && ba == bb
}

fn check_data_dir_target_guards(
    paths: &Paths,
    target: &Path,
    check_nested: bool,
) -> Result<(), AppError> {
    if target.exists() && !target.is_dir() {
        return Err(AppError::Config(format!(
            "指定されたパスはディレクトリではありません: {}",
            target.display()
        )));
    }
    if target == Path::new("/") {
        return Err(AppError::Config(
            "ルートディレクトリ '/' は保存先に指定できません".into(),
        ));
    }
    let home_norm = resolve_with_existing_prefix(&paths.home);
    if target == home_norm {
        return Err(AppError::Config(
            "ホームディレクトリそのものは保存先に指定できません（専用のサブフォルダを指定してください）"
                .into(),
        ));
    }
    let cur_norm = resolve_with_existing_prefix(&paths.data);
    if target == cur_norm {
        return Err(AppError::Config(format!(
            "すでに現在の保存先と同じディレクトリです: {}",
            target.display()
        )));
    }
    let cache_norm = resolve_with_existing_prefix(&paths.cache);
    if target == cache_norm || target.starts_with(&cache_norm) || cache_norm.starts_with(target) {
        return Err(AppError::Config(format!(
            "検索索引キャッシュ ({}) と重複・包含関係になるパスは保存先に指定できません",
            cache_norm.display()
        )));
    }
    if check_nested && (target.starts_with(&cur_norm) || cur_norm.starts_with(target)) {
        return Err(AppError::Config(
            "移行モードでは現在と親子関係にあるディレクトリへ直接移行できません（切替のみを使うか別のフォルダを指定してください）"
                .into(),
        ));
    }
    Ok(())
}

pub fn inspect_target_data_dir(
    paths: &Paths,
    raw_target: &Path,
) -> Result<StorageTargetInspection, AppError> {
    let target = normalize_abs_dir_path(&raw_target.to_string_lossy(), &paths.home)?;
    check_data_dir_target_guards(paths, &target, false)?;

    let target_exists = target.is_dir();
    let target_is_empty = if target_exists {
        fs::read_dir(&target)
            .map(|mut rd| rd.next().is_none())
            .unwrap_or(false)
    } else {
        true
    };
    let source_counts = count_storage_dir(&paths.data);
    let target_counts = count_storage_dir(&target);

    let src_files = collect_managed_files(&paths.data)?;
    let mut conflicting_files = 0usize;
    if target_exists {
        for (rel, src_path) in &src_files {
            let dst_path = target.join(rel);
            if dst_path.is_file() && !files_identical(src_path, &dst_path) {
                conflicting_files += 1;
            }
        }
    }
    let recommended_mode = if target_counts.notes > 0 {
        StorageMigrationMode::SwitchOnly
    } else {
        StorageMigrationMode::Move
    };

    Ok(StorageTargetInspection {
        source_dir: paths.data.to_string_lossy().into_owned(),
        target_dir: target.to_string_lossy().into_owned(),
        target_exists,
        target_is_empty,
        source_counts,
        target_counts,
        conflicting_files,
        recommended_mode,
    })
}

fn copy_file_atomic(src: &Path, dst: &Path) -> Result<(), AppError> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    ensure_private_dir(parent)?;
    let pid = std::process::id();
    let fname = dst.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(".{fname}.{pid}.migrate.tmp"));
    let res = (|| -> Result<(), std::io::Error> {
        fs::copy(src, &tmp)?;
        if let Ok(f) = fs::File::open(&tmp) {
            let _ = f.sync_all();
        }
        set_mode_if_supported(&tmp, 0o600)?;
        fs::rename(&tmp, dst)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.map_err(|e| {
        AppError::Io(format!(
            "ファイルを移行できません ({} -> {}): {e}",
            src.display(),
            dst.display()
        ))
    })
}

fn cleanup_empty_managed_dirs(root: &Path) {
    let backups = root.join("backups");
    if backups.is_dir() {
        if let Ok(rd) = fs::read_dir(&backups) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let _ = fs::remove_dir(&p);
                }
            }
        }
        let _ = fs::remove_dir(&backups);
    }
    for sub in ["notes", "history", "trash"] {
        let _ = fs::remove_dir(root.join(sub));
    }
    let _ = fs::remove_dir(root);
}

/// 共有記憶の保存先ディレクトリを変更し、必要に応じてデータを移行して設定・索引を更新する。
pub fn change_data_dir(
    paths: &Paths,
    new_dir: Option<&Path>,
    mode: StorageMigrationMode,
    overwrite_existing: bool,
) -> Result<(Paths, StorageChangeReport), AppError> {
    let default_dir = resolve_with_existing_prefix(&paths.default_data_dir());
    let target = match new_dir {
        Some(p) => normalize_abs_dir_path(&p.to_string_lossy(), &paths.home)?,
        None => default_dir.clone(),
    };
    let check_nested = mode != StorageMigrationMode::SwitchOnly;
    check_data_dir_target_guards(paths, &target, check_nested)?;

    ensure_private_dir(&target)?;
    // 書き込み権限の事前検証
    let probe = target.join(format!(".agent-memory-write-probe.{}", std::process::id()));
    fs::write(&probe, b"probe").map_err(|e| {
        AppError::Io(format!(
            "保存先ディレクトリに書き込めません ({}): {e}",
            target.display()
        ))
    })?;
    let _ = fs::remove_file(&probe);

    let mut migrated_files = 0usize;
    let mut skipped_existing = 0usize;
    let mut removed_source_files = 0usize;
    let mut removable_sources = Vec::new();

    if matches!(mode, StorageMigrationMode::Move | StorageMigrationMode::Copy) {
        let src_files = collect_managed_files(&paths.data)?;
        for (rel, src_path) in src_files {
            let dst_path = target.join(&rel);
            if dst_path.is_file() {
                if files_identical(&src_path, &dst_path) {
                    removable_sources.push(src_path);
                    continue;
                }
                if !overwrite_existing {
                    skipped_existing += 1;
                    continue;
                }
            }
            copy_file_atomic(&src_path, &dst_path)?;
            migrated_files += 1;
            removable_sources.push(src_path);
        }
    }

    let mut settings = load_storage_settings(paths)?;
    settings.data_dir = if target == default_dir {
        None
    } else {
        Some(target.to_string_lossy().into_owned())
    };
    save_storage_settings(paths, &settings)?;

    let new_paths = Paths {
        home: paths.home.clone(),
        data: target.clone(),
        cache: paths.cache.clone(),
    };
    sync_github_watcher_marker(&new_paths);

    if mode == StorageMigrationMode::Move {
        for src_path in removable_sources {
            if fs::remove_file(&src_path).is_ok() {
                removed_source_files += 1;
            }
        }
        cleanup_empty_managed_dirs(&paths.data);
    }

    let indexed_total = {
        let idx = Index::open(&new_paths)?;
        idx.refresh(true, true)?;
        Some(idx.stats().total)
    };

    let report = StorageChangeReport {
        old_data_dir: paths.data.to_string_lossy().into_owned(),
        new_data_dir: target.to_string_lossy().into_owned(),
        mode,
        migrated_files,
        skipped_existing,
        removed_source_files,
        indexed_total,
        overridden_by_env: Paths::is_data_dir_overridden_by_env(),
    };
    Ok((new_paths, report))
}

fn is_ignored_detect_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".venv"
            | "__pycache__"
            | ".cache"
            | "vendor"
            | ".idea"
            | ".vscode"
            | ".system_generated"
            | "scratch"
    )
}

fn count_markdown_files_bounded(dir: &Path) -> usize {
    let mut count = 0usize;
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_DETECT_DEPTH || count >= MAX_DETECT_FILES {
            break;
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if is_ignored_detect_dir(&name) {
                    continue;
                }
                if name.starts_with('.')
                    && !matches!(name.as_str(), ".cursor" | ".claude" | ".windsurf" | ".cline")
                {
                    continue;
                }
                stack.push((p, depth + 1));
            } else if p.is_file() {
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                if matches!(ext, "md" | "markdown" | "mdc") {
                    count += 1;
                    if count >= MAX_DETECT_FILES {
                        break;
                    }
                }
            }
        }
    }
    count
}

fn has_claude_dir_layout(dir: &Path) -> (bool, usize) {
    let projects = dir.join("projects");
    if projects.is_dir() {
        let mut total = 0usize;
        let mut found_mem_dir = false;
        if let Ok(rd) = fs::read_dir(&projects) {
            for ent in rd.flatten() {
                let mem = ent.path().join("memory");
                if mem.is_dir() {
                    found_mem_dir = true;
                    total += count_md_in_dir(&mem);
                }
            }
        }
        if found_mem_dir {
            return (true, total);
        }
    }
    let direct_mem = dir.join("memory");
    if direct_mem.is_dir() {
        return (true, count_md_in_dir(&direct_mem));
    }
    if dir.file_name().and_then(|s| s.to_str()) == Some("memory") {
        let cnt = count_md_in_dir(dir);
        if cnt > 0 {
            return (true, cnt);
        }
    }
    let mut sub_mem_count = 0usize;
    let mut found_sub_mem = false;
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() && p.join("memory").is_dir() {
                found_sub_mem = true;
                sub_mem_count += count_md_in_dir(&p.join("memory"));
            }
        }
    }
    (found_sub_mem, sub_mem_count)
}

fn has_codex_dir_layout(dir: &Path) -> (bool, usize) {
    let has_v2 = dir.join("memories_v2").is_dir();
    let has_v1 = dir.join("memories").is_dir();
    let has_direct = dir.join("memory_summary.md").is_file()
        || dir.join("rollout_summaries").is_dir()
        || dir.join("extensions/ad_hoc/notes").is_dir();
    let has_state = fs::read_dir(dir)
        .ok()
        .is_some_and(|rd| {
            rd.flatten().any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|s| s.starts_with("state_") && s.ends_with(".sqlite"))
            })
        });
    if !(has_v2 || has_v1 || has_direct || has_state) {
        return (false, 0);
    }
    let mut approx = 0usize;
    for r in [dir.join("memories_v2"), dir.join("memories"), dir.to_path_buf()] {
        if r.is_dir() {
            if r.join("memory_summary.md").is_file() {
                approx += 1;
            }
            if r.join("MEMORY.md").is_file() {
                approx += 1;
            }
            approx += count_md_in_dir(&r.join("rollout_summaries"));
            approx += count_md_in_dir(&r.join("extensions/ad_hoc/notes"));
        }
    }
    (true, approx.max(1))
}

fn has_antigravity_dir_layout(dir: &Path) -> (bool, usize) {
    let roots = [
        dir.to_path_buf(),
        dir.join("antigravity"),
        dir.join("antigravity-cli"),
    ];
    let mut matched = false;
    let mut approx = 0usize;
    for r in &roots {
        if !r.is_dir() {
            continue;
        }
        if r.join("conversation_summaries.db").is_file() {
            matched = true;
            approx += 1;
        }
        if r.join("brain").is_dir() {
            matched = true;
            approx += count_markdown_files_bounded(&r.join("brain"));
        }
        if r.join("knowledge").is_dir() {
            matched = true;
            approx += count_markdown_files_bounded(&r.join("knowledge"));
        }
    }
    (matched, approx)
}

pub fn detect_directory_format(dir: &Path) -> Result<DetectedSourceInfo, AppError> {
    if !dir.is_dir() {
        return Err(AppError::Config(format!(
            "ディレクトリが見つかりません: {}",
            dir.display()
        )));
    }

    let mut agents = Vec::new();
    let mut approx_home = 0usize;
    if dir.join(".claude/projects").is_dir() {
        agents.push("Claude Code".to_string());
        approx_home += has_claude_dir_layout(&dir.join(".claude")).1;
    }
    if dir.join(".codex").is_dir() {
        agents.push("Codex".to_string());
        approx_home += has_codex_dir_layout(&dir.join(".codex")).1;
    }
    if dir.join(".local/share/opencode/opencode.db").is_file() {
        agents.push("OpenCode".to_string());
        approx_home += 1;
    }
    if dir.join(".gemini/antigravity").is_dir() || dir.join(".gemini/antigravity-cli").is_dir() {
        agents.push("Antigravity".to_string());
        approx_home += has_antigravity_dir_layout(&dir.join(".gemini")).1;
    }
    if !agents.is_empty() {
        return Ok(DetectedSourceInfo {
            path: dir.to_string_lossy().into_owned(),
            detected_format: CustomSourceFormat::AgentHome,
            is_shared_archive: false,
            summary: format!("複数エージェント記憶一式 ({})", agents.join("・")),
            approx_items: approx_home,
            detected_agents: agents,
        });
    }

    let notes_dir = dir.join("notes");
    if notes_dir.is_dir() {
        let note_cnt = count_md_in_dir(&notes_dir);
        if note_cnt > 0
            && (dir.join("history").is_dir()
                || dir.join("trash").is_dir()
                || dir.join("config.json").is_file()
                || fs::read_dir(&notes_dir).ok().is_some_and(|rd| {
                    rd.flatten().any(|e| {
                        let p = e.path();
                        p.extension().and_then(|s| s.to_str()) == Some("md")
                            && fs::read_to_string(&p).ok().is_some_and(|t| {
                                let (m, _) = parse_frontmatter(&t);
                                m.get_map("metadata").is_some()
                            })
                    })
                }))
        {
            return Ok(DetectedSourceInfo {
                path: dir.to_string_lossy().into_owned(),
                detected_format: CustomSourceFormat::Markdown,
                is_shared_archive: true,
                summary: format!("AI 共有記憶データ (共有ノート {note_cnt} 件)"),
                approx_items: note_cnt,
                detected_agents: vec!["共有ノート".to_string()],
            });
        }
    }

    if dir.join("opencode.db").is_file() {
        return Ok(DetectedSourceInfo {
            path: dir.to_string_lossy().into_owned(),
            detected_format: CustomSourceFormat::OpenCode,
            is_shared_archive: false,
            summary: "OpenCode DB (opencode.db)".to_string(),
            approx_items: 1,
            detected_agents: vec!["OpenCode".to_string()],
        });
    }

    let (is_codex, codex_cnt) = has_codex_dir_layout(dir);
    if is_codex {
        return Ok(DetectedSourceInfo {
            path: dir.to_string_lossy().into_owned(),
            detected_format: CustomSourceFormat::Codex,
            is_shared_archive: false,
            summary: format!("Codex 記憶ディレクトリ (約 {codex_cnt} 項目)"),
            approx_items: codex_cnt,
            detected_agents: vec!["Codex".to_string()],
        });
    }

    let (is_agy, agy_cnt) = has_antigravity_dir_layout(dir);
    if is_agy {
        return Ok(DetectedSourceInfo {
            path: dir.to_string_lossy().into_owned(),
            detected_format: CustomSourceFormat::Antigravity,
            is_shared_archive: false,
            summary: format!("Antigravity 記憶ディレクトリ (約 {agy_cnt} 項目)"),
            approx_items: agy_cnt,
            detected_agents: vec!["Antigravity".to_string()],
        });
    }

    let (is_claude, claude_cnt) = has_claude_dir_layout(dir);
    if is_claude {
        return Ok(DetectedSourceInfo {
            path: dir.to_string_lossy().into_owned(),
            detected_format: CustomSourceFormat::Claude,
            is_shared_archive: false,
            summary: format!("Claude Code 記憶ディレクトリ ({claude_cnt} 件)"),
            approx_items: claude_cnt,
            detected_agents: vec!["Claude Code".to_string()],
        });
    }

    let md_cnt = count_markdown_files_bounded(dir);
    Ok(DetectedSourceInfo {
        path: dir.to_string_lossy().into_owned(),
        detected_format: CustomSourceFormat::Markdown,
        is_shared_archive: false,
        summary: format!("Markdown 記憶ファイル ({md_cnt} 件)"),
        approx_items: md_cnt,
        detected_agents: Vec::new(),
    })
}

fn built_in_source_roots(paths: &Paths) -> Vec<PathBuf> {
    let h = &paths.home;
    let raw = vec![
        h.clone(),
        paths.data.clone(),
        paths.notes(),
        paths.cache.clone(),
        h.join(".claude"),
        h.join(".claude/projects"),
        h.join(".codex"),
        h.join(".codex/memories"),
        h.join(".codex/memories_v2"),
        h.join(".local/share/opencode"),
        h.join(".gemini"),
        h.join(".gemini/antigravity"),
        h.join(".gemini/antigravity-cli"),
    ];
    raw.into_iter()
        .map(|p| resolve_with_existing_prefix(&p))
        .collect()
}

pub fn validate_custom_source_dir(paths: &Paths, dir: &Path) -> Result<PathBuf, AppError> {
    let norm = normalize_abs_dir_path(&dir.to_string_lossy(), &paths.home)?;
    if !norm.is_dir() {
        return Err(AppError::Config(format!(
            "ディレクトリが見つかりません: {}",
            norm.display()
        )));
    }
    if norm == Path::new("/") {
        return Err(AppError::Config(
            "ルートディレクトリ '/' は登録できません".into(),
        ));
    }
    for builtin in built_in_source_roots(paths) {
        if norm == builtin {
            return Err(AppError::Config(format!(
                "すでに標準の監視対象ディレクトリです: {}",
                norm.display()
            )));
        }
    }
    Ok(norm)
}

fn make_unique_source_id(label: &str, path: &Path, existing: &[CustomSourceConfig]) -> String {
    let used: HashSet<&str> = existing.iter().map(|s| s.id.as_str()).collect();
    let base = normalize_name(label)
        .or_else(|_| {
            let bn = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("source");
            normalize_name(bn)
        })
        .unwrap_or_else(|_| format!("src-{}", short_sha1(&path.to_string_lossy(), 8)));
    if !used.contains(base.as_str()) {
        return base;
    }
    for idx in 2..1000 {
        let cand = format!("{base}-{idx}");
        if !used.contains(cand.as_str()) {
            return cand;
        }
    }
    format!("src-{}", short_sha1(&path.to_string_lossy(), 8))
}

pub fn list_custom_sources(paths: &Paths) -> Result<Vec<CustomSourceConfig>, AppError> {
    Ok(load_storage_settings(paths)?.custom_sources)
}

pub fn add_custom_source(
    paths: &Paths,
    raw_path: &Path,
    label: &str,
    format: CustomSourceFormat,
    project: &str,
) -> Result<CustomSourceConfig, AppError> {
    let norm = validate_custom_source_dir(paths, raw_path)?;
    let mut settings = load_storage_settings(paths)?;
    for existing in &settings.custom_sources {
        let ex_norm = resolve_with_existing_prefix(&expand_user_path(&existing.path, &paths.home));
        if ex_norm == norm {
            return Err(AppError::Config(format!(
                "このディレクトリはすでに登録されています ({}): {}",
                existing.label,
                norm.display()
            )));
        }
    }

    let proj_clean = {
        let p = one_line(project);
        if !p.is_empty() && !p.starts_with('/') {
            return Err(AppError::Config(format!(
                "既定プロジェクトは '/' で始まる絶対パスを指定してください: {p}"
            )));
        }
        p
    };

    let clean_label = {
        let l = one_line(label);
        if l.is_empty() {
            norm.file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("外部記憶")
                .to_string()
        } else {
            l
        }
    };

    let id = make_unique_source_id(&clean_label, &norm, &settings.custom_sources);
    let item = CustomSourceConfig {
        id,
        label: clean_label,
        path: norm.to_string_lossy().into_owned(),
        format,
        enabled: true,
        project: proj_clean,
    };
    settings.custom_sources.push(item.clone());
    save_storage_settings(paths, &settings)?;
    Ok(item)
}

fn find_custom_source_idx(
    sources: &[CustomSourceConfig],
    id_or_path: &str,
    home: &Path,
) -> Option<usize> {
    let needle = id_or_path.trim();
    if let Some(pos) = sources.iter().position(|s| s.id == needle) {
        return Some(pos);
    }
    let norm = resolve_with_existing_prefix(&expand_user_path(needle, home));
    sources
        .iter()
        .position(|s| resolve_with_existing_prefix(&expand_user_path(&s.path, home)) == norm)
}

pub fn remove_custom_source(
    paths: &Paths,
    id_or_path: &str,
) -> Result<CustomSourceConfig, AppError> {
    let mut settings = load_storage_settings(paths)?;
    let Some(idx) = find_custom_source_idx(&settings.custom_sources, id_or_path, &paths.home)
    else {
        return Err(AppError::Config(format!(
            "登録済みの記憶ディレクトリが見つかりません: {id_or_path}"
        )));
    };
    let removed = settings.custom_sources.remove(idx);
    save_storage_settings(paths, &settings)?;
    Ok(removed)
}

pub fn set_custom_source_enabled(
    paths: &Paths,
    id_or_path: &str,
    enabled: bool,
) -> Result<CustomSourceConfig, AppError> {
    let mut settings = load_storage_settings(paths)?;
    let Some(idx) = find_custom_source_idx(&settings.custom_sources, id_or_path, &paths.home)
    else {
        return Err(AppError::Config(format!(
            "登録済みの記憶ディレクトリが見つかりません: {id_or_path}"
        )));
    };
    settings.custom_sources[idx].enabled = enabled;
    let updated = settings.custom_sources[idx].clone();
    save_storage_settings(paths, &settings)?;
    Ok(updated)
}

/// 登録済みディレクトリが複数エージェント単位でどのカテゴリに展開されるかを要約する。
pub fn custom_source_capabilities(src: &CustomSourceConfig) -> BTreeMap<&'static str, usize> {
    let mut out = BTreeMap::new();
    let p = Path::new(&src.path);
    if !p.is_dir() {
        return out;
    }
    match src.format {
        CustomSourceFormat::Claude => {
            out.insert("claude", has_claude_dir_layout(p).1);
        }
        CustomSourceFormat::Codex => {
            out.insert("codex", has_codex_dir_layout(p).1);
        }
        CustomSourceFormat::OpenCode => {
            out.insert("opencode", usize::from(p.join("opencode.db").is_file()));
        }
        CustomSourceFormat::Antigravity => {
            out.insert("antigravity", has_antigravity_dir_layout(p).1);
        }
        CustomSourceFormat::Markdown => {
            out.insert("external", count_markdown_files_bounded(p));
        }
        CustomSourceFormat::AgentHome => {
            if p.join(".claude/projects").is_dir() {
                out.insert("claude", has_claude_dir_layout(&p.join(".claude")).1);
            }
            if p.join(".codex").is_dir() {
                out.insert("codex", has_codex_dir_layout(&p.join(".codex")).1);
            }
            if p.join(".local/share/opencode/opencode.db").is_file() {
                out.insert("opencode", 1);
            }
            if p.join(".gemini/antigravity").is_dir() || p.join(".gemini/antigravity-cli").is_dir()
            {
                out.insert("antigravity", has_antigravity_dir_layout(&p.join(".gemini")).1);
            }
        }
        CustomSourceFormat::Auto => {
            if let Ok(det) = detect_directory_format(p) {
                match det.detected_format {
                    CustomSourceFormat::AgentHome => {
                        let mut dummy = src.clone();
                        dummy.format = CustomSourceFormat::AgentHome;
                        return custom_source_capabilities(&dummy);
                    }
                    CustomSourceFormat::Claude => {
                        out.insert("claude", det.approx_items);
                    }
                    CustomSourceFormat::Codex => {
                        out.insert("codex", det.approx_items);
                    }
                    CustomSourceFormat::OpenCode => {
                        out.insert("opencode", det.approx_items);
                    }
                    CustomSourceFormat::Antigravity => {
                        out.insert("antigravity", det.approx_items);
                    }
                    CustomSourceFormat::Markdown | CustomSourceFormat::Auto => {
                        out.insert("external", det.approx_items);
                    }
                }
            }
        }
    }
    out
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
            data: base.join("home/.local/share/agent-memory"),
            cache: base.join("cache"),
        };
        (tmp, paths)
    }

    #[test]
    fn storage_resolve_priority_and_migration_modes() {
        let (tmp, paths) = make_paths();
        save_note(
            &paths,
            "move-note",
            "移行テスト",
            "保存先変更後も読めること",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        fs::write(paths.config(), "{}\n").unwrap();

        let new_dir = tmp.path().join("cloud-memory");
        let insp = inspect_target_data_dir(&paths, &new_dir).unwrap();
        assert!(!insp.target_exists);
        assert_eq!(insp.source_counts.notes, 1);
        assert_eq!(insp.recommended_mode, StorageMigrationMode::Move);

        // Move 移行
        let (moved_paths, rep) =
            change_data_dir(&paths, Some(&new_dir), StorageMigrationMode::Move, false).unwrap();
        assert_eq!(rep.migrated_files, 2);
        assert_eq!(rep.removed_source_files, 2);
        assert!(moved_paths.notes().join("move-note.md").is_file());
        assert!(!paths.notes().join("move-note.md").exists());

        // storage.json が正しく書かれ、Paths::read_configured_data_dir で読めること
        let configured = Paths::read_configured_data_dir(&paths.storage_config(), &paths.home);
        assert_eq!(configured, Some(new_dir.canonicalize().unwrap()));

        // Copy で別の場所へ複製
        let copy_dir = tmp.path().join("copy-memory");
        let (copied_paths, rep_copy) =
            change_data_dir(&moved_paths, Some(&copy_dir), StorageMigrationMode::Copy, false)
                .unwrap();
        assert_eq!(rep_copy.migrated_files, 2);
        assert_eq!(rep_copy.removed_source_files, 0);
        assert!(moved_paths.notes().join("move-note.md").is_file());
        assert!(copied_paths.notes().join("move-note.md").is_file());

        // 既定ディレクトリへ戻す (SwitchOnly / Move)
        let (reset_paths, _) =
            change_data_dir(&copied_paths, None, StorageMigrationMode::Move, false).unwrap();
        assert_eq!(
            reset_paths.data.canonicalize().unwrap(),
            reset_paths.default_data_dir().canonicalize().unwrap()
        );
        assert!(!reset_paths.is_custom_data_dir());
    }

    #[test]
    fn migration_preserves_conflicts_and_rejects_bad_targets() {
        let (tmp, paths) = make_paths();
        save_note(
            &paths,
            "shared-conflict",
            "元版",
            "元の本文",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();

        let target = tmp.path().join("existing-target");
        let target_paths = Paths {
            home: paths.home.clone(),
            data: target.clone(),
            cache: paths.cache.clone(),
        };
        save_note(
            &target_paths,
            "shared-conflict",
            "移行先版",
            "移行先の本文",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();

        let insp = inspect_target_data_dir(&paths, &target).unwrap();
        assert_eq!(insp.conflicting_files, 1);
        assert_eq!(insp.recommended_mode, StorageMigrationMode::SwitchOnly);

        // overwrite=false の Move では競合ファイルをスキップし、移行元ファイルも削除しない
        let (p2, rep) =
            change_data_dir(&paths, Some(&target), StorageMigrationMode::Move, false).unwrap();
        assert_eq!(rep.skipped_existing, 1);
        assert!(paths.notes().join("shared-conflict.md").is_file());
        assert!(fs::read_to_string(p2.notes().join("shared-conflict.md"))
            .unwrap()
            .contains("移行先の本文"));

        // 不正パス拒否
        assert!(inspect_target_data_dir(&p2, Path::new("/")).is_err());
        assert!(inspect_target_data_dir(&p2, &p2.home).is_err());
        assert!(inspect_target_data_dir(&p2, &p2.cache).is_err());
        assert!(change_data_dir(
            &p2,
            Some(&p2.data.join("sub")),
            StorageMigrationMode::Move,
            false
        )
        .is_err());
    }

    #[test]
    fn detects_formats_and_manages_custom_sources() {
        let (tmp, paths) = make_paths();
        let claude_dir = tmp.path().join("ext-claude");
        fs::create_dir_all(claude_dir.join("projects/-foo/memory")).unwrap();
        fs::write(claude_dir.join("projects/-foo/memory/tip.md"), "# Tip\nBody").unwrap();
        let det_c = detect_directory_format(&claude_dir).unwrap();
        assert_eq!(det_c.detected_format, CustomSourceFormat::Claude);

        let md_dir = tmp.path().join("cursor-rules");
        fs::create_dir_all(md_dir.join(".cursor/rules")).unwrap();
        fs::write(md_dir.join(".cursor/rules/style.mdc"), "# Style\nRule").unwrap();
        let det_m = detect_directory_format(&md_dir).unwrap();
        assert_eq!(det_m.detected_format, CustomSourceFormat::Markdown);
        assert_eq!(det_m.approx_items, 1);

        let archive_dir = tmp.path().join("old-shared");
        let arch_paths = Paths {
            home: paths.home.clone(),
            data: archive_dir.clone(),
            cache: paths.cache.clone(),
        };
        save_note(
            &arch_paths,
            "archived",
            "旧データ",
            "旧本文",
            "project",
            "",
            "user",
            &[],
        )
        .unwrap();
        let det_a = detect_directory_format(&archive_dir).unwrap();
        assert!(det_a.is_shared_archive);

        // CRUD & 組み込みルート重複拒否
        let added = add_custom_source(
            &paths,
            &md_dir,
            "Cursor ルール",
            CustomSourceFormat::Auto,
            "/etc/nixos",
        )
        .unwrap();
        assert_eq!(list_custom_sources(&paths).unwrap().len(), 1);
        assert!(add_custom_source(&paths, &md_dir, "Dup", CustomSourceFormat::Auto, "").is_err());
        assert!(add_custom_source(&paths, &paths.home, "Home", CustomSourceFormat::Auto, "").is_err());

        let toggled = set_custom_source_enabled(&paths, &added.id, false).unwrap();
        assert!(!toggled.enabled);
        let removed = remove_custom_source(&paths, &added.id).unwrap();
        assert_eq!(removed.id, added.id);
        assert!(list_custom_sources(&paths).unwrap().is_empty());
    }
}
