use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::{ConflictResolution, FileOpKind, OpProgress, OpsError, UndoAction};

const COPY_BUF_SIZE: usize = 256 * 1024;
static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Validates a single path component name (non-empty, not `.` or `..`, no `/` or NUL).
pub(crate) fn validate_entry_name(name: &str) -> Result<(), OpsError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\0')
    {
        return Err(OpsError(
            "Name cannot be empty, '.', '..', or contain '/' or null bytes.".to_string(),
        ));
    }
    Ok(())
}

/// Normalizes a path to an absolute lexical path without following symlinks on the target.
pub(crate) fn absolute_lexical(path: &Path) -> Result<PathBuf, OpsError> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(c) => out.push(c),
        }
    }
    Ok(out)
}

/// Splits a filename into `(stem, ext_with_dot)`, preserving leading-dot dotfiles and folder names.
pub(crate) fn split_stem_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    }
}

/// Returns true when `path` exists as any entry (including broken symlinks).
pub(crate) fn entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Generates a macOS-style duplicate name: `stem copy.ext`, `stem copy 2.ext`, ...
pub(crate) fn duplicate_name_in(dir: &Path, base_name: &str, is_dir: bool) -> PathBuf {
    let (stem, ext) = split_stem_ext(base_name, is_dir);
    let first = dir.join(format!("{stem} copy{ext}"));
    if !entry_exists(&first) {
        return first;
    }
    for n in 2u64.. {
        let candidate = dir.join(format!("{stem} copy {n}{ext}"));
        if !entry_exists(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// Returns a collision-free name in `dir`: `base_name`, `stem 2.ext`, `stem 3.ext`, ...
pub(crate) fn unique_name_in(dir: &Path, base_name: &str, is_dir: bool) -> PathBuf {
    let direct = dir.join(base_name);
    if !entry_exists(&direct) {
        return direct;
    }
    let (stem, ext) = split_stem_ext(base_name, is_dir);
    for n in 2u64.. {
        let candidate = dir.join(format!("{stem} {n}{ext}"));
        if !entry_exists(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// Creates a unique sibling temporary path inside `dir` for atomic staging/backups.
pub(crate) fn unique_temp_sibling(dir: &Path, prefix: &str) -> PathBuf {
    let pid = std::process::id();
    loop {
        let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".finder-{prefix}-{pid}-{seq}"));
        if !entry_exists(&candidate) {
            return candidate;
        }
    }
}

fn path_to_cstring(path: &Path) -> std::io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL byte"))
}

/// Atomically renames `src` to `dst` without overwriting an existing destination.
pub(crate) fn rename_noreplace(src: &Path, dst: &Path) -> std::io::Result<()> {
    let c_src = path_to_cstring(src)?;
    let c_dst = path_to_cstring(dst)?;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            c_src.as_ptr(),
            libc::AT_FDCWD,
            c_dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if matches!(
        err.raw_os_error(),
        Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
    ) {
        if entry_exists(dst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        return fs::rename(src, dst);
    }
    Err(err)
}

fn set_times_no_follow(path: &Path, meta: &Metadata) {
    let Ok(c_path) = path_to_cstring(path) else {
        return;
    };
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        );
    }
}

/// Removes a file, symlink, or directory tree without following symlinks.
pub(crate) fn remove_entry_no_follow(path: &Path) -> Result<(), OpsError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Recursively copies `src` to `dst` without following symlinks, preserving permissions and mtime.
pub(crate) fn copy_entry_recursive(
    src: &Path,
    dst: &Path,
    progress: Option<&mut OpProgress>,
    progress_cb: Option<&dyn Fn(&OpProgress)>,
) -> Result<(), OpsError> {
    // Reborrow helper so recursion can update the caller's OpProgress cleanly.
    copy_entry_inner(src, dst, progress, progress_cb)
}

fn copy_entry_inner(
    src: &Path,
    dst: &Path,
    mut progress: Option<&mut OpProgress>,
    progress_cb: Option<&dyn Fn(&OpProgress)>,
) -> Result<(), OpsError> {
    let meta = fs::symlink_metadata(src)?;
    let ft = meta.file_type();

    if ft.is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(&target, dst)?;
        set_times_no_follow(dst, &meta);
        if let Some(p) = progress.as_deref_mut() {
            p.completed_files += 1;
            p.current_item = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some(cb) = progress_cb {
                cb(p);
            }
        }
        return Ok(());
    }

    if ft.is_dir() {
        fs::create_dir(dst)?;
        let mut children = Vec::new();
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            children.push(entry.file_name());
        }
        children.sort();
        for child_name in children {
            let child_src = src.join(&child_name);
            let child_dst = dst.join(&child_name);
            copy_entry_inner(&child_src, &child_dst, progress.as_deref_mut(), progress_cb)?;
        }
        fs::set_permissions(dst, meta.permissions())?;
        set_times_no_follow(dst, &meta);
        if let Some(p) = progress.as_deref_mut() {
            p.completed_files += 1;
            p.current_item = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some(cb) = progress_cb {
                cb(p);
            }
        }
        return Ok(());
    }

    if ft.is_file() {
        let mut reader = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(src)?;
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dst)?;

        let item_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut buf = vec![0u8; COPY_BUF_SIZE];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            if let Some(p) = progress.as_deref_mut() {
                p.completed_bytes += n as u64;
                p.current_item.clone_from(&item_name);
                if let Some(cb) = progress_cb {
                    cb(p);
                }
            }
        }
        writer.flush()?;
        fs::set_permissions(dst, meta.permissions())?;
        set_times_no_follow(dst, &meta);
        if let Some(p) = progress.as_deref_mut() {
            p.completed_files += 1;
            p.current_item = item_name;
            if let Some(cb) = progress_cb {
                cb(p);
            }
        }
        return Ok(());
    }

    Err(OpsError(format!(
        "Cannot copy special file (device, FIFO, or socket): {}",
        src.display()
    )))
}

/// Moves `src` to non-existent `dst`, handling `EXDEV` via sibling staging copy + remove.
pub(crate) fn move_entry_safe(
    src: &Path,
    dst: &Path,
    mut progress: Option<&mut OpProgress>,
    progress_cb: Option<&dyn Fn(&OpProgress)>,
) -> Result<(), OpsError> {
    if !entry_exists(src) {
        return Err(OpsError(format!("Source does not exist: {}", src.display())));
    }
    match rename_noreplace(src, dst) {
        Ok(()) => {
            if let Some(p) = progress.as_deref_mut() {
                let (bytes, files) = compute_total_size(std::slice::from_ref(&dst.to_path_buf()), &AtomicBool::new(false));
                p.completed_bytes += bytes;
                p.completed_files += files;
                p.current_item = dst
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if let Some(cb) = progress_cb {
                    cb(p);
                }
            }
            Ok(())
        }
        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
            let dst_parent = dst
                .parent()
                .ok_or_else(|| OpsError("Destination has no parent directory".into()))?;
            let staged = unique_temp_sibling(dst_parent, "move");
            if let Err(e) = copy_entry_recursive(src, &staged, progress, progress_cb) {
                let _ = remove_entry_no_follow(&staged);
                return Err(e);
            }
            if let Err(e) = rename_noreplace(&staged, dst) {
                let _ = remove_entry_no_follow(&staged);
                return Err(OpsError::from(e));
            }
            if let Err(e) = remove_entry_no_follow(src) {
                let _ = remove_entry_no_follow(dst);
                return Err(OpsError(format!(
                    "Failed to remove source after cross-device copy: {e}"
                )));
            }
            Ok(())
        }
        Err(err) => Err(OpsError::from(err)),
    }
}

/// Checks that `dest_dir` is not `src` itself or inside `src` when `src` is a directory.
fn check_not_self_nested(src: &Path, dest_dir: &Path, op_label: &str) -> Result<(), OpsError> {
    let meta = fs::symlink_metadata(src)?;
    if !meta.file_type().is_dir() {
        return Ok(());
    }
    let abs_src = absolute_lexical(src)?;
    let abs_dst = absolute_lexical(dest_dir)?;
    if abs_dst.starts_with(&abs_src) {
        return Err(OpsError(format!(
            "Cannot {op_label} a folder into itself: {}",
            src.display()
        )));
    }
    if let (Ok(real_src), Ok(real_dst)) = (fs::canonicalize(src), fs::canonicalize(dest_dir)) {
        if real_dst.starts_with(&real_src) {
            return Err(OpsError(format!(
                "Cannot {op_label} a folder into itself: {}",
                src.display()
            )));
        }
    }
    Ok(())
}

fn ensure_dest_dir(dest_dir: &Path) -> Result<PathBuf, OpsError> {
    let meta = fs::metadata(dest_dir)?;
    if !meta.is_dir() {
        return Err(OpsError(format!(
            "Destination is not a directory: {}",
            dest_dir.display()
        )));
    }
    absolute_lexical(dest_dir)
}

fn same_parent_dir(src: &Path, dest_dir: &Path) -> bool {
    let Some(src_parent) = src.parent() else {
        return false;
    };
    if let (Ok(a), Ok(b)) = (fs::canonicalize(src_parent), fs::canonicalize(dest_dir)) {
        return a == b;
    }
    match (absolute_lexical(src_parent), absolute_lexical(dest_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn create_new_folder(parent: &Path, name: &str) -> Result<(PathBuf, UndoAction), OpsError> {
    validate_entry_name(name)?;
    let parent_meta = fs::metadata(parent)?;
    if !parent_meta.is_dir() {
        return Err(OpsError(format!(
            "Parent is not a directory: {}",
            parent.display()
        )));
    }
    let target = absolute_lexical(&parent.join(name))?;
    fs::create_dir(&target)?;
    Ok((target.clone(), UndoAction::CreatedFolder(target)))
}

pub fn create_new_file(parent: &Path, name: &str) -> Result<(PathBuf, UndoAction), OpsError> {
    validate_entry_name(name)?;
    let parent_meta = fs::metadata(parent)?;
    if !parent_meta.is_dir() {
        return Err(OpsError(format!(
            "Parent is not a directory: {}",
            parent.display()
        )));
    }
    let target = absolute_lexical(&parent.join(name))?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;
    Ok((target.clone(), UndoAction::CreatedFile(target)))
}

pub fn rename_path(path: &Path, new_name: &str) -> Result<(PathBuf, UndoAction), OpsError> {
    validate_entry_name(new_name)?;
    let _ = fs::symlink_metadata(path)?;
    let abs_old = absolute_lexical(path)?;
    let parent = abs_old
        .parent()
        .ok_or_else(|| OpsError("Cannot rename root path".into()))?;
    let new_path = parent.join(new_name);
    if new_path == abs_old {
        return Ok((
            abs_old.clone(),
            UndoAction::Renamed {
                old_path: abs_old.clone(),
                new_path: abs_old,
            },
        ));
    }
    rename_noreplace(&abs_old, &new_path)?;
    Ok((
        new_path.clone(),
        UndoAction::Renamed {
            old_path: abs_old,
            new_path,
        },
    ))
}

pub fn unique_copy_path(dest_dir: &Path, base_name: &str) -> PathBuf {
    let direct = dest_dir.join(base_name);
    let is_dir = fs::symlink_metadata(&direct)
        .map(|m| m.file_type().is_dir())
        .unwrap_or(false);
    unique_name_in(dest_dir, base_name, is_dir)
}

pub fn duplicate_paths(sources: &[PathBuf]) -> Result<(Vec<PathBuf>, UndoAction), OpsError> {
    let mut created = Vec::with_capacity(sources.len());
    for src in sources {
        let meta = fs::symlink_metadata(src)?;
        let abs_src = absolute_lexical(src)?;
        let parent = abs_src
            .parent()
            .ok_or_else(|| OpsError("Cannot duplicate root path".into()))?;
        let name = abs_src
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| OpsError("Source path has invalid filename".into()))?;
        let dst = duplicate_name_in(parent, name, meta.file_type().is_dir());
        let staged = unique_temp_sibling(parent, "dup");
        if let Err(e) = copy_entry_recursive(&abs_src, &staged, None, None) {
            let _ = remove_entry_no_follow(&staged);
            return Err(e);
        }
        if let Err(e) = rename_noreplace(&staged, &dst) {
            let _ = remove_entry_no_follow(&staged);
            return Err(OpsError::from(e));
        }
        created.push(dst);
    }
    Ok((created.clone(), UndoAction::Duplicated(created)))
}

pub fn copy_paths(
    sources: &[PathBuf],
    dest_dir: &Path,
    conflict: ConflictResolution,
    progress_cb: Option<&dyn Fn(&OpProgress)>,
) -> Result<(Vec<PathBuf>, UndoAction), OpsError> {
    let abs_dest_dir = ensure_dest_dir(dest_dir)?;
    for src in sources {
        check_not_self_nested(src, &abs_dest_dir, "copy")?;
    }

    let (total_bytes, total_files) = compute_total_size(sources, &AtomicBool::new(false));
    let mut progress = OpProgress {
        kind: FileOpKind::Copy,
        current_item: String::new(),
        completed_bytes: 0,
        total_bytes,
        completed_files: 0,
        total_files,
    };

    let mut copied = Vec::new();
    for src in sources {
        let meta = fs::symlink_metadata(src)?;
        let abs_src = absolute_lexical(src)?;
        let file_name = abs_src
            .file_name()
            .ok_or_else(|| OpsError("Source path has no filename".into()))?;
        let file_name_str = file_name.to_string_lossy();
        let default_target = abs_dest_dir.join(file_name);
        let in_same_dir = same_parent_dir(&abs_src, &abs_dest_dir);

        let (target, replace_existing) = if entry_exists(&default_target) {
            match conflict {
                ConflictResolution::Ask => {
                    return Err(OpsError(format!(
                        "Destination already exists: {}",
                        default_target.display()
                    )));
                }
                ConflictResolution::Skip => continue,
                ConflictResolution::KeepBoth => {
                    let chosen = if in_same_dir {
                        duplicate_name_in(
                            &abs_dest_dir,
                            &file_name_str,
                            meta.file_type().is_dir(),
                        )
                    } else {
                        unique_name_in(&abs_dest_dir, &file_name_str, meta.file_type().is_dir())
                    };
                    (chosen, false)
                }
                ConflictResolution::Replace => {
                    if in_same_dir {
                        return Err(OpsError(format!(
                            "Cannot replace item with itself: {}",
                            abs_src.display()
                        )));
                    }
                    (default_target, true)
                }
            }
        } else {
            (default_target, false)
        };

        let staged = unique_temp_sibling(&abs_dest_dir, "copy");
        if let Err(e) = copy_entry_recursive(&abs_src, &staged, Some(&mut progress), progress_cb) {
            let _ = remove_entry_no_follow(&staged);
            return Err(e);
        }

        if replace_existing {
            let backup = unique_temp_sibling(&abs_dest_dir, "bak");
            if let Err(e) = rename_noreplace(&target, &backup) {
                let _ = remove_entry_no_follow(&staged);
                return Err(OpsError::from(e));
            }
            if let Err(e) = rename_noreplace(&staged, &target) {
                let _ = rename_noreplace(&backup, &target);
                let _ = remove_entry_no_follow(&staged);
                return Err(OpsError::from(e));
            }
            let _ = remove_entry_no_follow(&backup);
        } else if let Err(e) = rename_noreplace(&staged, &target) {
            let _ = remove_entry_no_follow(&staged);
            return Err(OpsError::from(e));
        }

        copied.push(target);
    }

    Ok((copied.clone(), UndoAction::Copied(copied)))
}

pub fn move_paths(
    sources: &[PathBuf],
    dest_dir: &Path,
    conflict: ConflictResolution,
    progress_cb: Option<&dyn Fn(&OpProgress)>,
) -> Result<(Vec<PathBuf>, UndoAction), OpsError> {
    let abs_dest_dir = ensure_dest_dir(dest_dir)?;
    for src in sources {
        check_not_self_nested(src, &abs_dest_dir, "move")?;
    }

    let (total_bytes, total_files) = compute_total_size(sources, &AtomicBool::new(false));
    let mut progress = OpProgress {
        kind: FileOpKind::Move,
        current_item: String::new(),
        completed_bytes: 0,
        total_bytes,
        completed_files: 0,
        total_files,
    };

    let mut moved_targets = Vec::new();
    let mut undo_pairs = Vec::new();

    for src in sources {
        let meta = fs::symlink_metadata(src)?;
        let abs_src = absolute_lexical(src)?;
        let file_name = abs_src
            .file_name()
            .ok_or_else(|| OpsError("Source path has no filename".into()))?;
        let file_name_str = file_name.to_string_lossy();
        let default_target = abs_dest_dir.join(file_name);

        if same_parent_dir(&abs_src, &abs_dest_dir) {
            moved_targets.push(abs_src);
            continue;
        }

        let (target, replace_existing) = if entry_exists(&default_target) {
            match conflict {
                ConflictResolution::Ask => {
                    return Err(OpsError(format!(
                        "Destination already exists: {}",
                        default_target.display()
                    )));
                }
                ConflictResolution::Skip => continue,
                ConflictResolution::KeepBoth => (
                    unique_name_in(&abs_dest_dir, &file_name_str, meta.file_type().is_dir()),
                    false,
                ),
                ConflictResolution::Replace => (default_target, true),
            }
        } else {
            (default_target, false)
        };

        if replace_existing {
            let backup = unique_temp_sibling(&abs_dest_dir, "bak");
            rename_noreplace(&target, &backup)?;
            if let Err(e) = move_entry_safe(&abs_src, &target, Some(&mut progress), progress_cb) {
                let _ = rename_noreplace(&backup, &target);
                return Err(e);
            }
            let _ = remove_entry_no_follow(&backup);
        } else {
            move_entry_safe(&abs_src, &target, Some(&mut progress), progress_cb)?;
        }

        undo_pairs.push((abs_src, target.clone()));
        moved_targets.push(target);
    }

    Ok((moved_targets, UndoAction::Moved(undo_pairs)))
}

pub fn compute_total_size(paths: &[PathBuf], cancel: &AtomicBool) -> (u64, usize) {
    let mut total_bytes = 0u64;
    let mut total_items = 0usize;
    let mut stack: Vec<PathBuf> = paths.iter().rev().cloned().collect();

    while let Some(path) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        total_items += 1;
        let ft = meta.file_type();
        if ft.is_file() {
            total_bytes += meta.len();
        } else if ft.is_dir() {
            if let Ok(rd) = fs::read_dir(&path) {
                for entry in rd.flatten() {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    stack.push(entry.path());
                }
            }
        }
    }

    (total_bytes, total_items)
}

/// Concatenates an OsStr suffix cleanly (e.g. `.trashinfo`).
pub(crate) fn append_os_suffix(name: &OsStr, suffix: &str) -> OsString {
    let mut out = name.to_os_string();
    out.push(suffix);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    #[test]
    fn create_rename_and_duplicate_naming() {
        let dir = TempDir::new().unwrap();
        let (folder, _) = create_new_folder(dir.path(), "Projects").unwrap();
        assert!(folder.is_dir());
        assert!(create_new_folder(dir.path(), "Projects").is_err());
        assert!(create_new_folder(dir.path(), "bad/name").is_err());
        assert!(create_new_folder(dir.path(), "..").is_err());

        let (file, _) = create_new_file(&folder, "a.txt").unwrap();
        fs::write(&file, b"hello").unwrap();
        assert!(create_new_file(&folder, "a.txt").is_err());

        // Duplicate regular file: a copy.txt, a copy 2.txt
        let (dup1, _) = duplicate_paths(std::slice::from_ref(&file)).unwrap();
        assert_eq!(dup1[0], folder.join("a copy.txt"));
        assert_eq!(fs::read(&dup1[0]).unwrap(), b"hello");

        let (dup2, _) = duplicate_paths(std::slice::from_ref(&file)).unwrap();
        assert_eq!(dup2[0], folder.join("a copy 2.txt"));

        // Duplicate dotfile & folder with dot in name
        let (dotfile, _) = create_new_file(&folder, ".bashrc").unwrap();
        let (dotdup, _) = duplicate_paths(&[dotfile]).unwrap();
        assert_eq!(dotdup[0], folder.join(".bashrc copy"));

        let (dotted_dir, _) = create_new_folder(&folder, "release.v1").unwrap();
        fs::write(dotted_dir.join("inner.txt"), b"x").unwrap();
        let (dirdup, _) = duplicate_paths(&[dotted_dir]).unwrap();
        assert_eq!(dirdup[0], folder.join("release.v1 copy"));
        assert_eq!(fs::read(dirdup[0].join("inner.txt")).unwrap(), b"x");

        // Rename + collision guard
        let (renamed, _) = rename_path(&file, "b.txt").unwrap();
        assert_eq!(renamed, folder.join("b.txt"));
        assert!(!file.exists());
        assert!(rename_path(&dup1[0], "b.txt").is_err());
    }

    #[test]
    fn recursive_copy_move_conflicts_symlinks_and_self_prevention() {
        let root = TempDir::new().unwrap();
        let src_dir = root.path().join("src");
        let dst_dir = root.path().join("dst");
        fs::create_dir(&src_dir).unwrap();
        fs::create_dir(&dst_dir).unwrap();

        let tree = src_dir.join("bundle");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("sub/file.bin"), b"0123456789").unwrap();
        fs::set_permissions(tree.join("sub/file.bin"), fs::Permissions::from_mode(0o750)).unwrap();
        std::os::unix::fs::symlink("file.bin", tree.join("sub/link.bin")).unwrap();

        // Self-copy and self-move prevention
        assert!(copy_paths(std::slice::from_ref(&tree), &tree, ConflictResolution::Ask, None).is_err());
        assert!(
            copy_paths(
                std::slice::from_ref(&tree),
                &tree.join("sub"),
                ConflictResolution::Ask,
                None
            )
            .is_err()
        );
        assert!(
            move_paths(
                std::slice::from_ref(&tree),
                &tree.join("sub"),
                ConflictResolution::Ask,
                None
            )
            .is_err()
        );

        // Copy with progress callback and symlink/permission preservation
        let saw_progress = AtomicBool::new(false);
        let (copied, _) = copy_paths(
            std::slice::from_ref(&tree),
            &dst_dir,
            ConflictResolution::Ask,
            Some(&|p| {
                if p.completed_bytes > 0 {
                    saw_progress.store(true, Ordering::Relaxed);
                }
            }),
        )
        .unwrap();
        assert!(saw_progress.load(Ordering::Relaxed));
        let dst_tree = &copied[0];
        assert!(dst_tree.join("sub/link.bin").symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            fs::read_link(dst_tree.join("sub/link.bin")).unwrap(),
            PathBuf::from("file.bin")
        );
        assert_eq!(
            fs::symlink_metadata(dst_tree.join("sub/file.bin"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o750
        );
        // Verify mtime is preserved across copy
        assert_eq!(
            fs::symlink_metadata(tree.join("sub/file.bin"))
                .unwrap()
                .mtime(),
            fs::symlink_metadata(dst_tree.join("sub/file.bin"))
                .unwrap()
                .mtime()
        );

        // Conflict modes: Ask, Skip, KeepBoth, Replace
        let a = src_dir.join("note.txt");
        let b = dst_dir.join("note.txt");
        fs::write(&a, b"new").unwrap();
        fs::write(&b, b"old").unwrap();

        assert!(copy_paths(std::slice::from_ref(&a), &dst_dir, ConflictResolution::Ask, None).is_err());

        let (skipped, _) =
            copy_paths(std::slice::from_ref(&a), &dst_dir, ConflictResolution::Skip, None).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(fs::read(&b).unwrap(), b"old");

        let (kept, _) =
            copy_paths(std::slice::from_ref(&a), &dst_dir, ConflictResolution::KeepBoth, None)
                .unwrap();
        assert_eq!(kept, vec![dst_dir.join("note 2.txt")]);
        assert_eq!(fs::read(&kept[0]).unwrap(), b"new");
        assert_eq!(fs::read(&b).unwrap(), b"old");

        let (replaced, _) =
            move_paths(std::slice::from_ref(&a), &dst_dir, ConflictResolution::Replace, None)
                .unwrap();
        assert_eq!(replaced, vec![b.clone()]);
        assert!(!a.exists());
        assert_eq!(fs::read(&b).unwrap(), b"new");
    }

    #[test]
    fn compute_total_size_does_not_follow_symlinks() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("big.bin");
        fs::write(&target, vec![b'x'; 123]).unwrap();
        let sub = dir.path().join("folder");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("inside.bin"), vec![b'y'; 45]).unwrap();
        std::os::unix::fs::symlink(&target, sub.join("alias")).unwrap();

        let cancel = AtomicBool::new(false);
        let (bytes, count) = compute_total_size(&[sub], &cancel);
        assert_eq!(bytes, 45);
        assert_eq!(count, 3); // folder + inside.bin + alias
    }
}
