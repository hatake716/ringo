use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::atomic::{write_file_atomic, xdg_config_home};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagDef {
    pub name: &'static str,
    pub color_hex: &'static str,
}

pub const DEFAULT_TAGS: &[TagDef] = &[
    TagDef { name: "Red", color_hex: "#FF3B30" },
    TagDef { name: "Orange", color_hex: "#FF9500" },
    TagDef { name: "Yellow", color_hex: "#FFCC00" },
    TagDef { name: "Green", color_hex: "#34C759" },
    TagDef { name: "Blue", color_hex: "#007AFF" },
    TagDef { name: "Purple", color_hex: "#AF52DE" },
    TagDef { name: "Gray", color_hex: "#8E8E93" },
];

const XDG_TAGS_XATTR: &[u8] = b"user.xdg.tags\0";

#[derive(Debug, Clone)]
pub struct TagManager {
    config_path: PathBuf,
    file_tags: HashMap<PathBuf, BTreeSet<String>>,
}

impl Default for TagManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TagManager {
    pub fn default_config_path() -> PathBuf {
        xdg_config_home().join("files-rs/tags.json")
    }

    pub fn legacy_config_path() -> PathBuf {
        xdg_config_home().join("mayonnaise/finder/tags.json")
    }

    pub fn new() -> Self {
        let config_path = Self::default_config_path();
        let legacy_path = Self::legacy_config_path();
        if !config_path.exists() && legacy_path.exists() {
            let mut mgr = Self {
                config_path: legacy_path,
                file_tags: HashMap::new(),
            };
            mgr.load();
            mgr.config_path = config_path;
            mgr.save();
            return mgr;
        }
        let mut mgr = Self {
            config_path,
            file_tags: HashMap::new(),
        };
        mgr.load();
        mgr
    }

    pub fn with_config_path(path: PathBuf) -> Self {
        let mut mgr = Self {
            config_path: path,
            file_tags: HashMap::new(),
        };
        mgr.load();
        mgr
    }

    pub fn all_tag_defs(&self) -> &'static [TagDef] {
        DEFAULT_TAGS
    }

    pub fn color_for_tag(&self, tag: &str) -> &'static str {
        DEFAULT_TAGS
            .iter()
            .find(|t| t.name == tag)
            .map(|t| t.color_hex)
            .unwrap_or("#8E8E93")
    }

    pub fn tags_for(&mut self, path: &Path) -> Vec<String> {
        let xattr_tags = read_xdg_tags_xattr(path);
        if !xattr_tags.is_empty() {
            let entry = self.file_tags.entry(path.to_path_buf()).or_default();
            let mut changed = false;
            for tag in xattr_tags {
                if entry.insert(tag) {
                    changed = true;
                }
            }
            if changed {
                self.save();
            }
        }
        self.file_tags
            .get(path)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn has_tag(&self, path: &Path, tag: &str) -> bool {
        self.file_tags
            .get(path)
            .map(|s| s.contains(tag))
            .unwrap_or(false)
    }

    pub fn add_tag(&mut self, path: &Path, tag: &str) {
        let clean = tag.trim();
        if clean.is_empty() {
            return;
        }
        let set = self.file_tags.entry(path.to_path_buf()).or_default();
        if set.insert(clean.to_string()) {
            write_xdg_tags_xattr(path, set);
            self.save();
        }
    }

    pub fn remove_tag(&mut self, path: &Path, tag: &str) {
        let mut should_save = false;
        let mut remove_key = false;
        if let Some(set) = self.file_tags.get_mut(path) {
            if set.remove(tag) {
                should_save = true;
                if set.is_empty() {
                    remove_key = true;
                    remove_xdg_tags_xattr(path);
                } else {
                    write_xdg_tags_xattr(path, set);
                }
            }
        }
        if remove_key {
            self.file_tags.remove(path);
        }
        if should_save {
            self.save();
        }
    }

    pub fn toggle_tag(&mut self, path: &Path, tag: &str) {
        if self.has_tag(path, tag) {
            self.remove_tag(path, tag);
        } else {
            self.add_tag(path, tag);
        }
    }

    pub fn clear_tags(&mut self, path: &Path) {
        if self.file_tags.remove(path).is_some() {
            self.save();
        }
        remove_xdg_tags_xattr(path);
    }

    pub fn files_with_tag(&self, tag: &str) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .file_tags
            .iter()
            .filter_map(|(p, s)| if s.contains(tag) { Some(p.clone()) } else { None })
            .collect();
        out.sort();
        out
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn load(&mut self) {
        self.file_tags.clear();
        let Ok(content) = fs::read_to_string(&self.config_path) else {
            return;
        };

        if let Ok(parsed) = serde_json::from_str::<HashMap<PathBuf, BTreeSet<String>>>(&content) {
            for (path, tags) in parsed {
                let cleaned: BTreeSet<String> = tags
                    .into_iter()
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
                if !cleaned.is_empty() {
                    self.file_tags.insert(path, cleaned);
                }
            }
            return;
        }

        // Fallback parser compatible with C++ finder's hand-formatted JSON lines.
        parse_legacy_tags_lines(&content, &mut self.file_tags);
    }

    pub fn save(&self) {
        let non_empty: BTreeMap<&Path, &BTreeSet<String>> = self
            .file_tags
            .iter()
            .filter(|(_, tags)| !tags.is_empty())
            .map(|(p, tags)| (p.as_path(), tags))
            .collect();
        if let Ok(json) = serde_json::to_string_pretty(&non_empty) {
            let mut body = json;
            body.push('\n');
            let _ = write_file_atomic(&self.config_path, body.as_bytes());
        }
    }
}

fn parse_legacy_tags_lines(content: &str, out: &mut HashMap<PathBuf, BTreeSet<String>>) {
    for line in content.lines() {
        let Some(colon) = line.find("\": [") else {
            continue;
        };
        let Some(q1) = line[..colon].find('"') else {
            continue;
        };
        let path_str = &line[q1 + 1..colon];
        if path_str.is_empty() {
            continue;
        }
        let mut rest = &line[colon + 4..];
        let entry = out.entry(PathBuf::from(path_str)).or_default();
        while let Some(tq1) = rest.find('"') {
            let after = &rest[tq1 + 1..];
            let Some(tq2) = after.find('"') else {
                break;
            };
            let tag = after[..tq2].trim();
            if !tag.is_empty() {
                entry.insert(tag.to_string());
            }
            rest = &after[tq2 + 1..];
        }
    }
}

fn read_xdg_tags_xattr(path: &Path) -> Vec<String> {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return Vec::new();
    };
    let size = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            XDG_TAGS_XATTR.as_ptr() as *const libc::c_char,
            std::ptr::null_mut(),
            0,
        )
    };
    if size <= 0 || size > 64 * 1024 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    let read = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            XDG_TAGS_XATTR.as_ptr() as *const libc::c_char,
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len(),
        )
    };
    if read <= 0 {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&buf[..read as usize]);
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn write_xdg_tags_xattr(path: &Path, tags: &BTreeSet<String>) {
    if tags.is_empty() {
        remove_xdg_tags_xattr(path);
        return;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let joined: Vec<&str> = tags.iter().map(String::as_str).collect();
    let val = joined.join(",");
    unsafe {
        let _ = libc::setxattr(
            c_path.as_ptr(),
            XDG_TAGS_XATTR.as_ptr() as *const libc::c_char,
            val.as_ptr() as *const libc::c_void,
            val.len(),
            0,
        );
    }
}

fn remove_xdg_tags_xattr(path: &Path) {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    unsafe {
        let _ = libc::removexattr(
            c_path.as_ptr(),
            XDG_TAGS_XATTR.as_ptr() as *const libc::c_char,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn tag_json_round_trip_and_toggle() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("tags.json");
        let file_a = dir.path().join("note.txt");
        fs::write(&file_a, b"hello").unwrap();

        let mut mgr = TagManager::with_config_path(cfg.clone());
        mgr.add_tag(&file_a, "Red");
        mgr.add_tag(&file_a, "Blue");
        assert!(mgr.has_tag(&file_a, "Red"));
        assert!(mgr.has_tag(&file_a, "Blue"));

        let mut reloaded = TagManager::with_config_path(cfg.clone());
        assert_eq!(
            reloaded.tags_for(&file_a),
            vec!["Blue".to_string(), "Red".to_string()]
        );
        assert_eq!(reloaded.files_with_tag("Red"), vec![file_a.clone()]);

        reloaded.toggle_tag(&file_a, "Red");
        assert!(!reloaded.has_tag(&file_a, "Red"));
        assert!(reloaded.has_tag(&file_a, "Blue"));

        let reloaded2 = TagManager::with_config_path(cfg);
        assert!(!reloaded2.has_tag(&file_a, "Red"));
        assert!(reloaded2.has_tag(&file_a, "Blue"));
    }

    #[test]
    fn tag_manager_handles_nonexistent_paths_without_crashing() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("tags.json");
        let ghost = dir.path().join("does_not_exist");

        let mut mgr = TagManager::with_config_path(cfg);
        mgr.add_tag(&ghost, "Green");
        assert_eq!(mgr.tags_for(&ghost), vec!["Green".to_string()]);
        mgr.remove_tag(&ghost, "Green");
        assert!(mgr.tags_for(&ghost).is_empty());
    }

    #[test]
    fn legacy_cpp_tags_format_parses_cleanly() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("tags.json");
        fs::write(
            &cfg,
            "{\n  \"/tmp/a\\z.txt\": [\"Red\", \"Yellow\"]\n}\n",
        )
        .unwrap();
        let mgr = TagManager::with_config_path(cfg);
        assert!(mgr.has_tag(Path::new("/tmp/a\\z.txt"), "Red"));
        assert!(mgr.has_tag(Path::new("/tmp/a\\z.txt"), "Yellow"));
    }
}
