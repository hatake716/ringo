use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic::{write_file_atomic, xdg_config_home};
use crate::entry::{SortKey, SortOrder, ViewMode};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FinderPrefs {
    pub view_mode: ViewMode,
    pub sort_key: SortKey,
    pub sort_order: SortOrder,
    pub folders_first: bool,
    pub show_hidden: bool,
    pub show_path_bar: bool,
    pub show_status_bar: bool,
    pub show_sidebar: bool,
    pub show_preview_pane: bool,
    pub icon_size: u32,
    pub window_width: i32,
    pub window_height: i32,
    pub open_folders_in_tabs: bool,
    pub default_folder: Option<PathBuf>,
    pub confirm_empty_trash: bool,
    pub confirm_delete_permanently: bool,
    pub search_contents_default: bool,
    pub show_terminal: bool,
    pub terminal_height: i32,
    pub terminal_sync_cwd: bool,
    pub terminal_mode: String,
    pub terminal_split_percent: i32,
}

impl Default for FinderPrefs {
    fn default() -> Self {
        Self {
            view_mode: ViewMode::Icons,
            sort_key: SortKey::Name,
            sort_order: SortOrder::Ascending,
            folders_first: true,
            show_hidden: false,
            show_path_bar: true,
            show_status_bar: true,
            show_sidebar: true,
            show_preview_pane: false,
            icon_size: 64,
            window_width: 1120,
            window_height: 700,
            open_folders_in_tabs: true,
            default_folder: None,
            confirm_empty_trash: true,
            confirm_delete_permanently: true,
            search_contents_default: false,
            show_terminal: false,
            terminal_height: 240,
            terminal_sync_cwd: true,
            terminal_mode: "shell".to_string(),
            terminal_split_percent: 56,
        }
    }
}

impl FinderPrefs {
    pub fn default_config_path() -> PathBuf {
        xdg_config_home().join("files-rs/prefs.json")
    }

    pub fn legacy_config_path() -> PathBuf {
        xdg_config_home().join("finder-rs/prefs.json")
    }

    pub fn load() -> Self {
        Self::load_with_migration(&Self::default_config_path(), &Self::legacy_config_path())
    }

    pub fn load_with_migration(path: &Path, legacy_path: &Path) -> Self {
        if path.exists() {
            return Self::load_from(path);
        }
        if legacy_path.exists() {
            let prefs = Self::load_from(legacy_path);
            let _ = prefs.save_to(path);
            return prefs;
        }
        Self::default()
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&content).unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&Self::default_config_path())
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let mut json = serde_json::to_string_pretty(self)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        json.push('\n');
        write_file_atomic(path, json.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn prefs_round_trip_and_partial_json_defaults() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("files-rs/prefs.json");

        let mut prefs = FinderPrefs::default();
        prefs.view_mode = ViewMode::Columns;
        prefs.sort_key = SortKey::DateModified;
        prefs.sort_order = SortOrder::Descending;
        prefs.show_hidden = true;
        prefs.icon_size = 96;
        prefs.default_folder = Some(PathBuf::from("/tmp/work"));
        prefs.show_terminal = true;
        prefs.terminal_height = 310;
        prefs.terminal_sync_cwd = false;
        prefs.terminal_mode = "split".to_string();
        prefs.terminal_split_percent = 62;
        prefs.save_to(&path).unwrap();

        let loaded = FinderPrefs::load_from(&path);
        assert_eq!(loaded, prefs);

        // Partial JSON fills remaining fields from Default.
        let partial = dir.path().join("partial.json");
        fs::write(&partial, r#"{"view_mode":"list","show_preview_pane":true}"#).unwrap();
        let loaded_partial = FinderPrefs::load_from(&partial);
        assert_eq!(loaded_partial.view_mode, ViewMode::List);
        assert!(loaded_partial.show_preview_pane);
        assert_eq!(loaded_partial.icon_size, 64);
        assert!(loaded_partial.folders_first);
        assert!(!loaded_partial.show_terminal);
        assert_eq!(loaded_partial.terminal_height, 240);
        assert!(loaded_partial.terminal_sync_cwd);
        assert_eq!(loaded_partial.terminal_mode, "shell");
        assert_eq!(loaded_partial.terminal_split_percent, 56);

        // Missing or corrupt file gracefully yields Default.
        assert_eq!(
            FinderPrefs::load_from(&dir.path().join("missing.json")),
            FinderPrefs::default()
        );
        let corrupt = dir.path().join("corrupt.json");
        fs::write(&corrupt, b"{not json").unwrap();
        assert_eq!(FinderPrefs::load_from(&corrupt), FinderPrefs::default());
    }

    #[test]
    fn prefs_migrates_from_legacy_finder_rs_path() {
        let dir = TempDir::new().unwrap();
        let new_path = dir.path().join("files-rs/prefs.json");
        let legacy_path = dir.path().join("finder-rs/prefs.json");

        let mut legacy = FinderPrefs::default();
        legacy.view_mode = ViewMode::List;
        legacy.icon_size = 80;
        legacy.save_to(&legacy_path).unwrap();

        let loaded = FinderPrefs::load_with_migration(&new_path, &legacy_path);
        assert_eq!(loaded, legacy);
        assert!(new_path.exists());
        assert_eq!(FinderPrefs::load_from(&new_path), legacy);
    }
}
