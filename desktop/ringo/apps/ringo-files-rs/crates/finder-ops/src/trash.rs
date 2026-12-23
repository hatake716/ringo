use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use chrono::Local;
use percent_encoding::{percent_decode, percent_encode, AsciiSet, NON_ALPHANUMERIC};

use crate::file_ops::{
    absolute_lexical, append_os_suffix, entry_exists, move_entry_safe, remove_entry_no_follow,
    split_stem_ext, unique_name_in,
};
use crate::{OpsError, TrashEntry, TrashedItem, UndoAction};

/// FreeDesktop Trash Spec 1.0 path encoding: keep RFC 3986 unreserved characters and `/`.
const TRASH_PATH_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(crate) fn encode_trash_path(path: &Path) -> String {
    percent_encode(path.as_os_str().as_bytes(), TRASH_PATH_ENCODE_SET).to_string()
}

pub(crate) fn decode_trash_path(encoded: &str) -> PathBuf {
    let bytes: Vec<u8> = percent_decode(encoded.as_bytes()).collect();
    PathBuf::from(OsString::from_vec(bytes))
}

pub(crate) fn format_trashinfo(original_path: &Path, deletion_date: &str) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode_trash_path(original_path),
        deletion_date
    )
}

fn parse_trashinfo(info_path: &Path, files_dir: &Path) -> Option<(PathBuf, String)> {
    let content = fs::read_to_string(info_path).ok()?;
    let mut in_header = false;
    let mut path_val: Option<PathBuf> = None;
    let mut date_val = String::new();

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_header = line.trim() == "[Trash Info]";
            continue;
        }
        if !in_header {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Path=") {
            let mut decoded = decode_trash_path(rest);
            if decoded.is_relative() {
                if let Some(top_dir) = files_dir.parent().and_then(|p| p.parent()) {
                    decoded = top_dir.join(decoded);
                }
            }
            path_val = Some(decoded);
        } else if let Some(rest) = line.strip_prefix("DeletionDate=") {
            date_val = rest.to_string();
        }
    }

    path_val.map(|p| (p, date_val))
}

fn is_valid_trashinfo_file(info_path: &Path) -> bool {
    fs::read_to_string(info_path)
        .map(|c| c.lines().any(|l| l.trim() == "[Trash Info]"))
        .unwrap_or(false)
}

fn claim_trash_slot(
    files_dir: &Path,
    info_dir: &Path,
    base_name: &std::ffi::OsStr,
    is_dir: bool,
    original_path: &Path,
    deletion_date: &str,
) -> Result<(String, PathBuf, PathBuf), OpsError> {
    let base_lossy = base_name.to_string_lossy();
    let base_utf8 = base_name.to_str();

    for attempt in 1u64.. {
        let candidate_os: OsString = if attempt == 1 {
            base_name.to_os_string()
        } else if let Some(s) = base_utf8 {
            let (stem, ext) = split_stem_ext(s, is_dir);
            OsString::from(format!("{stem}.{attempt}{ext}"))
        } else {
            append_os_suffix(base_name, &format!(".{attempt}"))
        };

        let files_target = files_dir.join(&candidate_os);
        let info_target = info_dir.join(append_os_suffix(&candidate_os, ".trashinfo"));

        if entry_exists(&files_target) {
            continue;
        }

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_target)
        {
            Ok(mut file) => {
                if entry_exists(&files_target) {
                    drop(file);
                    let _ = fs::remove_file(&info_target);
                    continue;
                }
                let body = format_trashinfo(original_path, deletion_date);
                if let Err(err) = file.write_all(body.as_bytes()).and_then(|_| file.flush()) {
                    drop(file);
                    let _ = fs::remove_file(&info_target);
                    return Err(OpsError::from(err));
                }
                let trashed_name = if attempt == 1 {
                    base_lossy.into_owned()
                } else {
                    candidate_os.to_string_lossy().into_owned()
                };
                return Ok((trashed_name, files_target, info_target));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(OpsError::from(err)),
        }
    }

    unreachable!()
}

pub(crate) fn move_to_trash_in_dirs(
    paths: &[PathBuf],
    files_dir: &Path,
    info_dir: &Path,
) -> Result<(Vec<TrashedItem>, UndoAction), OpsError> {
    if paths.is_empty() {
        return Ok((Vec::new(), UndoAction::Trashed(Vec::new())));
    }

    fs::create_dir_all(files_dir)?;
    fs::create_dir_all(info_dir)?;
    let abs_files_dir = absolute_lexical(files_dir)?;
    let abs_info_dir = absolute_lexical(info_dir)?;

    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        let meta = fs::symlink_metadata(path)?;
        let abs_original = absolute_lexical(path)?;
        if abs_original.starts_with(&abs_files_dir) || abs_original.starts_with(&abs_info_dir) {
            return Err(OpsError(format!(
                "Item is already inside Trash: {}",
                abs_original.display()
            )));
        }
        let base_name = abs_original
            .file_name()
            .ok_or_else(|| OpsError("Cannot trash root path".into()))?;
        let deletion_date = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();

        let (trashed_name, trash_files_path, trash_info_path) = claim_trash_slot(
            &abs_files_dir,
            &abs_info_dir,
            base_name,
            meta.file_type().is_dir(),
            &abs_original,
            &deletion_date,
        )?;

        if let Err(err) = move_entry_safe(&abs_original, &trash_files_path, None, None) {
            let _ = fs::remove_file(&trash_info_path);
            let _ = remove_entry_no_follow(&trash_files_path);
            return Err(err);
        }

        items.push(TrashedItem {
            original_path: abs_original,
            trashed_name,
            trash_files_path,
            trash_info_path,
        });
    }

    Ok((items.clone(), UndoAction::Trashed(items)))
}

pub(crate) fn list_trash_entries_in_dirs(
    files_dir: &Path,
    info_dir: &Path,
) -> Result<Vec<TrashEntry>, OpsError> {
    if !files_dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for dir_entry in fs::read_dir(files_dir)? {
        let dir_entry = dir_entry?;
        let trashed_path = dir_entry.path();
        let file_name = dir_entry.file_name();
        let info_path = info_dir.join(append_os_suffix(&file_name, ".trashinfo"));
        let Some((original_path, deletion_date)) = parse_trashinfo(&info_path, files_dir) else {
            continue;
        };
        entries.push(TrashEntry {
            trashed_path,
            info_path,
            original_path,
            deletion_date,
        });
    }
    entries.sort_by(|a, b| a.trashed_path.cmp(&b.trashed_path));
    Ok(entries)
}

pub(crate) fn restore_from_trash_in_dirs(
    trashed_paths: &[PathBuf],
    files_dir: &Path,
    info_dir: &Path,
) -> Result<Vec<PathBuf>, OpsError> {
    let mut restored = Vec::with_capacity(trashed_paths.len());
    for trashed_path in trashed_paths {
        let _ = fs::symlink_metadata(trashed_path)?;
        let abs_trashed = absolute_lexical(trashed_path)?;
        let file_name = abs_trashed
            .file_name()
            .ok_or_else(|| OpsError("Invalid trashed path".into()))?;
        let info_name = append_os_suffix(file_name, ".trashinfo");

        let candidate_info = info_dir.join(&info_name);
        let (info_path, base_files_dir) = if candidate_info.is_file() {
            (candidate_info, files_dir.to_path_buf())
        } else if let Some(parent_trash) = abs_trashed.parent().and_then(|p| p.parent()) {
            let sibling_info = parent_trash.join("info").join(&info_name);
            let sibling_files = abs_trashed.parent().unwrap_or(files_dir).to_path_buf();
            (sibling_info, sibling_files)
        } else {
            (candidate_info, files_dir.to_path_buf())
        };

        let (original_path, _) = parse_trashinfo(&info_path, &base_files_dir).ok_or_else(|| {
            OpsError(format!(
                "Cannot read .trashinfo for trashed item: {}",
                abs_trashed.display()
            ))
        })?;

        let orig_parent = original_path
            .parent()
            .ok_or_else(|| OpsError("Original path has no parent directory".into()))?;
        if !orig_parent.exists() {
            fs::create_dir_all(orig_parent)?;
        }

        let dest = if entry_exists(&original_path) {
            let orig_name = original_path
                .file_name()
                .ok_or_else(|| OpsError("Original path has no filename".into()))?
                .to_string_lossy();
            let is_dir = fs::symlink_metadata(&original_path)
                .map(|m| m.file_type().is_dir())
                .unwrap_or(false);
            unique_name_in(orig_parent, &orig_name, is_dir)
        } else {
            original_path
        };

        move_entry_safe(&abs_trashed, &dest, None, None)?;
        if let Err(err) = fs::remove_file(&info_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(OpsError::from(err));
            }
        }
        restored.push(dest);
    }
    Ok(restored)
}

pub(crate) fn delete_permanently_in_dirs(
    paths: &[PathBuf],
    files_dir: &Path,
    info_dir: &Path,
) -> Result<usize, OpsError> {
    let abs_files_dir = absolute_lexical(files_dir).ok();
    let mut deleted = 0usize;

    for path in paths {
        let abs_path = absolute_lexical(path)?;
        remove_entry_no_follow(&abs_path)?;
        deleted += 1;

        if let Some(name) = abs_path.file_name() {
            let info_name = append_os_suffix(name, ".trashinfo");
            if abs_files_dir
                .as_ref()
                .is_some_and(|fd| abs_path.parent() == Some(fd.as_path()))
            {
                let info_path = info_dir.join(&info_name);
                if let Err(err) = fs::remove_file(&info_path) {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        return Err(OpsError::from(err));
                    }
                }
            } else if abs_path
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|n| n == "files")
            {
                if let Some(trash_root) = abs_path.parent().and_then(|p| p.parent()) {
                    let sibling_info = trash_root.join("info").join(&info_name);
                    if sibling_info.is_file() && is_valid_trashinfo_file(&sibling_info) {
                        let _ = fs::remove_file(&sibling_info);
                    }
                }
            }
        }
    }

    Ok(deleted)
}

pub(crate) fn empty_trash_in_dirs(files_dir: &Path, info_dir: &Path) -> Result<usize, OpsError> {
    let mut count = 0usize;
    if files_dir.exists() {
        for entry in fs::read_dir(files_dir)? {
            let entry = entry?;
            remove_entry_no_follow(&entry.path())?;
            count += 1;
        }
    }
    if info_dir.exists() {
        for entry in fs::read_dir(info_dir)? {
            let entry = entry?;
            remove_entry_no_follow(&entry.path())?;
        }
    }
    Ok(count)
}

pub fn move_to_trash(paths: &[PathBuf]) -> Result<(Vec<TrashedItem>, UndoAction), OpsError> {
    move_to_trash_in_dirs(
        paths,
        &finder_model::user_trash_files_dir(),
        &finder_model::user_trash_info_dir(),
    )
}

pub fn list_trash_entries() -> Result<Vec<TrashEntry>, OpsError> {
    list_trash_entries_in_dirs(
        &finder_model::user_trash_files_dir(),
        &finder_model::user_trash_info_dir(),
    )
}

pub fn restore_from_trash(trashed_paths: &[PathBuf]) -> Result<Vec<PathBuf>, OpsError> {
    restore_from_trash_in_dirs(
        trashed_paths,
        &finder_model::user_trash_files_dir(),
        &finder_model::user_trash_info_dir(),
    )
}

pub fn delete_permanently(paths: &[PathBuf]) -> Result<usize, OpsError> {
    delete_permanently_in_dirs(
        paths,
        &finder_model::user_trash_files_dir(),
        &finder_model::user_trash_info_dir(),
    )
}

pub fn empty_trash() -> Result<usize, OpsError> {
    empty_trash_in_dirs(
        &finder_model::user_trash_files_dir(),
        &finder_model::user_trash_info_dir(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UndoStack;
    use tempfile::TempDir;

    #[test]
    fn isolated_trash_roundtrip_and_percent_encoding() {
        let workspace = TempDir::new().unwrap();
        let trash = TempDir::new().unwrap();
        let files_dir = trash.path().join("files");
        let info_dir = trash.path().join("info");

        let special = workspace.path().join("my file #1 (test)%.txt");
        fs::write(&special, b"trash payload").unwrap();

        let (trashed, undo_action) =
            move_to_trash_in_dirs(std::slice::from_ref(&special), &files_dir, &info_dir).unwrap();
        assert_eq!(trashed.len(), 1);
        assert!(!special.exists());
        assert!(trashed[0].trash_files_path.is_file());
        assert!(trashed[0].trash_info_path.is_file());

        let info_text = fs::read_to_string(&trashed[0].trash_info_path).unwrap();
        assert!(info_text.starts_with("[Trash Info]\nPath="));
        assert!(info_text.contains("%20"));
        assert!(info_text.contains("%23"));
        assert!(info_text.contains("%25"));
        assert!(info_text.contains("\nDeletionDate="));

        let listed = list_trash_entries_in_dirs(&files_dir, &info_dir).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original_path, special);

        // Create a collision at original path before restoring
        fs::write(&special, b"blocking file").unwrap();
        let restored = restore_from_trash_in_dirs(
            std::slice::from_ref(&trashed[0].trash_files_path),
            &files_dir,
            &info_dir,
        )
        .unwrap();
        assert_eq!(
            restored,
            vec![workspace.path().join("my file #1 (test)% 2.txt")]
        );
        assert_eq!(fs::read(&restored[0]).unwrap(), b"trash payload");
        assert!(!trashed[0].trash_info_path.exists());

        // Test UndoStack trash undo & redo on isolated trash
        fs::remove_file(&special).unwrap();
        let new_src = workspace.path().join("undo_me.txt");
        fs::write(&new_src, b"undoable").unwrap();
        let (_, act2) =
            move_to_trash_in_dirs(std::slice::from_ref(&new_src), &files_dir, &info_dir).unwrap();
        let mut stack = UndoStack::new();
        stack.push(act2);
        assert!(!new_src.exists());
        assert!(stack.undo().unwrap().is_some());
        assert!(new_src.exists());
        assert!(list_trash_entries_in_dirs(&files_dir, &info_dir)
            .unwrap()
            .is_empty());
        assert!(stack.redo().unwrap().is_some());
        assert!(!new_src.exists());
        assert_eq!(
            list_trash_entries_in_dirs(&files_dir, &info_dir)
                .unwrap()
                .len(),
            1
        );

        // Test delete_permanently removes both file and .trashinfo
        let remaining = list_trash_entries_in_dirs(&files_dir, &info_dir).unwrap();
        let removed_count =
            delete_permanently_in_dirs(&[remaining[0].trashed_path.clone()], &files_dir, &info_dir)
                .unwrap();
        assert_eq!(removed_count, 1);
        assert!(!remaining[0].info_path.exists());
        assert!(list_trash_entries_in_dirs(&files_dir, &info_dir)
            .unwrap()
            .is_empty());

        // Test empty_trash
        let f1 = workspace.path().join("e1.txt");
        let d1 = workspace.path().join("e_dir");
        fs::write(&f1, b"1").unwrap();
        fs::create_dir(&d1).unwrap();
        fs::write(d1.join("nested.txt"), b"2").unwrap();
        // Broken symlink trashing must not fail
        let broken = workspace.path().join("broken_link");
        std::os::unix::fs::symlink("/nonexistent_target_xyz", &broken).unwrap();

        move_to_trash_in_dirs(&[f1, d1, broken], &files_dir, &info_dir).unwrap();
        let emptied = empty_trash_in_dirs(&files_dir, &info_dir).unwrap();
        assert_eq!(emptied, 3);
        assert!(list_trash_entries_in_dirs(&files_dir, &info_dir)
            .unwrap()
            .is_empty());
        let _ = undo_action;
    }
}
