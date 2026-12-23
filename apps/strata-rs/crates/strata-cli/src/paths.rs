//! Standard XDG and Strata directory resolution helpers.

use std::env;
use std::path::{Path, PathBuf};

/// Expand a leading `~` or `~/` to the user's home directory.
pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(raw)
}

/// Resolve user's HOME directory.
pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Resolve `XDG_CONFIG_HOME` defaulting to `~/.config`.
pub fn xdg_config_home() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
}

/// Resolve `XDG_DATA_HOME` defaulting to `~/.local/share`.
pub fn xdg_data_home() -> PathBuf {
    env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"))
}

/// Resolve `XDG_STATE_HOME` defaulting to `~/.local/state`.
pub fn xdg_state_home() -> PathBuf {
    env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/state"))
}

/// Resolve `XDG_RUNTIME_DIR` defaulting to `/run/user/<uid>`.
pub fn xdg_runtime_dir() -> PathBuf {
    if let Some(val) = env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(val);
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/run/user/{uid}"))
}

/// Resolve the active Strata source directory following Strata shell precedence.
pub fn strata_source_dir() -> PathBuf {
    if let Some(val) = env::var_os("STRATA_SOURCE").filter(|s| !s.is_empty()) {
        return canonicalize_or_original(&PathBuf::from(val));
    }
    let xdg_src = xdg_data_home().join("strata/source");
    if xdg_src.is_dir() {
        return canonicalize_or_original(&xdg_src);
    }
    let fallback = home_dir().join("src/Strata");
    canonicalize_or_original(&fallback)
}

/// Resolve Strata config directory (`$XDG_CONFIG_HOME/strata`).
pub fn strata_config_dir() -> PathBuf {
    xdg_config_home().join("strata")
}

/// Resolve Strata data directory (`$XDG_DATA_HOME/strata`).
pub fn strata_data_dir() -> PathBuf {
    xdg_data_home().join("strata")
}

fn canonicalize_or_original(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
