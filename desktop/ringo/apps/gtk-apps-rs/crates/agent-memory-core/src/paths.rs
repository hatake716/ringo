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
    /// 環境変数からパスを決定する (XDG_* は見ない)。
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
        let data = std::env::var("AGENT_MEMORY_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&env_home).join(".local/share/agent-memory"));
        let cache = std::env::var("AGENT_MEMORY_CACHE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&env_home).join(".cache/agent-memory"));
        Self { home, data, cache }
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

/// フォルダーが無ければ作成し、権限 0o700 を設定する。
pub fn ensure_private_dir(path: &Path) -> Result<(), AppError> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
