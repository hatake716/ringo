use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::UNIX_EPOCH;

use finder_model::{FileEntry, FileKind, TagManager};

use crate::SearchQuery;

const MAX_SEARCH_DEPTH: usize = 32;
const MAX_CONTENT_BYTES: u64 = 16 * 1024 * 1024;
const SNIFF_BYTES: usize = 4096;

fn is_pseudo_fs_dir(path: &Path) -> bool {
    matches!(
        path.to_str(),
        Some("/proc") | Some("/sys") | Some("/dev") | Some("/run")
    )
}

fn file_contains_query(path: &Path, needle_lower: &str, cancel: &std::sync::atomic::AtomicBool) -> bool {
    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_CONTENT_BYTES {
        return false;
    }

    let Ok(mut file) = File::open(path) else {
        return false;
    };

    let mut head = [0u8; SNIFF_BYTES];
    let Ok(head_len) = file.read(&mut head) else {
        return false;
    };
    if head_len == 0 || head[..head_len].contains(&0) {
        return false;
    }

    let mut buf = Vec::with_capacity(meta.len() as usize);
    buf.extend_from_slice(&head[..head_len]);
    if head_len == head.len() {
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            match file.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if chunk[..n].contains(&0) {
                        return false;
                    }
                    if buf.len() + n > MAX_CONTENT_BYTES as usize {
                        return false;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(_) => return false,
            }
        }
    }

    let Ok(text) = std::str::from_utf8(&buf) else {
        return false;
    };
    text.to_lowercase().contains(needle_lower)
}

fn fallback_stat_entry(path: &Path) -> Option<FileEntry> {
    let sym_meta = fs::symlink_metadata(path).ok()?;
    let is_symlink = sym_meta.file_type().is_symlink();
    let target_meta = if is_symlink {
        fs::metadata(path).ok()
    } else {
        None
    };
    let effective = target_meta.as_ref().unwrap_or(&sym_meta);

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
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
    let is_hidden = name.starts_with('.');
    let is_executable = !is_dir && (effective.permissions().mode() & 0o111 != 0);
    let is_writable = !effective.permissions().readonly();
    let size = if is_dir { 0 } else { effective.len() };
    let modified_secs = effective
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(|| effective.mtime());
    let created_secs = effective
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let accessed_secs = effective
        .accessed()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(|| effective.atime());
    let symlink_target = if is_symlink {
        fs::read_link(path).ok()
    } else {
        None
    };

    Some(FileEntry {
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
        mime_type: if is_dir {
            "inode/directory".to_string()
        } else {
            "application/octet-stream".to_string()
        },
        kind_label: if is_dir {
            "Folder".to_string()
        } else {
            "Document".to_string()
        },
        icon_name: if is_dir {
            "folder".to_string()
        } else {
            "text-x-generic".to_string()
        },
        tags: Vec::new(),
        children_count: None,
        symlink_target,
    })
}

fn build_file_entry(path: &Path, tags: &mut TagManager) -> Option<FileEntry> {
    match finder_model::stat_entry(path, tags) {
        Ok(entry) => Some(entry),
        Err(err) if err.0 == "unimplemented" => fallback_stat_entry(path),
        Err(_) => None,
    }
}

pub fn search_files(query: &SearchQuery) -> Vec<FileEntry> {
    if query.cancel.load(Ordering::Relaxed)
        || query.query.is_empty()
        || query.max_results == 0
        || !query.root.is_dir()
    {
        return Vec::new();
    }

    let needle_lower = query.query.to_lowercase();
    let mut results = Vec::new();
    let mut tags = TagManager::new();
    let mut queue = VecDeque::new();
    queue.push_back((query.root.clone(), 0usize));

    while let Some((dir, depth)) = queue.pop_front() {
        if query.cancel.load(Ordering::Relaxed) || results.len() >= query.max_results {
            break;
        }
        if is_pseudo_fs_dir(&dir) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };

        let mut children: Vec<_> = rd.flatten().collect();
        children.sort_by_key(|e| e.file_name());

        for entry in children {
            if query.cancel.load(Ordering::Relaxed) || results.len() >= query.max_results {
                break;
            }
            let file_name = entry.file_name();
            let name_lossy = file_name.to_string_lossy();
            let is_hidden = name_lossy.starts_with('.');
            if is_hidden && !query.include_hidden {
                continue;
            }

            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };

            if ft.is_dir() && query.recursive && depth < MAX_SEARCH_DEPTH && !is_pseudo_fs_dir(&path)
            {
                queue.push_back((path.clone(), depth + 1));
            }

            let name_match = name_lossy.to_lowercase().contains(&needle_lower);
            let content_match = if !name_match && query.search_contents && ft.is_file() {
                file_contains_query(&path, &needle_lower, &query.cancel)
            } else {
                false
            };

            if name_match || content_match {
                if let Some(item) = build_file_entry(&path, &mut tags) {
                    results.push(item);
                }
            }
        }
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[test]
    fn search_filename_hidden_content_binary_skip_and_cancel() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("sub/.secret_dir")).unwrap();
        fs::write(dir.path().join("Report_2026.txt"), b"ordinary text").unwrap();
        fs::write(dir.path().join("sub/notes.md"), b"Contains MagicPhrase inside").unwrap();
        fs::write(dir.path().join(".hidden_report.txt"), b"MagicPhrase").unwrap();
        fs::write(
            dir.path().join("sub/.secret_dir/inside.txt"),
            b"MagicPhrase",
        )
        .unwrap();
        // Binary file containing NUL bytes and invalid UTF-8 should be skipped cleanly
        fs::write(
            dir.path().join("sub/binary.dat"),
            b"\x00\xff\xfeMagicPhrase\x00",
        )
        .unwrap();

        // Filename search (hidden excluded)
        let q_name = SearchQuery {
            root: dir.path().to_path_buf(),
            query: "report".to_string(),
            search_contents: false,
            recursive: true,
            include_hidden: false,
            max_results: 100,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let res = search_files(&q_name);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "Report_2026.txt");

        // Include hidden
        let q_hidden = SearchQuery {
            include_hidden: true,
            ..q_name.clone()
        };
        let res_hidden = search_files(&q_hidden);
        assert_eq!(res_hidden.len(), 2);

        // Content search (skips binary, finds notes.md, honors max_results)
        let q_content = SearchQuery {
            root: dir.path().to_path_buf(),
            query: "magicphrase".to_string(),
            search_contents: true,
            recursive: true,
            include_hidden: false,
            max_results: 100,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let res_content = search_files(&q_content);
        assert_eq!(res_content.len(), 1);
        assert_eq!(res_content[0].name, "notes.md");

        // Non-recursive skips sub/notes.md
        let q_shallow = SearchQuery {
            recursive: false,
            ..q_content.clone()
        };
        assert!(search_files(&q_shallow).is_empty());

        // Pre-cancelled query returns immediately with empty results
        let cancelled = Arc::new(AtomicBool::new(true));
        let q_cancel = SearchQuery {
            cancel: cancelled,
            include_hidden: true,
            ..q_content.clone()
        };
        assert!(search_files(&q_cancel).is_empty());

        // max_results cap is respected
        let q_capped = SearchQuery {
            query: "magicphrase".to_string(),
            include_hidden: true,
            max_results: 1,
            ..q_content
        };
        assert_eq!(search_files(&q_capped).len(), 1);
    }
}
