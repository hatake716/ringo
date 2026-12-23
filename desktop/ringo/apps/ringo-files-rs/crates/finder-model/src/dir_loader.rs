use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::atomic::xdg_data_home;
use crate::entry::{detect_mime_icon_kind, sort_entries, FileEntry, FileKind, SortOptions};
use crate::places::uri_to_local_path;
use crate::tags::TagManager;
use crate::ModelError;

/// Stats `path` using `symlink_metadata` followed by `metadata` for symlinks so
/// broken symlinks still succeed and appear in directory listings.
pub fn stat_entry(path: &Path, tags: &mut TagManager) -> Result<FileEntry, ModelError> {
    let sym_meta = fs::symlink_metadata(path)?;
    let is_symlink = sym_meta.file_type().is_symlink();
    let symlink_target = if is_symlink {
        fs::read_link(path).ok()
    } else {
        None
    };

    let target_meta = if is_symlink {
        fs::metadata(path).ok()
    } else {
        None
    };
    let broken_symlink = is_symlink && target_meta.is_none();
    let effective = target_meta.as_ref().unwrap_or(&sym_meta);

    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());

    let is_dir = effective.is_dir();
    let kind = if is_symlink {
        FileKind::Symlink
    } else if is_dir {
        FileKind::Directory
    } else if effective.is_file() {
        FileKind::Regular
    } else {
        FileKind::Other
    };

    let is_hidden = !name.is_empty() && (name.starts_with('.') || name.ends_with('~'));
    let is_executable = !is_dir && effective.is_file() && (effective.permissions().mode() & 0o111) != 0;
    let is_writable = if broken_symlink {
        !sym_meta.permissions().readonly()
    } else {
        check_path_writable(path).unwrap_or_else(|| !effective.permissions().readonly())
    };

    let size = if is_dir { 0 } else { effective.len() };
    let modified_secs = effective.mtime();
    let accessed_secs = effective.atime();
    let created_secs = effective
        .created()
        .ok()
        .and_then(system_time_to_secs)
        .unwrap_or(0);

    let (mime_type, icon_name, kind_label) = detect_mime_icon_kind(
        path,
        &name,
        is_dir,
        is_symlink,
        broken_symlink,
        is_executable,
    );

    let entry_tags = tags.tags_for(path);

    Ok(FileEntry {
        name,
        path: path.to_path_buf(),
        kind,
        is_dir,
        is_symlink,
        is_hidden,
        is_executable,
        is_writable,
        size,
        modified_secs,
        created_secs,
        accessed_secs,
        mime_type,
        kind_label,
        icon_name,
        tags: entry_tags,
        children_count: None,
        symlink_target,
    })
}

/// Lists and sorts `path`, supporting virtual `"recents:"` and `"tag:<name>"` locations.
pub fn list_directory(
    path: &Path,
    sort: &SortOptions,
    tags: &mut TagManager,
) -> Result<Vec<FileEntry>, ModelError> {
    if let Some(raw) = path.to_str() {
        if raw == "recents:" {
            let mut entries = list_recent_files(200, tags);
            if !sort.show_hidden {
                entries.retain(|e| !e.is_hidden);
            }
            sort_entries(&mut entries, sort);
            return Ok(entries);
        }
        if let Some(tag_name) = raw.strip_prefix("tag:") {
            let paths = tags.files_with_tag(tag_name);
            let mut entries = Vec::new();
            for p in paths {
                if let Ok(entry) = stat_entry(&p, tags) {
                    if sort.show_hidden || !entry.is_hidden {
                        entries.push(entry);
                    }
                }
            }
            sort_entries(&mut entries, sort);
            return Ok(entries);
        }
    }

    let read_dir = fs::read_dir(path)?;
    let mut entries = Vec::new();
    for item in read_dir {
        let Ok(de) = item else {
            continue;
        };
        let fname = de.file_name();
        let name_lossy = fname.to_string_lossy();
        let is_hidden =
            !name_lossy.is_empty() && (name_lossy.starts_with('.') || name_lossy.ends_with('~'));
        if !sort.show_hidden && is_hidden {
            continue;
        }
        if let Ok(entry) = stat_entry(&de.path(), tags) {
            entries.push(entry);
        }
    }

    sort_entries(&mut entries, sort);
    Ok(entries)
}

/// Reads `~/.local/share/recently-used.xbel` (respecting `$XDG_DATA_HOME`) and returns
/// up to `limit` most recent existing non-directory entries.
pub fn list_recent_files(limit: usize, tags: &mut TagManager) -> Vec<FileEntry> {
    let xbel_path = xdg_data_home().join("recently-used.xbel");
    list_recent_files_from(&xbel_path, limit, tags)
}

pub(crate) fn list_recent_files_from(
    xbel_path: &Path,
    limit: usize,
    tags: &mut TagManager,
) -> Vec<FileEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(xml) = fs::read_to_string(xbel_path) else {
        return Vec::new();
    };

    let mut found: Vec<(String, PathBuf)> = Vec::new();
    let mut rest = xml.as_str();
    while let Some(pos) = rest.find("<bookmark ") {
        let after_start = &rest[pos..];
        let Some(end) = after_start.find('>') else {
            break;
        };
        let tag = &after_start[..end];
        rest = &after_start[end + 1..];

        let Some(raw_href) = extract_xml_attr(tag, "href") else {
            continue;
        };
        let href = unescape_xml_entities(raw_href);
        if !href.starts_with("file://") {
            continue;
        }
        let Some(local_path) = uri_to_local_path(&href) else {
            continue;
        };
        let when = extract_xml_attr(tag, "modified")
            .or_else(|| extract_xml_attr(tag, "visited"))
            .or_else(|| extract_xml_attr(tag, "added"))
            .unwrap_or("")
            .to_string();
        found.push((when, local_path));
    }

    found.sort_by(|a, b| b.0.cmp(&a.0));

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (_when, path) in found {
        if out.len() >= limit {
            break;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        if let Ok(entry) = stat_entry(&path, tags) {
            if !entry.is_dir {
                out.push(entry);
            }
        }
    }
    out
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let double_pat = format!("{name}=\"");
    if let Some(pos) = tag.find(&double_pat) {
        let after = &tag[pos + double_pat.len()..];
        if let Some(end) = after.find('"') {
            return Some(&after[..end]);
        }
    }
    let single_pat = format!("{name}='");
    if let Some(pos) = tag.find(&single_pat) {
        let after = &tag[pos + single_pat.len()..];
        if let Some(end) = after.find('\'') {
            return Some(&after[..end]);
        }
    }
    None
}

fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn check_path_writable(path: &Path) -> Option<bool> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let rc = unsafe { libc::access(c_path.as_ptr(), libc::W_OK) };
    Some(rc == 0)
}

fn system_time_to_secs(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_secs()).ok(),
        Err(err) => {
            let secs = err.duration().as_secs();
            i64::try_from(secs).ok().map(|s| -s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn list_directory_keeps_broken_symlinks_and_respects_hidden_flag() {
        let dir = TempDir::new().unwrap();
        let tags_path = dir.path().join("tags.json");
        let mut tags = TagManager::with_config_path(tags_path);

        fs::write(dir.path().join("photo.png"), b"png").unwrap();
        fs::write(dir.path().join(".secret"), b"hidden").unwrap();
        fs::write(dir.path().join("backup~"), b"tilde").unwrap();
        fs::create_dir(dir.path().join("Docs")).unwrap();
        symlink("/definitely/missing/target", dir.path().join("broken_link")).unwrap();
        symlink(dir.path().join("Docs"), dir.path().join("docs_link")).unwrap();

        let visible = list_directory(dir.path(), &SortOptions::default(), &mut tags).unwrap();
        let names: Vec<&str> = visible.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Docs", "docs_link", "broken_link", "photo.png"]);

        let broken = visible
            .iter()
            .find(|e| e.name == "broken_link")
            .expect("broken symlink should remain visible");
        assert!(broken.is_symlink);
        assert!(!broken.is_dir);
        assert_eq!(broken.kind, FileKind::Symlink);
        assert_eq!(
            broken.symlink_target.as_deref(),
            Some(Path::new("/definitely/missing/target"))
        );

        let docs_link = visible
            .iter()
            .find(|e| e.name == "docs_link")
            .expect("dir symlink should be present");
        assert!(docs_link.is_symlink);
        assert!(docs_link.is_dir);
        assert_eq!(docs_link.formatted_size(), "--");

        let photo = visible
            .iter()
            .find(|e| e.name == "photo.png")
            .expect("photo.png should be present");
        assert_eq!(photo.mime_type, "image/png");
        assert_eq!(photo.icon_name, "image-x-generic");
        assert_eq!(photo.extension(), Some("png"));
        assert_eq!(photo.stem(), "photo");

        let with_hidden = SortOptions {
            show_hidden: true,
            ..SortOptions::default()
        };
        let all = list_directory(dir.path(), &with_hidden, &mut tags).unwrap();
        assert!(all.iter().any(|e| e.name == ".secret" && e.is_hidden));
        assert!(all.iter().any(|e| e.name == "backup~" && e.is_hidden));
    }

    #[test]
    fn list_recent_files_from_parses_xbel_in_descending_time_order() {
        let dir = TempDir::new().unwrap();
        let mut tags = TagManager::with_config_path(dir.path().join("tags.json"));
        let older = dir.path().join("old.txt");
        let newer = dir.path().join("new & cool.md");
        let folder = dir.path().join("folder");
        fs::write(&older, b"old").unwrap();
        fs::write(&newer, b"new").unwrap();
        fs::create_dir(&folder).unwrap();

        let xbel = dir.path().join("recently-used.xbel");
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file://{}/old.txt" modified="2026-10-01T10:00:00Z"/>
  <bookmark href="file://{}/folder" modified="2026-12-08T12:00:00Z"/>
  <bookmark href="file://{}/new%20%26%20cool.md" modified="2026-12-08T11:00:00Z"/>
  <bookmark href="file:///nonexistent/gone.txt" modified="2026-12-08T15:00:00Z"/>
  <bookmark href="sftp://host/remote.txt" modified="2026-12-08T16:00:00Z"/>
</xbel>
"#,
            dir.path().display(),
            dir.path().display(),
            dir.path().display()
        );
        fs::write(&xbel, content).unwrap();

        let recents = list_recent_files_from(&xbel, 10, &mut tags);
        let names: Vec<&str> = recents.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["new & cool.md", "old.txt"]);
    }

    #[test]
    fn list_directory_supports_virtual_tag_view() {
        let dir = TempDir::new().unwrap();
        let mut tags = TagManager::with_config_path(dir.path().join("tags.json"));
        let existing = dir.path().join("tagged.txt");
        let missing = dir.path().join("vanished.txt");
        fs::write(&existing, b"data").unwrap();
        tags.add_tag(&existing, "Red");
        tags.add_tag(&missing, "Red");

        let entries = list_directory(Path::new("tag:Red"), &SortOptions::default(), &mut tags).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, existing);
        assert_eq!(entries[0].tags, vec!["Red".to_string()]);
    }
}
