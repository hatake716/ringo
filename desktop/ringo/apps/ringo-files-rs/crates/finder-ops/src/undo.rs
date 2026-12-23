use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::Local;

use crate::file_ops::{
    entry_exists, move_entry_safe, remove_entry_no_follow, rename_noreplace, unique_temp_sibling,
};
use crate::trash::{format_trashinfo, move_to_trash_in_dirs};
use crate::{OpsError, UndoAction};

static STASH_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct StashDir {
    path: PathBuf,
}

impl Drop for StashDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Default, Clone)]
pub struct UndoStack {
    undo: Vec<UndoAction>,
    redo: Vec<UndoAction>,
    redo_stashes: Vec<Vec<(PathBuf, PathBuf)>>,
    stash_dir: Option<Arc<StashDir>>,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, action: UndoAction) {
        self.undo.push(action);
        self.redo.clear();
        self.redo_stashes.clear();
        self.stash_dir = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn peek_undo(&self) -> Option<&UndoAction> {
        self.undo.last()
    }

    pub fn peek_redo(&self) -> Option<&UndoAction> {
        self.redo.last()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.redo_stashes.clear();
        self.stash_dir = None;
    }

    fn ensure_stash_dir(&mut self) -> Result<PathBuf, OpsError> {
        if let Some(ref existing) = self.stash_dir {
            if existing.path.is_dir() {
                return Ok(existing.path.clone());
            }
        }
        let pid = std::process::id();
        let base = std::env::temp_dir();
        loop {
            let seq = STASH_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("files-rs-undo-{pid}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    self.stash_dir = Some(Arc::new(StashDir {
                        path: candidate.clone(),
                    }));
                    return Ok(candidate);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(OpsError::from(err)),
            }
        }
    }

    fn stash_paths(&mut self, paths: &[PathBuf]) -> Result<Vec<(PathBuf, PathBuf)>, OpsError> {
        let stash_root = self.ensure_stash_dir()?;
        let mut stashed = Vec::with_capacity(paths.len());
        for orig in paths {
            if !entry_exists(orig) {
                continue;
            }
            let slot = unique_temp_sibling(&stash_root, "item");
            move_entry_safe(orig, &slot, None, None)?;
            stashed.push((orig.clone(), slot));
        }
        Ok(stashed)
    }

    fn restore_stashed(stashed: Vec<(PathBuf, PathBuf)>) -> Result<(), OpsError> {
        for (orig, slot) in &stashed {
            if entry_exists(orig) {
                return Err(OpsError(format!(
                    "Cannot redo: destination already exists: {}",
                    orig.display()
                )));
            }
            if let Some(parent) = orig.parent() {
                if !parent.exists() {
                    fs::create_dir_all(parent)?;
                }
            }
            move_entry_safe(slot, orig, None, None)?;
        }
        Ok(())
    }

    pub fn undo(&mut self) -> Result<Option<String>, OpsError> {
        let Some(action) = self.undo.pop() else {
            return Ok(None);
        };

        let result = self.execute_undo(&action);
        match result {
            Ok((desc, stashed)) => {
                self.redo.push(action);
                self.redo_stashes.push(stashed);
                Ok(Some(desc))
            }
            Err(err) => {
                self.undo.push(action);
                Err(err)
            }
        }
    }

    pub fn redo(&mut self) -> Result<Option<String>, OpsError> {
        let Some(mut action) = self.redo.pop() else {
            return Ok(None);
        };
        let stashed = self.redo_stashes.pop().unwrap_or_default();

        let result = self.execute_redo(&mut action, stashed);
        match result {
            Ok(desc) => {
                self.undo.push(action);
                if self.redo.is_empty() {
                    self.stash_dir = None;
                }
                Ok(Some(desc))
            }
            Err(err) => {
                self.redo.push(action);
                // Re-stash vector was consumed only on success; restore empty vec if needed
                // (partial failure preserves safety by not dropping stash dir prematurely).
                self.redo_stashes.push(Vec::new());
                Err(err)
            }
        }
    }

    fn execute_undo(
        &mut self,
        action: &UndoAction,
    ) -> Result<(String, Vec<(PathBuf, PathBuf)>), OpsError> {
        match action {
            UndoAction::CreatedFolder(path) => {
                if entry_exists(path) {
                    let is_empty = fs::read_dir(path)?.next().is_none();
                    if is_empty {
                        fs::remove_dir(path)?;
                        Ok((
                            format!("Undo New Folder “{}”", display_name(path)),
                            Vec::new(),
                        ))
                    } else {
                        let stashed = self.stash_paths(std::slice::from_ref(path))?;
                        Ok((
                            format!("Undo New Folder “{}”", display_name(path)),
                            stashed,
                        ))
                    }
                } else {
                    Ok((
                        format!("Undo New Folder “{}”", display_name(path)),
                        Vec::new(),
                    ))
                }
            }
            UndoAction::CreatedFile(path) => {
                let stashed = if entry_exists(path) {
                    let meta = fs::symlink_metadata(path)?;
                    if meta.file_type().is_file() && meta.len() == 0 {
                        fs::remove_file(path)?;
                        Vec::new()
                    } else {
                        self.stash_paths(std::slice::from_ref(path))?
                    }
                } else {
                    Vec::new()
                };
                Ok((
                    format!("Undo New File “{}”", display_name(path)),
                    stashed,
                ))
            }
            UndoAction::Renamed { old_path, new_path } => {
                if old_path != new_path {
                    if !entry_exists(new_path) {
                        return Err(OpsError(format!(
                            "Cannot undo rename; missing {}",
                            new_path.display()
                        )));
                    }
                    if entry_exists(old_path) {
                        return Err(OpsError(format!(
                            "Cannot undo rename; original path exists: {}",
                            old_path.display()
                        )));
                    }
                    rename_noreplace(new_path, old_path)?;
                }
                Ok((
                    format!("Undo Rename “{}”", display_name(new_path)),
                    Vec::new(),
                ))
            }
            UndoAction::Copied(paths) => {
                let stashed = self.stash_paths(paths)?;
                Ok((describe_count("Undo Copy", paths.len(), paths.first()), stashed))
            }
            UndoAction::Duplicated(paths) => {
                let stashed = self.stash_paths(paths)?;
                Ok((
                    describe_count("Undo Duplicate", paths.len(), paths.first()),
                    stashed,
                ))
            }
            UndoAction::Moved(pairs) => {
                for (old_path, new_path) in pairs.iter().rev() {
                    if old_path == new_path {
                        continue;
                    }
                    if !entry_exists(new_path) {
                        return Err(OpsError(format!(
                            "Cannot undo move; missing {}",
                            new_path.display()
                        )));
                    }
                    if entry_exists(old_path) {
                        return Err(OpsError(format!(
                            "Cannot undo move; original path exists: {}",
                            old_path.display()
                        )));
                    }
                    if let Some(parent) = old_path.parent() {
                        if !parent.exists() {
                            fs::create_dir_all(parent)?;
                        }
                    }
                    move_entry_safe(new_path, old_path, None, None)?;
                }
                let first = pairs.first().map(|(_, dst)| dst);
                Ok((describe_count("Undo Move", pairs.len(), first), Vec::new()))
            }
            UndoAction::Trashed(items) => {
                for item in items.iter().rev() {
                    if !entry_exists(&item.trash_files_path) {
                        return Err(OpsError(format!(
                            "Cannot undo Trash; item missing from Trash: {}",
                            item.trash_files_path.display()
                        )));
                    }
                    if entry_exists(&item.original_path) {
                        return Err(OpsError(format!(
                            "Cannot undo Trash; original path already exists: {}",
                            item.original_path.display()
                        )));
                    }
                    if let Some(parent) = item.original_path.parent() {
                        if !parent.exists() {
                            fs::create_dir_all(parent)?;
                        }
                    }
                    move_entry_safe(&item.trash_files_path, &item.original_path, None, None)?;
                    if let Err(err) = fs::remove_file(&item.trash_info_path) {
                        if err.kind() != std::io::ErrorKind::NotFound {
                            return Err(OpsError::from(err));
                        }
                    }
                }
                let first = items.first().map(|i| &i.original_path);
                Ok((
                    describe_count("Undo Move to Trash", items.len(), first),
                    Vec::new(),
                ))
            }
        }
    }

    fn execute_redo(
        &mut self,
        action: &mut UndoAction,
        stashed: Vec<(PathBuf, PathBuf)>,
    ) -> Result<String, OpsError> {
        match action {
            UndoAction::CreatedFolder(path) => {
                if !stashed.is_empty() {
                    Self::restore_stashed(stashed)?;
                } else {
                    if entry_exists(&*path) {
                        return Err(OpsError(format!(
                            "Cannot redo folder creation; already exists: {}",
                            path.display()
                        )));
                    }
                    fs::create_dir(&*path)?;
                }
                Ok(format!("Redo New Folder “{}”", display_name(path)))
            }
            UndoAction::CreatedFile(path) => {
                if !stashed.is_empty() {
                    Self::restore_stashed(stashed)?;
                } else {
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&*path)?;
                }
                Ok(format!("Redo New File “{}”", display_name(path)))
            }
            UndoAction::Renamed { old_path, new_path } => {
                if old_path != new_path {
                    if !entry_exists(old_path) {
                        return Err(OpsError(format!(
                            "Cannot redo rename; missing {}",
                            old_path.display()
                        )));
                    }
                    if entry_exists(new_path) {
                        return Err(OpsError(format!(
                            "Cannot redo rename; target exists: {}",
                            new_path.display()
                        )));
                    }
                    rename_noreplace(old_path, new_path)?;
                }
                Ok(format!("Redo Rename “{}”", display_name(new_path)))
            }
            UndoAction::Copied(paths) => {
                Self::restore_stashed(stashed)?;
                Ok(describe_count("Redo Copy", paths.len(), paths.first()))
            }
            UndoAction::Duplicated(paths) => {
                Self::restore_stashed(stashed)?;
                Ok(describe_count("Redo Duplicate", paths.len(), paths.first()))
            }
            UndoAction::Moved(pairs) => {
                for (old_path, new_path) in pairs.iter() {
                    if old_path == new_path {
                        continue;
                    }
                    if !entry_exists(old_path) {
                        return Err(OpsError(format!(
                            "Cannot redo move; missing {}",
                            old_path.display()
                        )));
                    }
                    if entry_exists(new_path) {
                        return Err(OpsError(format!(
                            "Cannot redo move; target exists: {}",
                            new_path.display()
                        )));
                    }
                    if let Some(parent) = new_path.parent() {
                        if !parent.exists() {
                            fs::create_dir_all(parent)?;
                        }
                    }
                    move_entry_safe(old_path, new_path, None, None)?;
                }
                let first = pairs.first().map(|(_, dst)| dst);
                Ok(describe_count("Redo Move", pairs.len(), first))
            }
            UndoAction::Trashed(items) => {
                for item in items.iter_mut() {
                    if !entry_exists(&item.original_path) {
                        return Err(OpsError(format!(
                            "Cannot redo Trash; missing {}",
                            item.original_path.display()
                        )));
                    }
                    let files_dir = item
                        .trash_files_path
                        .parent()
                        .ok_or_else(|| OpsError("Invalid trash files path".into()))?;
                    let info_dir = item
                        .trash_info_path
                        .parent()
                        .ok_or_else(|| OpsError("Invalid trash info path".into()))?;
                    fs::create_dir_all(files_dir)?;
                    fs::create_dir_all(info_dir)?;

                    if !entry_exists(&item.trash_files_path) && !entry_exists(&item.trash_info_path) {
                        let date = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
                        let body = format_trashinfo(&item.original_path, &date);
                        let mut f = OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .mode(0o600)
                            .open(&item.trash_info_path)?;
                        if let Err(err) = f.write_all(body.as_bytes()).and_then(|_| f.flush()) {
                            drop(f);
                            let _ = fs::remove_file(&item.trash_info_path);
                            return Err(OpsError::from(err));
                        }
                        if let Err(err) =
                            move_entry_safe(&item.original_path, &item.trash_files_path, None, None)
                        {
                            let _ = fs::remove_file(&item.trash_info_path);
                            let _ = remove_entry_no_follow(&item.trash_files_path);
                            return Err(err);
                        }
                    } else {
                        let (mut new_items, _) = move_to_trash_in_dirs(
                            std::slice::from_ref(&item.original_path),
                            files_dir,
                            info_dir,
                        )?;
                        if let Some(updated) = new_items.pop() {
                            *item = updated;
                        }
                    }
                }
                let first = items.first().map(|i| &i.original_path);
                Ok(describe_count("Redo Move to Trash", items.len(), first))
            }
        }
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn describe_count(verb: &str, count: usize, first: Option<&PathBuf>) -> String {
    match (count, first) {
        (1, Some(p)) => format!("{verb} “{}”", display_name(p)),
        (n, _) => format!("{verb} ({n} items)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_ops::{copy_paths, create_new_folder, duplicate_paths};
    use crate::ConflictResolution;
    use tempfile::TempDir;

    #[test]
    fn undo_redo_clears_redo_on_new_push() {
        let dir = TempDir::new().unwrap();
        let mut stack = UndoStack::new();
        assert!(!stack.can_undo());
        assert!(!stack.can_redo());

        let (f1, a1) = create_new_folder(dir.path(), "One").unwrap();
        stack.push(a1);
        assert!(stack.can_undo());
        assert!(stack.peek_undo().is_some());

        stack.undo().unwrap();
        assert!(!f1.exists());
        assert!(stack.can_redo());
        assert!(stack.peek_redo().is_some());

        let (f2, a2) = create_new_folder(dir.path(), "Two").unwrap();
        stack.push(a2);
        assert!(!stack.can_redo());
        assert!(f2.exists());
    }

    #[test]
    fn undo_redo_copy_and_duplicate_preserve_directories_and_contents() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(src_dir.join("nested")).unwrap();
        fs::create_dir(&dst_dir).unwrap();
        fs::write(src_dir.join("nested/doc.txt"), b"hello world").unwrap();

        let mut stack = UndoStack::new();
        let (dups, act_dup) = duplicate_paths(&[src_dir.join("nested")]).unwrap();
        stack.push(act_dup);
        let (copied, act_copy) =
            copy_paths(&dups, &dst_dir, ConflictResolution::Ask, None).unwrap();
        stack.push(act_copy);

        assert!(copied[0].join("doc.txt").is_file());
        stack.undo().unwrap();
        assert!(!copied[0].exists());
        stack.undo().unwrap();
        assert!(!dups[0].exists());

        stack.redo().unwrap();
        assert_eq!(fs::read(dups[0].join("doc.txt")).unwrap(), b"hello world");
        stack.redo().unwrap();
        assert_eq!(fs::read(copied[0].join("doc.txt")).unwrap(), b"hello world");
    }
}
