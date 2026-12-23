use std::fmt;

mod atomic;
pub mod clipboard;
pub mod dir_loader;
pub mod entry;
pub mod i18n;
pub mod places;
pub mod prefs;
pub mod tags;

pub use atomic::{write_file_atomic, xdg_state_home};

pub use clipboard::{
    format_gnome_copied_files, format_uri_list, parse_gnome_copied_files, parse_uri_list,
    ClipboardMode, ClipboardPayload,
};
pub use dir_loader::{list_directory, list_recent_files, stat_entry};
pub use entry::{
    filesystem_free_bytes, format_size, format_timestamp, natural_cmp, sort_entries, FileEntry,
    FileKind, SortKey, SortOptions, SortOrder, ViewMode,
};
pub use i18n::{
    format_free_space, format_item_count, format_items_and_free, format_selected_count, tr,
    tr_with_lang, uses_japanese,
};
pub use places::{
    add_gtk_bookmark, add_gtk_bookmark_to, bookmarks_file_path, build_sidebar_places,
    is_builtin_favorite_path, is_in_trash, is_non_native_uri, load_gtk_bookmarks,
    load_gtk_bookmarks_from, media_user_dirs, needs_merged_trash, parse_media_user_dirs,
    parse_user_dirs, path_to_file_uri, remove_gtk_bookmark, remove_gtk_bookmark_from,
    scan_cloud_drives, uri_to_local_path, user_dirs, user_trash_files_dir, user_trash_info_dir,
    MediaUserDirs, PlaceItem, PlaceKind, SidebarSection, UserDirs,
};
pub use prefs::FinderPrefs;
pub use tags::{TagDef, TagManager, DEFAULT_TAGS};

pub const APP_ID: &str = "org.ringo.FilesRs";

#[derive(Debug, Clone)]
pub struct ModelError(pub String);

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModelError {}

impl From<std::io::Error> for ModelError {
    fn from(err: std::io::Error) -> Self {
        Self(err.to_string())
    }
}
