pub mod apps;
pub mod archives;
pub mod file_ops;
pub mod search;
pub mod trash;
pub mod undo;
pub mod watcher;

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct OpsError(pub String);

impl fmt::Display for OpsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OpsError {}

impl From<std::io::Error> for OpsError {
    fn from(err: std::io::Error) -> Self {
        Self(err.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOpKind {
    Copy,
    Move,
    Trash,
    Delete,
    Duplicate,
    Rename,
    CreateFolder,
    CreateFile,
    Compress,
    Extract,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Ask,
    Replace,
    Skip,
    KeepBoth,
}

#[derive(Debug, Clone)]
pub struct OpProgress {
    pub kind: FileOpKind,
    pub current_item: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub completed_files: usize,
    pub total_files: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedItem {
    pub original_path: PathBuf,
    pub trashed_name: String,
    pub trash_files_path: PathBuf,
    pub trash_info_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    pub trashed_path: PathBuf,
    pub info_path: PathBuf,
    pub original_path: PathBuf,
    pub deletion_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoAction {
    CreatedFolder(PathBuf),
    CreatedFile(PathBuf),
    Renamed { old_path: PathBuf, new_path: PathBuf },
    Copied(Vec<PathBuf>),
    Moved(Vec<(PathBuf, PathBuf)>),
    Trashed(Vec<TrashedItem>),
    Duplicated(Vec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub icon_name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NautilusScript {
    pub name: String,
    pub relative_path: PathBuf,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub root: PathBuf,
    pub query: String,
    pub search_contents: bool,
    pub recursive: bool,
    pub include_hidden: bool,
    pub max_results: usize,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    pub dir: PathBuf,
}

pub use apps::{
    apps_for_mime, can_send_airdrop, launch_app_on_paths, launch_online_accounts,
    launch_spotlight, list_nautilus_scripts, open_airdrop, open_in_terminal, open_path_default,
    open_remote_uri, run_nautilus_script,
};
pub use archives::{
    build_compress_args, build_extract_args, compress_paths, default_compress_stem,
    extract_archive, extract_archive_with_mode, is_auto_extract_archive, is_single_stream_archive,
    is_supported_archive, unique_archive_dest, ExtractMode,
};
pub use file_ops::{
    compute_total_size, copy_paths, create_new_file, create_new_folder, duplicate_paths,
    move_paths, rename_path, unique_copy_path,
};
pub use search::search_files;
pub use trash::{
    delete_permanently, empty_trash, list_trash_entries, move_to_trash, restore_from_trash,
};
pub use undo::UndoStack;
pub use watcher::DirWatcher;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn multistep_undo_redo_integration() {
        let dir = TempDir::new().unwrap();
        let trash_root = TempDir::new().unwrap();
        let files_dir = trash_root.path().join("files");
        let info_dir = trash_root.path().join("info");

        let mut stack = UndoStack::new();

        // 1. Create folder
        let (folder, act) = create_new_folder(dir.path(), "Work").unwrap();
        stack.push(act);
        assert!(folder.is_dir());

        // 2. Create file inside folder
        let (file, act) = create_new_file(&folder, "notes.txt").unwrap();
        stack.push(act);
        fs::write(&file, b"important data").unwrap();

        // 3. Rename file
        let (renamed, act) = rename_path(&file, "todo.txt").unwrap();
        stack.push(act);
        assert!(renamed.is_file());
        assert!(!file.exists());

        // 4. Duplicate file
        let (dups, act) = duplicate_paths(std::slice::from_ref(&renamed)).unwrap();
        stack.push(act);
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0], folder.join("todo copy.txt"));

        // 5. Copy duplicate to root dir
        let (copied, act) =
            copy_paths(&dups, dir.path(), ConflictResolution::Ask, None).unwrap();
        stack.push(act);
        assert_eq!(copied, vec![dir.path().join("todo copy.txt")]);

        // 6. Move copied file into a subfolder
        let (dest_sub, act) = create_new_folder(dir.path(), "Archive").unwrap();
        stack.push(act);
        let (moved, act) =
            move_paths(&copied, &dest_sub, ConflictResolution::Ask, None).unwrap();
        stack.push(act);
        assert_eq!(moved, vec![dest_sub.join("todo copy.txt")]);
        assert!(!copied[0].exists());

        // 7. Trash moved file into isolated trash
        let (trashed, act) =
            trash::move_to_trash_in_dirs(&moved, &files_dir, &info_dir).unwrap();
        stack.push(act);
        assert!(!moved[0].exists());
        assert!(trashed[0].trash_files_path.exists());

        // Undo all 8 steps!
        assert!(stack.undo().unwrap().unwrap().contains("Trash"));
        assert!(moved[0].exists());
        assert!(!trashed[0].trash_files_path.exists());

        assert!(stack.undo().unwrap().unwrap().contains("Move"));
        assert!(copied[0].exists());
        assert!(!moved[0].exists());

        assert!(stack.undo().unwrap().unwrap().contains("Folder"));
        assert!(!dest_sub.exists());

        assert!(stack.undo().unwrap().unwrap().contains("Copy"));
        assert!(!copied[0].exists());

        assert!(stack.undo().unwrap().unwrap().contains("Duplicate"));
        assert!(!dups[0].exists());

        assert!(stack.undo().unwrap().unwrap().contains("Rename"));
        assert!(file.exists());
        assert!(!renamed.exists());

        assert!(stack.undo().unwrap().unwrap().contains("File"));
        assert!(!file.exists());

        assert!(stack.undo().unwrap().unwrap().contains("Folder"));
        assert!(!folder.exists());

        assert!(!stack.can_undo());
        assert_eq!(stack.undo().unwrap(), None);

        // Redo all 8 steps!
        assert!(stack.redo().unwrap().unwrap().contains("Folder"));
        assert!(folder.is_dir());

        assert!(stack.redo().unwrap().unwrap().contains("File"));
        assert!(file.is_file());

        assert!(stack.redo().unwrap().unwrap().contains("Rename"));
        assert!(renamed.is_file());
        assert_eq!(fs::read(&renamed).unwrap(), b"important data");

        assert!(stack.redo().unwrap().unwrap().contains("Duplicate"));
        assert!(dups[0].is_file());
        assert_eq!(fs::read(&dups[0]).unwrap(), b"important data");

        assert!(stack.redo().unwrap().unwrap().contains("Copy"));
        assert!(copied[0].is_file());
        assert_eq!(fs::read(&copied[0]).unwrap(), b"important data");

        assert!(stack.redo().unwrap().unwrap().contains("Folder"));
        assert!(dest_sub.is_dir());

        assert!(stack.redo().unwrap().unwrap().contains("Move"));
        assert!(moved[0].is_file());
        assert!(!copied[0].exists());

        assert!(stack.redo().unwrap().unwrap().contains("Trash"));
        assert!(!moved[0].exists());
        assert!(trashed[0].trash_files_path.exists());
        assert!(trashed[0].trash_info_path.exists());

        assert!(!stack.can_redo());
        assert_eq!(stack.redo().unwrap(), None);
    }
}
