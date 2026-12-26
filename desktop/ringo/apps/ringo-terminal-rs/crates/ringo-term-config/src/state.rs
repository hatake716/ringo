//! Persistent UI state (`~/.local/state/ringo-terminal/state.json`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::config::{default_state_home, Config};

pub const MIN_SIDEBAR_WIDTH: i32 = 170;
pub const MAX_SIDEBAR_WIDTH: i32 = 480;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiState {
    #[serde(default)]
    pub sidebar_visible: Option<bool>,
    #[serde(default)]
    pub sidebar_width: Option<i32>,
    #[serde(default)]
    pub sidebar_show_siblings: Option<bool>,
    #[serde(default)]
    pub sidebar_show_hidden: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedSidebarPrefs {
    pub visible: bool,
    pub width: i32,
    pub show_siblings: bool,
    pub show_hidden: bool,
}

pub fn ui_state_path(state_home: &Path) -> PathBuf {
    state_home.join("ringo-terminal").join("state.json")
}

pub fn default_ui_state_path() -> PathBuf {
    ui_state_path(&default_state_home())
}

impl UiState {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut state) = serde_json::from_str::<Self>(&text) else {
            return Self::default();
        };
        state.sanitize();
        state
    }

    pub fn load_default() -> Self {
        Self::load(&default_ui_state_path())
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let Some(dir) = path.parent() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "state path has no parent directory",
            ));
        };
        fs::create_dir_all(dir)?;

        let mut sanitized = self.clone();
        sanitized.sanitize();

        let mut json = serde_json::to_string_pretty(&sanitized)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        json.push('\n');

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".state-{}-{seq}.tmp", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if write_res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write_res
    }

    pub fn save_default(&self) -> std::io::Result<()> {
        self.save(&default_ui_state_path())
    }

    fn sanitize(&mut self) {
        if let Some(ref mut w) = self.sidebar_width {
            *w = (*w).clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
        }
    }
}

pub fn resolve_sidebar_prefs(cfg: &Config, saved: &UiState) -> ResolvedSidebarPrefs {
    let visible = cfg
        .cli_sidebar_override
        .or(saved.sidebar_visible)
        .unwrap_or(cfg.ringo_sidebar);
    let width = cfg
        .cli_sidebar_width_override
        .or(saved.sidebar_width)
        .unwrap_or(cfg.ringo_sidebar_width)
        .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
    let show_siblings = cfg
        .cli_sidebar_show_siblings_override
        .or(saved.sidebar_show_siblings)
        .unwrap_or(cfg.ringo_sidebar_show_siblings);
    let show_hidden = saved.sidebar_show_hidden.unwrap_or(false);
    ResolvedSidebarPrefs {
        visible,
        width,
        show_siblings,
        show_hidden,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_corrupt_state_return_default() {
        let td = tempfile::tempdir().unwrap();
        let missing = ui_state_path(td.path());
        assert_eq!(UiState::load(&missing), UiState::default());

        fs::create_dir_all(missing.parent().unwrap()).unwrap();
        fs::write(&missing, "{ invalid json !!!").unwrap();
        assert_eq!(UiState::load(&missing), UiState::default());
    }

    #[test]
    fn save_and_load_round_trip_and_clamp_width() {
        let td = tempfile::tempdir().unwrap();
        let path = ui_state_path(td.path());

        let state = UiState {
            sidebar_visible: Some(false),
            sidebar_width: Some(50),
            sidebar_show_siblings: Some(true),
            sidebar_show_hidden: Some(true),
        };
        state.save(&path).unwrap();
        let loaded = UiState::load(&path);
        assert_eq!(loaded.sidebar_visible, Some(false));
        assert_eq!(loaded.sidebar_width, Some(MIN_SIDEBAR_WIDTH));
        assert_eq!(loaded.sidebar_show_siblings, Some(true));
        assert_eq!(loaded.sidebar_show_hidden, Some(true));

        let wide = UiState {
            sidebar_visible: Some(true),
            sidebar_width: Some(999),
            sidebar_show_siblings: Some(false),
            sidebar_show_hidden: Some(false),
        };
        wide.save(&path).unwrap();
        let loaded_wide = UiState::load(&path);
        assert_eq!(loaded_wide.sidebar_width, Some(MAX_SIDEBAR_WIDTH));
    }

    #[test]
    fn resolve_sidebar_prefs_precedence() {
        let mut cfg = Config::default();
        // Default config has ringo_sidebar = true, width = 240, show_siblings = false.
        assert_eq!(
            resolve_sidebar_prefs(&cfg, &UiState::default()),
            ResolvedSidebarPrefs {
                visible: true,
                width: 240,
                show_siblings: false,
                show_hidden: false,
            }
        );

        // Saved state overrides config defaults/files.
        let saved = UiState {
            sidebar_visible: Some(false),
            sidebar_width: Some(310),
            sidebar_show_siblings: Some(true),
            sidebar_show_hidden: Some(true),
        };
        assert_eq!(
            resolve_sidebar_prefs(&cfg, &saved),
            ResolvedSidebarPrefs {
                visible: false,
                width: 310,
                show_siblings: true,
                show_hidden: true,
            }
        );

        // Saved `true` overrides config file `ringo-sidebar = false`.
        cfg.ringo_sidebar = false;
        let saved_open = UiState {
            sidebar_visible: Some(true),
            sidebar_width: Some(260),
            sidebar_show_siblings: Some(false),
            sidebar_show_hidden: Some(false),
        };
        assert!(resolve_sidebar_prefs(&cfg, &saved_open).visible);

        // Explicit CLI overrides beat saved state.
        cfg.cli_sidebar_override = Some(false);
        cfg.cli_sidebar_width_override = Some(350);
        cfg.cli_sidebar_show_siblings_override = Some(true);
        assert_eq!(
            resolve_sidebar_prefs(&cfg, &saved_open),
            ResolvedSidebarPrefs {
                visible: false,
                width: 350,
                show_siblings: true,
                show_hidden: false,
            }
        );
    }
}
