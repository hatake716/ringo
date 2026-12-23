//! アプリ自身の保存値 (~/.local/state/cliamp-music/state.json)。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::common::{log, xdg_state_home};
use crate::protocol::{fold_text, parse_playlist_hits_array, public_playlist_key, PlaylistInfo};

pub const MAX_RECENT_SEARCHES: usize = 12;
pub const RIGHT_PANELS: &[&str] = &["", "lyrics", "queue"];

pub fn default_path() -> PathBuf {
    PathBuf::from(xdg_state_home())
        .join("cliamp-music")
        .join("state.json")
}

pub struct GuiState {
    pub path: PathBuf,
    pub recent_searches: Vec<String>,
    pub search_scope: String,
    pub right_panel: String,
    pub last_page: String,
    pub window_width: i32,
    pub window_height: i32,
    pub window_maximized: bool,
    pub extra: Map<String, Value>,
    saved_playlists: Vec<((String, String), PlaylistInfo)>,
}

impl GuiState {
    pub fn new(path: Option<PathBuf>) -> Self {
        let mut st = Self {
            path: path.unwrap_or_else(default_path),
            recent_searches: Vec::new(),
            search_scope: "spotify".to_string(),
            right_panel: String::new(),
            last_page: "home".to_string(),
            window_width: 1180,
            window_height: 760,
            window_maximized: false,
            extra: Map::new(),
            saved_playlists: Vec::new(),
        };
        st.load();
        st
    }

    pub fn load(&mut self) {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                log(&format!(
                    "{} を読めないので既定値で始めます: {e}",
                    self.path.display()
                ));
                return;
            }
        };
        let data: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                log(&format!(
                    "{} を読めないので既定値で始めます: {e}",
                    self.path.display()
                ));
                return;
            }
        };
        let Some(obj) = data.as_object() else {
            log(&format!(
                "{} の形が違うので既定値で始めます",
                self.path.display()
            ));
            return;
        };
        if let Some(arr) = obj.get("saved_playlists").and_then(Value::as_array) {
            self.load_saved_playlists(arr);
        }
        if let Some(arr) = obj.get("recent_searches").and_then(Value::as_array) {
            self.recent_searches = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .take(MAX_RECENT_SEARCHES)
                .map(String::from)
                .collect();
        }
        if let Some(scope) = obj.get("search_scope").and_then(Value::as_str) {
            if !scope.is_empty() {
                self.search_scope = scope.to_string();
            }
        }
        if let Some(panel) = obj.get("right_panel").and_then(Value::as_str) {
            if RIGHT_PANELS.contains(&panel) {
                self.right_panel = panel.to_string();
            }
        }
        if let Some(page) = obj.get("last_page").and_then(Value::as_str) {
            if !page.is_empty() {
                self.last_page = page.to_string();
            }
        }
        if let Some(w) = obj.get("window_width").and_then(Value::as_i64) {
            if (360..=16384).contains(&w) {
                self.window_width = w as i32;
            }
        }
        if let Some(h) = obj.get("window_height").and_then(Value::as_i64) {
            if (300..=16384).contains(&h) {
                self.window_height = h as i32;
            }
        }
        if let Some(m) = obj.get("window_maximized").and_then(Value::as_bool) {
            self.window_maximized = m;
        }
        if let Some(extra) = obj.get("extra").and_then(Value::as_object) {
            self.extra = extra.clone();
        }
    }

    pub fn to_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert(
            "recent_searches".to_string(),
            Value::Array(
                self.recent_searches
                    .iter()
                    .map(|s| Value::String(s.clone()))
                    .collect(),
            ),
        );
        obj.insert(
            "search_scope".to_string(),
            Value::String(self.search_scope.clone()),
        );
        obj.insert(
            "right_panel".to_string(),
            Value::String(self.right_panel.clone()),
        );
        obj.insert(
            "last_page".to_string(),
            Value::String(self.last_page.clone()),
        );
        obj.insert("window_width".to_string(), Value::from(self.window_width));
        obj.insert(
            "window_height".to_string(),
            Value::from(self.window_height),
        );
        obj.insert(
            "window_maximized".to_string(),
            Value::Bool(self.window_maximized),
        );
        obj.insert("extra".to_string(), Value::Object(self.extra.clone()));
        let saved: Vec<Value> = self
            .saved_playlists
            .iter()
            .filter_map(|(_, hit)| serde_json::to_value(hit).ok())
            .collect();
        obj.insert("saved_playlists".to_string(), Value::Array(saved));
        Value::Object(obj)
    }

    pub fn save(&self) -> bool {
        let Some(dir) = self.path.parent() else {
            return false;
        };
        if let Err(e) = fs::create_dir_all(dir) {
            log(&format!("{} に保存できません: {e}", self.path.display()));
            return false;
        }
        let tmp = dir.join(format!(".state-{}.tmp", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp)?;
            let mut json = serde_json::to_string_pretty(&self.to_value())
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            json.push('\n');
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, &self.path)?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            log(&format!("{} に保存できません: {e}", self.path.display()));
            return false;
        }
        true
    }

    fn load_saved_playlists(&mut self, raw: &[Value]) {
        self.saved_playlists.clear();
        for hit in parse_playlist_hits_array(raw) {
            let Some(key) = public_playlist_key(&hit.provider, &hit.id) else {
                continue;
            };
            if !self.saved_playlists.iter().any(|(k, _)| k == &key) {
                self.saved_playlists.push((key, hit));
            }
        }
    }

    pub fn saved_playlists(&self) -> Vec<PlaylistInfo> {
        self.saved_playlists.iter().map(|(_, p)| p.clone()).collect()
    }

    pub fn is_playlist_saved(&self, provider: &str, identifier: &str) -> bool {
        let Some(key) = public_playlist_key(provider, identifier) else {
            return false;
        };
        self.saved_playlists.iter().any(|(k, _)| k == &key)
    }

    pub fn set_playlist_saved(&mut self, hit: PlaylistInfo, saved: bool) -> bool {
        let Some(key) = public_playlist_key(&hit.provider, &hit.id) else {
            return false;
        };
        let exists = self.saved_playlists.iter().any(|(k, _)| k == &key);
        if saved && exists {
            return true;
        }
        if !saved && !exists {
            return true;
        }
        let prev = self.saved_playlists.clone();
        if saved {
            self.saved_playlists.push((key, hit));
        } else {
            self.saved_playlists.retain(|(k, _)| k != &key);
        }
        if !self.save() {
            self.saved_playlists = prev;
            return false;
        }
        true
    }

    pub fn add_recent_search(&mut self, q: &str) {
        let normalized = q.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() {
            return;
        }
        let key = fold_text(&normalized);
        self.recent_searches.retain(|s| fold_text(s) != key);
        self.recent_searches.insert(0, normalized);
        self.recent_searches.truncate(MAX_RECENT_SEARCHES);
        self.save();
    }

    pub fn clear_recent_searches(&mut self) {
        self.recent_searches.clear();
        self.save();
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.extra.get(key)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.extra.insert(key.to_string(), value);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
