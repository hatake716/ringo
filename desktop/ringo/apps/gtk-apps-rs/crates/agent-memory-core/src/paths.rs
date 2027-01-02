//! 置き場所の解決と秘密ディレクトリの作成。

use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// ユーザーに返すエラー型 (Python の NoteError / ConfigError / InstallError 相当)。
#[derive(Debug, Clone)]
pub enum AppError {
    Note(String),
    Config(String),
    Install(String),
    Io(String),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Note(s) | Self::Config(s) | Self::Install(s) | Self::Io(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// 共有記憶および各ツール記憶のパス集合。
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl Paths {
    /// 環境変数および `~/.config/agent-memory/storage.json` からパスを決定する (XDG_* は見ない)。
    pub fn resolve() -> Self {
        let env_home = std::env::var("HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(fallback_home_dir);
        let home = std::env::var("AGENT_MEMORY_SOURCES_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&env_home));
        let storage_cfg_path = std::env::var("AGENT_MEMORY_STORAGE_CONFIG")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&env_home).join(".config/agent-memory/storage.json"));
        let data = std::env::var("AGENT_MEMORY_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| Self::read_configured_data_dir(&storage_cfg_path, Path::new(&env_home)))
            .unwrap_or_else(|| PathBuf::from(&env_home).join(".local/share/agent-memory"));
        let cache = std::env::var("AGENT_MEMORY_CACHE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&env_home).join(".cache/agent-memory"));
        Self { home, data, cache }
    }

    /// `storage.json` に書かれたカスタム `data_dir` を安全に読み取る (不正値は無視)。
    pub fn read_configured_data_dir(storage_cfg_path: &Path, home: &Path) -> Option<PathBuf> {
        let text = fs::read_to_string(storage_cfg_path).ok()?;
        let val: serde_json::Value = serde_json::from_str(&text).ok()?;
        let raw = val.get("data_dir")?.as_str()?.trim();
        if raw.is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
            return None;
        }
        let expanded = if raw == "~" {
            home.to_path_buf()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            home.join(rest)
        } else {
            PathBuf::from(raw)
        };
        if expanded.is_absolute() {
            Some(expanded)
        } else {
            None
        }
    }

    pub fn default_data_dir(&self) -> PathBuf {
        self.home.join(".local/share/agent-memory")
    }

    pub fn storage_config(&self) -> PathBuf {
        std::env::var("AGENT_MEMORY_STORAGE_CONFIG")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".config/agent-memory/storage.json"))
    }

    pub fn github_watcher_marker(&self) -> PathBuf {
        self.home.join(".config/agent-memory/github-watcher.enabled")
    }

    pub fn is_data_dir_overridden_by_env() -> bool {
        std::env::var("AGENT_MEMORY_HOME")
            .ok()
            .is_some_and(|s| !s.is_empty())
    }

    pub fn is_custom_data_dir(&self) -> bool {
        let cur = self
            .data
            .canonicalize()
            .unwrap_or_else(|_| self.data.clone());
        let def_raw = self.default_data_dir();
        let def = def_raw.canonicalize().unwrap_or(def_raw);
        cur != def
    }

    pub fn notes(&self) -> PathBuf {
        self.data.join("notes")
    }

    pub fn history(&self) -> PathBuf {
        self.data.join("history")
    }

    pub fn trash(&self) -> PathBuf {
        self.data.join("trash")
    }

    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }

    pub fn config(&self) -> PathBuf {
        self.data.join("config.json")
    }

    pub fn index_db(&self) -> PathBuf {
        self.cache.join("index.sqlite")
    }

    pub fn state(&self) -> PathBuf {
        self.cache.join("state")
    }

    pub fn github_config(&self) -> PathBuf {
        self.data.join("github-backup.json")
    }

    pub fn github_mirror_dir(&self) -> PathBuf {
        self.cache.join("github-backup/repo")
    }

    pub fn github_lock_file(&self) -> PathBuf {
        self.state().join("github-backup.lock")
    }

    pub fn github_pending_file(&self) -> PathBuf {
        self.state().join("github-backup.pending")
    }

    pub fn github_status_file(&self) -> PathBuf {
        self.state().join("github-backup-status.json")
    }

    pub fn github_log_file(&self) -> PathBuf {
        self.state().join("github-backup.log")
    }
}

fn fallback_home_dir() -> String {
    unsafe {
        let uid = libc::getuid();
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_dir.is_null() {
            if let Ok(s) = std::ffi::CStr::from_ptr((*pw).pw_dir).to_str() {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    "/tmp".to_string()
}

/// POSIX 権限設定を試み、FUSE / FAT / rclone 等の未対応ファイルシステムでは無視する。
pub fn set_mode_if_supported(path: &Path, mode: u32) -> Result<(), std::io::Error> {
    match fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == std::io::ErrorKind::Unsupported
                || matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// フォルダーが無ければ作成し、権限 0o700 を設定する。
pub fn ensure_private_dir(path: &Path) -> Result<(), AppError> {
    fs::create_dir_all(path)?;
    set_mode_if_supported(path, 0o700)?;
    Ok(())
}
