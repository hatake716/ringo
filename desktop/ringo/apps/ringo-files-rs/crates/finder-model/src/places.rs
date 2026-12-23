use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use gio::prelude::{FileEnumeratorExt, FileExt};
use percent_encoding::{percent_decode_str, percent_encode, AsciiSet, NON_ALPHANUMERIC};

use crate::atomic::{home_dir, write_file_atomic, xdg_config_home, xdg_data_home};
use crate::i18n::tr;
use crate::tags::TagManager;

/// Unreserved RFC 3986 characters plus `/` so path separators stay unescaped in `file://` URIs.
const FILE_URI_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Favorites,
    Cloud,
    Locations,
    Devices,
    Tags,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceKind {
    Recents,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Applications,
    Home,
    Computer,
    Trash,
    Bookmark,
    CloudDrive,
    Device,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceItem {
    pub row_id: String,
    pub section: SidebarSection,
    pub kind: PlaceKind,
    pub title: String,
    pub path: Option<PathBuf>,
    pub icon_name: String,
    pub removable: bool,
    pub ejectable: bool,
    pub device_id: Option<String>,
    pub tag_name: Option<String>,
    pub tag_color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDirs {
    pub home: PathBuf,
    pub desktop: PathBuf,
    pub documents: PathBuf,
    pub downloads: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaUserDirs {
    pub pictures: Option<PathBuf>,
    pub music: Option<PathBuf>,
    pub videos: Option<PathBuf>,
}

pub fn parse_media_user_dirs(content: &str, home: &Path) -> MediaUserDirs {
    let mut dirs = MediaUserDirs {
        pictures: Some(home.join("Pictures")),
        music: Some(home.join("Music")),
        videos: Some(home.join("Videos")),
    };
    let norm_home = normalize_path_lexical(home);

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let Some(path) = expand_xdg_dir_value(val, home) else {
            continue;
        };
        if normalize_path_lexical(&path) == norm_home {
            match key {
                "XDG_PICTURES_DIR" => dirs.pictures = None,
                "XDG_MUSIC_DIR" => dirs.music = None,
                "XDG_VIDEOS_DIR" => dirs.videos = None,
                _ => {}
            }
            continue;
        }
        match key {
            "XDG_PICTURES_DIR" => dirs.pictures = Some(path),
            "XDG_MUSIC_DIR" => dirs.music = Some(path),
            "XDG_VIDEOS_DIR" => dirs.videos = Some(path),
            _ => {}
        }
    }

    dirs
}

pub fn media_user_dirs() -> MediaUserDirs {
    let home = home_dir();
    let cfg_path = xdg_config_home().join("user-dirs.dirs");
    let mut dirs = match fs::read_to_string(cfg_path) {
        Ok(content) => parse_media_user_dirs(&content, &home),
        Err(_) => parse_media_user_dirs("", &home),
    };
    dirs.pictures = dirs.pictures.filter(|p| p.is_dir());
    dirs.music = dirs.music.filter(|p| p.is_dir());
    dirs.videos = dirs.videos.filter(|p| p.is_dir());
    dirs
}

fn resolve_media_user_dirs_for_home(home: &Path) -> MediaUserDirs {
    if normalize_path_lexical(home) == normalize_path_lexical(&home_dir()) {
        return media_user_dirs();
    }
    let cfg = home.join(".config/user-dirs.dirs");
    let mut dirs = match fs::read_to_string(cfg) {
        Ok(content) => parse_media_user_dirs(&content, home),
        Err(_) => parse_media_user_dirs("", home),
    };
    dirs.pictures = dirs.pictures.filter(|p| p.is_dir());
    dirs.music = dirs.music.filter(|p| p.is_dir());
    dirs.videos = dirs.videos.filter(|p| p.is_dir());
    dirs
}

pub fn is_builtin_favorite_path(path: &Path, home: &Path) -> bool {
    let target = normalize_path_lexical(path);
    let dirs = resolve_user_dirs_for_home(home);
    let media = resolve_media_user_dirs_for_home(home);
    let mut builtins = vec![
        normalize_path_lexical(&dirs.home),
        normalize_path_lexical(&dirs.desktop),
        normalize_path_lexical(&dirs.documents),
        normalize_path_lexical(&dirs.downloads),
    ];
    for opt in [media.pictures, media.music, media.videos].into_iter().flatten() {
        builtins.push(normalize_path_lexical(&opt));
    }
    builtins.iter().any(|b| b == &target)
}

pub fn user_dirs() -> UserDirs {
    let home = home_dir();
    let cfg_path = xdg_config_home().join("user-dirs.dirs");
    match fs::read_to_string(cfg_path) {
        Ok(content) => parse_user_dirs(&content, &home),
        Err(_) => UserDirs {
            desktop: home.join("Desktop"),
            documents: home.join("Documents"),
            downloads: home.join("Downloads"),
            home,
        },
    }
}

pub fn parse_user_dirs(content: &str, home: &Path) -> UserDirs {
    let mut dirs = UserDirs {
        home: home.to_path_buf(),
        desktop: home.join("Desktop"),
        documents: home.join("Documents"),
        downloads: home.join("Downloads"),
    };

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let expanded = expand_xdg_dir_value(val, home);
        let Some(path) = expanded else {
            continue;
        };
        // xdg-user-dirs writes "$HOME/" for disabled folders; keep sensible defaults instead.
        if normalize_path_lexical(&path) == normalize_path_lexical(home) {
            continue;
        }
        match key {
            "XDG_DESKTOP_DIR" => dirs.desktop = path,
            "XDG_DOCUMENTS_DIR" => dirs.documents = path,
            "XDG_DOWNLOAD_DIR" => dirs.downloads = path,
            _ => {}
        }
    }

    dirs
}

fn expand_xdg_dir_value(raw: &str, home: &Path) -> Option<PathBuf> {
    let mut val = raw.trim();
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        val = &val[1..val.len() - 1];
    }
    if val.is_empty() {
        return None;
    }

    let expanded = if val == "$HOME" || val == "${HOME}" {
        home.to_path_buf()
    } else if let Some(rest) = val.strip_prefix("$HOME/").or_else(|| val.strip_prefix("${HOME}/"))
    {
        let trimmed = rest.trim_start_matches('/');
        if trimmed.is_empty() {
            home.to_path_buf()
        } else {
            home.join(trimmed)
        }
    } else {
        PathBuf::from(val)
    };

    Some(expanded)
}

pub fn bookmarks_file_path() -> PathBuf {
    xdg_config_home().join("gtk-3.0/bookmarks")
}

/// Loads local `file://` bookmarks from `bookmark_file`.
///
/// Never stats, resolves, or checks existence of bookmark targets so remote or
/// sleeping FUSE mounts are never woken up.
pub fn load_gtk_bookmarks_from(bookmark_file: &Path) -> Vec<PlaceItem> {
    let Ok(content) = fs::read_to_string(bookmark_file) else {
        return Vec::new();
    };

    let mut items = Vec::new();
    let mut seen = HashSet::new();

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let (uri_part, label_part) = match trimmed.split_once(' ') {
            Some((u, l)) => (u, Some(l.trim())),
            None => (trimmed, None),
        };

        if !uri_part.starts_with("file://") {
            continue;
        }
        let Some(raw_path) = uri_to_local_path(uri_part) else {
            continue;
        };
        let path = normalize_path_lexical(&raw_path);
        if !seen.insert(path.clone()) {
            continue;
        }

        let title = label_part
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| default_place_title(&path));

        items.push(PlaceItem {
            row_id: format!("bookmark:{}", path.display()),
            section: SidebarSection::Favorites,
            kind: PlaceKind::Bookmark,
            title,
            path: Some(path),
            icon_name: "folder".to_string(),
            removable: true,
            ejectable: false,
            device_id: None,
            tag_name: None,
            tag_color: None,
        });
    }

    items
}

pub fn load_gtk_bookmarks() -> Vec<PlaceItem> {
    load_gtk_bookmarks_from(&bookmarks_file_path())
}

/// Adds a bookmark for `path` to `bookmark_file` atomically.
///
/// Preserves all non-`file://` URIs, blank lines, and comment lines verbatim,
/// deduplicating matching normalized local paths without probing the target path.
pub fn add_gtk_bookmark_to(
    bookmark_file: &Path,
    path: &Path,
    label: Option<&str>,
) -> io::Result<()> {
    let target = normalize_path_lexical(path);
    let existing = match fs::read_to_string(bookmark_file) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };

    let mut out_lines: Vec<String> = Vec::new();
    let mut found = false;

    for raw_line in existing.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(parsed) = parse_local_bookmark_line(line) {
            if parsed == target {
                if !found {
                    found = true;
                    out_lines.push(line.to_string());
                }
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    if !found {
        let uri = path_to_file_uri(&target);
        let clean_label = label
            .map(|l| l.replace(['\r', '\n'], " "))
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty());
        let new_line = match clean_label {
            Some(lbl) => format!("{uri} {lbl}"),
            None => uri,
        };
        out_lines.push(new_line);
    }

    let mut output = out_lines.join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    write_file_atomic(bookmark_file, output.as_bytes())
}

pub fn add_gtk_bookmark(path: &Path, label: Option<&str>) -> io::Result<()> {
    add_gtk_bookmark_to(&bookmarks_file_path(), path, label)
}

/// Removes `path` from `bookmark_file` atomically while preserving all non-`file://`
/// URIs, blank lines, and comments verbatim.
pub fn remove_gtk_bookmark_from(bookmark_file: &Path, path: &Path) -> io::Result<()> {
    let existing = match fs::read_to_string(bookmark_file) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };

    let target = normalize_path_lexical(path);
    let mut out_lines: Vec<String> = Vec::new();

    for raw_line in existing.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(parsed) = parse_local_bookmark_line(line) {
            if parsed == target {
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    let mut output = out_lines.join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    write_file_atomic(bookmark_file, output.as_bytes())
}

pub fn remove_gtk_bookmark(path: &Path) -> io::Result<()> {
    remove_gtk_bookmark_from(&bookmarks_file_path(), path)
}

fn parse_local_bookmark_line(line: &str) -> Option<PathBuf> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let uri_part = trimmed.split_once(' ').map(|(u, _)| u).unwrap_or(trimmed);
    if !uri_part.starts_with("file://") {
        return None;
    }
    uri_to_local_path(uri_part).map(|p| normalize_path_lexical(&p))
}

const KNOWN_CLOUD_DIRS: &[&str] = &[
    "Dropbox",
    "Google Drive",
    "Nextcloud",
    "ownCloud",
    "OneDrive",
    "iCloud Drive",
    "pCloudDrive",
    "MEGA",
];

/// Discovers local cloud sync directories under `home` and mounted cloud providers in GVfs.
pub fn scan_cloud_drives(home: &Path) -> Vec<PlaceItem> {
    let mut items = Vec::new();
    let mut seen_paths = HashSet::new();

    for &name in KNOWN_CLOUD_DIRS {
        let candidate = home.join(name);
        if fs::metadata(&candidate).map(|m| m.is_dir()).unwrap_or(false)
            && seen_paths.insert(candidate.clone())
        {
            items.push(make_cloud_item(name.to_string(), candidate));
        }
    }

    // Also inspect `~/Cloud/*` if present.
    let cloud_root = home.join("Cloud");
    if let Ok(entries) = fs::read_dir(&cloud_root) {
        let mut subdirs: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    let name = e.file_name().to_string_lossy().into_owned();
                    Some((name, p))
                } else {
                    None
                }
            })
            .collect();
        subdirs.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, p) in subdirs {
            if seen_paths.insert(p.clone()) {
                items.push(make_cloud_item(name, p));
            }
        }
    }

    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        let gvfs_dir = PathBuf::from(runtime_dir).join("gvfs");
        for item in scan_gvfs_cloud_dir(&gvfs_dir) {
            if let Some(ref p) = item.path {
                if seen_paths.insert(p.clone()) {
                    items.push(item);
                }
            }
        }
    }

    items
}

pub(crate) fn scan_gvfs_cloud_dir(gvfs_dir: &Path) -> Vec<PlaceItem> {
    let Ok(entries) = fs::read_dir(gvfs_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        // Use d_type via file_type() to avoid stat() blocking on remote FUSE mounts.
        if !entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let Some(title) = gvfs_cloud_display_name(&dir_name) else {
            continue;
        };
        items.push(make_cloud_item(title, entry.path()));
    }
    items.sort_by(|a, b| a.title.cmp(&b.title));
    items
}

fn gvfs_cloud_display_name(dir_name: &str) -> Option<String> {
    if dir_name.starts_with("google-drive:") {
        if let Some(host_pos) = dir_name.find("host=") {
            let after = &dir_name[host_pos + 5..];
            let host = after.split(',').next().unwrap_or("").trim();
            if !host.is_empty() {
                return Some(format!("Google Drive ({host})"));
            }
        }
        return Some("Google Drive".to_string());
    }
    if dir_name.starts_with("dav:") || dir_name.starts_with("davs:") {
        return Some("Nextcloud".to_string());
    }
    if dir_name.starts_with("onedrive:") {
        return Some("OneDrive".to_string());
    }
    if dir_name.starts_with("mtp:")
        || dir_name.starts_with("gphoto2:")
        || dir_name.starts_with("afc:")
        || dir_name.starts_with("smb-share:")
        || dir_name.starts_with("sftp:")
        || dir_name.starts_with("ftp:")
    {
        return None;
    }
    Some(dir_name.to_string())
}

fn make_cloud_item(title: String, path: PathBuf) -> PlaceItem {
    PlaceItem {
        row_id: format!("cloud:{}", path.display()),
        section: SidebarSection::Cloud,
        kind: PlaceKind::CloudDrive,
        title,
        path: Some(path),
        icon_name: "folder-remote".to_string(),
        removable: false,
        ejectable: false,
        device_id: None,
        tag_name: None,
        tag_color: None,
    }
}

/// Builds the full sidebar place list across Favorites, Locations, Cloud, and Tags.
pub fn build_sidebar_places(
    home: &Path,
    bookmarks: &[PlaceItem],
    cloud: &[PlaceItem],
    tags: &TagManager,
) -> Vec<PlaceItem> {
    let resolved_user_dirs = resolve_user_dirs_for_home(home);
    let media_dirs = resolve_media_user_dirs_for_home(home);
    let trash_files = if normalize_path_lexical(home) == normalize_path_lexical(&home_dir()) {
        user_trash_files_dir()
    } else {
        home.join(".local/share/Trash/files")
    };

    let mut places = Vec::new();
    let mut fav_paths: HashSet<PathBuf> = HashSet::new();

    // Favorites: Applications -> Recents -> Home -> Desktop -> Documents -> Downloads -> Pictures/Music/Videos -> Bookmarks
    places.push(PlaceItem {
        row_id: "applications://".to_string(),
        section: SidebarSection::Favorites,
        kind: PlaceKind::Applications,
        title: tr("Applications").into_owned(),
        path: None,
        icon_name: "applications-other".to_string(),
        removable: false,
        ejectable: false,
        device_id: None,
        tag_name: None,
        tag_color: None,
    });

    places.push(PlaceItem {
        row_id: "recents:".to_string(),
        section: SidebarSection::Favorites,
        kind: PlaceKind::Recents,
        title: tr("Recents").into_owned(),
        path: None,
        icon_name: "document-open-recent".to_string(),
        removable: false,
        ejectable: false,
        device_id: None,
        tag_name: None,
        tag_color: None,
    });

    fav_paths.insert(normalize_path_lexical(home));
    places.push(PlaceItem {
        row_id: home.display().to_string(),
        section: SidebarSection::Favorites,
        kind: PlaceKind::Home,
        title: tr("Home").into_owned(),
        path: Some(home.to_path_buf()),
        icon_name: "user-home".to_string(),
        removable: false,
        ejectable: false,
        device_id: None,
        tag_name: None,
        tag_color: None,
    });

    for (kind, path, title, icon) in [
        (
            PlaceKind::Desktop,
            resolved_user_dirs.desktop,
            tr("Desktop").into_owned(),
            "user-desktop",
        ),
        (
            PlaceKind::Documents,
            resolved_user_dirs.documents,
            tr("Documents").into_owned(),
            "folder-documents",
        ),
        (
            PlaceKind::Downloads,
            resolved_user_dirs.downloads,
            tr("Downloads").into_owned(),
            "folder-download",
        ),
    ] {
        let norm = normalize_path_lexical(&path);
        if !fav_paths.insert(norm) {
            continue;
        }
        places.push(PlaceItem {
            row_id: path.display().to_string(),
            section: SidebarSection::Favorites,
            kind,
            title,
            path: Some(path),
            icon_name: icon.to_string(),
            removable: false,
            ejectable: false,
            device_id: None,
            tag_name: None,
            tag_color: None,
        });
    }

    for (kind, opt_path, title, icon) in [
        (
            PlaceKind::Pictures,
            media_dirs.pictures,
            tr("Pictures").into_owned(),
            "folder-pictures",
        ),
        (
            PlaceKind::Music,
            media_dirs.music,
            tr("Music").into_owned(),
            "folder-music",
        ),
        (
            PlaceKind::Videos,
            media_dirs.videos,
            tr("Videos").into_owned(),
            "folder-videos",
        ),
    ] {
        let Some(path) = opt_path else {
            continue;
        };
        let norm = normalize_path_lexical(&path);
        if !fav_paths.insert(norm) {
            continue;
        }
        places.push(PlaceItem {
            row_id: path.display().to_string(),
            section: SidebarSection::Favorites,
            kind,
            title,
            path: Some(path),
            icon_name: icon.to_string(),
            removable: false,
            ejectable: false,
            device_id: None,
            tag_name: None,
            tag_color: None,
        });
    }

    for bm in bookmarks {
        if let Some(ref p) = bm.path {
            let norm = normalize_path_lexical(p);
            if !fav_paths.insert(norm) {
                continue;
            }
        }
        let mut item = bm.clone();
        item.section = SidebarSection::Favorites;
        item.kind = PlaceKind::Bookmark;
        item.removable = true;
        if !item.row_id.starts_with("bookmark:") {
            if let Some(ref p) = item.path {
                item.row_id = format!("bookmark:{}", p.display());
            }
        }
        places.push(item);
    }

    // Locations: Computer, Trash
    places.push(PlaceItem {
        row_id: "/".to_string(),
        section: SidebarSection::Locations,
        kind: PlaceKind::Computer,
        title: tr("Computer").into_owned(),
        path: Some(PathBuf::from("/")),
        icon_name: "computer".to_string(),
        removable: false,
        ejectable: false,
        device_id: None,
        tag_name: None,
        tag_color: None,
    });

    places.push(PlaceItem {
        row_id: trash_files.display().to_string(),
        section: SidebarSection::Locations,
        kind: PlaceKind::Trash,
        title: tr("Trash").into_owned(),
        path: Some(trash_files),
        icon_name: "user-trash".to_string(),
        removable: false,
        ejectable: false,
        device_id: None,
        tag_name: None,
        tag_color: None,
    });

    // Cloud
    for c in cloud {
        let mut item = c.clone();
        item.section = SidebarSection::Cloud;
        item.kind = PlaceKind::CloudDrive;
        item.removable = false;
        if !item.row_id.starts_with("cloud:") {
            if let Some(ref p) = item.path {
                item.row_id = format!("cloud:{}", p.display());
            }
        }
        places.push(item);
    }

    // Tags
    for def in tags.all_tag_defs() {
        places.push(PlaceItem {
            row_id: format!("tag:{}", def.name),
            section: SidebarSection::Tags,
            kind: PlaceKind::Tag,
            title: tr(def.name).into_owned(),
            path: None,
            icon_name: "tag".to_string(),
            removable: false,
            ejectable: false,
            device_id: None,
            tag_name: Some(def.name.to_string()),
            tag_color: Some(def.color_hex.to_string()),
        });
    }

    places
}

fn resolve_user_dirs_for_home(home: &Path) -> UserDirs {
    if normalize_path_lexical(home) == normalize_path_lexical(&home_dir()) {
        return user_dirs();
    }
    let cfg = home.join(".config/user-dirs.dirs");
    match fs::read_to_string(cfg) {
        Ok(content) => parse_user_dirs(&content, home),
        Err(_) => UserDirs {
            home: home.to_path_buf(),
            desktop: home.join("Desktop"),
            documents: home.join("Documents"),
            downloads: home.join("Downloads"),
        },
    }
}

pub fn user_trash_files_dir() -> PathBuf {
    xdg_data_home().join("Trash/files")
}

pub fn user_trash_info_dir() -> PathBuf {
    xdg_data_home().join("Trash/info")
}

pub fn is_in_trash(path: &Path) -> bool {
    path.starts_with(user_trash_files_dir())
}

/// Checks whether a GVfs `trash:///` location contains items outside the user's
/// home trash directory (`user_trash_files_dir()`).
pub fn needs_merged_trash(uri: &str) -> bool {
    let trash = gio::File::for_uri(uri);
    let home_trash_dir = user_trash_files_dir();
    let enumerator = match trash.enumerate_children(
        gio::FILE_ATTRIBUTE_STANDARD_TARGET_URI,
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        gio::Cancellable::NONE,
    ) {
        Ok(e) => e,
        Err(err) => return !err.matches(gio::IOErrorEnum::NotSupported),
    };

    loop {
        match enumerator.next_file(gio::Cancellable::NONE) {
            Ok(Some(info)) => {
                let Some(target_uri) = info.attribute_string(gio::FILE_ATTRIBUTE_STANDARD_TARGET_URI)
                else {
                    return true;
                };
                if trash_target_needs_merged(target_uri.as_str(), &home_trash_dir) {
                    return true;
                }
            }
            Ok(None) => return false,
            Err(_) => return true,
        }
    }
}

pub(crate) fn trash_target_needs_merged(target_uri: &str, home_trash_files: &Path) -> bool {
    let target = gio::File::for_uri(target_uri);
    let home_trash = gio::File::for_path(home_trash_files);
    !target.has_parent(Some(&home_trash))
}

/// Returns `true` for URI strings with a scheme other than local `file://` (e.g. `sftp://`, `smb://`, `trash:///`).
pub fn is_non_native_uri(arg: &str) -> bool {
    let Some((scheme, _)) = arg.split_once("://") else {
        return false;
    };
    if !is_valid_uri_scheme(scheme) {
        return false;
    }
    !gio::File::for_uri(arg).is_native()
}

fn is_valid_uri_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Converts a `file://` URI or local path string to a `PathBuf`, returning `None` for non-native URIs.
pub fn uri_to_local_path(arg: &str) -> Option<PathBuf> {
    if arg.is_empty() {
        return None;
    }
    if let Some(after_scheme) = arg.strip_prefix("file://") {
        let raw_path = if after_scheme.starts_with('/') {
            after_scheme
        } else if after_scheme.starts_with("localhost/") {
            // Re-include the leading '/' on `localhost/path`.
            &after_scheme["localhost".len()..]
        } else {
            // Remote host in file:// URI (e.g. `file://server/path`) is not a local path.
            return None;
        };

        let decoded: Vec<u8> = percent_decode_str(raw_path).collect();
        if decoded.is_empty() || decoded.contains(&0) {
            return None;
        }
        return Some(PathBuf::from(OsString::from_vec(decoded)));
    }
    if is_non_native_uri(arg) {
        return None;
    }
    Some(PathBuf::from(arg))
}

/// Formats a local filesystem path as a percent-encoded `file://` URI.
pub fn path_to_file_uri(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let encoded = percent_encode(bytes, FILE_URI_ENCODE_SET).to_string();
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

pub(crate) fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(out.components().next_back(), Some(Component::RootDir) | None) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn default_place_title(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    #[test]
    fn parse_user_dirs_expands_home_and_falls_back() {
        let home = Path::new("/home/tester");
        let content = r#"
# Comment line
XDG_DESKTOP_DIR="$HOME/デスクトップ"
XDG_DOCUMENTS_DIR="${HOME}/My Docs"
XDG_DOWNLOAD_DIR="$HOME/"
"#;
        let dirs = parse_user_dirs(content, home);
        assert_eq!(dirs.home, home);
        assert_eq!(dirs.desktop, PathBuf::from("/home/tester/デスクトップ"));
        assert_eq!(dirs.documents, PathBuf::from("/home/tester/My Docs"));
        assert_eq!(dirs.downloads, PathBuf::from("/home/tester/Downloads"));
    }

    #[test]
    fn load_gtk_bookmarks_does_not_stat_unreachable_paths() {
        let dir = TempDir::new().unwrap();
        let locked_parent = dir.path().join("unreadable_mount");
        fs::create_dir(&locked_parent).unwrap();
        let inaccessible_target = locked_parent.join("never_stat_me");
        fs::create_dir(&inaccessible_target).unwrap();
        // Make parent completely unreadable/unsearchable (chmod 000).
        fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o000)).unwrap();

        let bookmarks_file = dir.path().join("bookmarks");
        let missing_target = "/nonexistent/sleeping-fuse-mount/Projects";
        let file_content = format!(
            "# GTK bookmarks\n\
             sftp://server.example/home/user Remote SFTP\n\
             file://{missing_target} Offline%20Proj\n\
             file://{}/ Subdir\n\
             {}\n",
            inaccessible_target.display(),
            path_to_file_uri(&dir.path().join("space folder"))
        );
        fs::write(&bookmarks_file, file_content).unwrap();

        let loaded = load_gtk_bookmarks_from(&bookmarks_file);
        // Restore permissions before TempDir cleanup.
        let _ = fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o755));

        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].row_id, format!("bookmark:{missing_target}"));
        assert_eq!(loaded[0].section, SidebarSection::Favorites);
        assert_eq!(loaded[0].kind, PlaceKind::Bookmark);
        assert!(loaded[0].removable);
        assert_eq!(loaded[0].title, "Offline%20Proj");
        assert_eq!(loaded[0].path.as_deref(), Some(Path::new(missing_target)));

        assert_eq!(
            loaded[1].row_id,
            format!("bookmark:{}", inaccessible_target.display())
        );
        assert_eq!(loaded[1].title, "Subdir");

        assert_eq!(loaded[2].title, "space folder");
    }

    #[test]
    fn bookmark_add_remove_preserves_non_file_uris_comments_and_blanks() {
        let dir = TempDir::new().unwrap();
        let bookmarks_file = dir.path().join("gtk-3.0/bookmarks");
        fs::create_dir_all(bookmarks_file.parent().unwrap()).unwrap();

        let initial = "# Header comment\n\
                       \n\
                       sftp://alice@nas.local/media NAS Media\n\
                       smb://fileserver/public\n\
                       file:///tmp/keep%20me Keep Me\n";
        fs::write(&bookmarks_file, initial).unwrap();

        // Add new bookmark with trailing slash and duplicate retry.
        let added = Path::new("/tmp/my folder/");
        add_gtk_bookmark_to(&bookmarks_file, added, Some("Work Folder")).unwrap();
        add_gtk_bookmark_to(&bookmarks_file, Path::new("/tmp/my folder"), Some("Ignored Dup"))
            .unwrap();

        let after_add = fs::read_to_string(&bookmarks_file).unwrap();
        assert!(after_add.contains("# Header comment\n\n"));
        assert!(after_add.contains("sftp://alice@nas.local/media NAS Media\n"));
        assert!(after_add.contains("smb://fileserver/public\n"));
        assert!(after_add.contains("file:///tmp/keep%20me Keep Me\n"));
        assert_eq!(
            after_add
                .lines()
                .filter(|l| l.starts_with("file:///tmp/my%20folder"))
                .count(),
            1
        );
        assert!(after_add.contains("file:///tmp/my%20folder Work Folder\n"));

        // Remove added bookmark while preserving non-file URIs and comments verbatim.
        remove_gtk_bookmark_from(&bookmarks_file, Path::new("/tmp/my folder")).unwrap();
        let after_remove = fs::read_to_string(&bookmarks_file).unwrap();
        assert_eq!(after_remove, initial);
    }

    #[test]
    fn favorites_bookmark_and_cloud_row_ids_stay_distinct() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let dropbox = home.join("Dropbox");
        fs::create_dir(&dropbox).unwrap();

        let bookmarks_file = dir.path().join("bookmarks");
        add_gtk_bookmark_to(&bookmarks_file, &dropbox, Some("Dropbox")).unwrap();

        let bookmarks = load_gtk_bookmarks_from(&bookmarks_file);
        let cloud = scan_cloud_drives(home);
        let tags = TagManager::with_config_path(dir.path().join("tags.json"));
        let sidebar = build_sidebar_places(home, &bookmarks, &cloud, &tags);

        let bm_row = sidebar
            .iter()
            .find(|p| p.section == SidebarSection::Favorites && p.kind == PlaceKind::Bookmark)
            .expect("bookmark row missing");
        let cloud_row = sidebar
            .iter()
            .find(|p| p.section == SidebarSection::Cloud && p.kind == PlaceKind::CloudDrive)
            .expect("cloud row missing");

        assert_eq!(bm_row.path.as_deref(), Some(dropbox.as_path()));
        assert_eq!(cloud_row.path.as_deref(), Some(dropbox.as_path()));
        assert_eq!(bm_row.row_id, format!("bookmark:{}", dropbox.display()));
        assert_eq!(cloud_row.row_id, format!("cloud:{}", dropbox.display()));
        assert_ne!(bm_row.row_id, cloud_row.row_id);
        assert!(bm_row.removable);
        assert!(!cloud_row.removable);
    }

    #[test]
    fn gvfs_cloud_scan_formats_known_providers() {
        let dir = TempDir::new().unwrap();
        let gvfs = dir.path().join("gvfs");
        fs::create_dir(&gvfs).unwrap();
        fs::create_dir(gvfs.join("google-drive:host=gmail.com,user=alice")).unwrap();
        fs::create_dir(gvfs.join("davs:host=cloud.example.org,ssl=true")).unwrap();
        fs::create_dir(gvfs.join("smb-share:server=nas,share=media")).unwrap();

        let found = scan_gvfs_cloud_dir(&gvfs);
        let titles: Vec<&str> = found.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["Google Drive (gmail.com)", "Nextcloud"]);
        assert!(found.iter().all(|i| i.row_id.starts_with("cloud:")));
    }

    #[test]
    fn trash_target_parent_check_distinguishes_home_vs_external_trash() {
        let home_trash = Path::new("/home/takeshi/.local/share/Trash/files");
        assert!(!trash_target_needs_merged(
            "file:///home/takeshi/.local/share/Trash/files/photo.png",
            home_trash
        ));
        assert!(trash_target_needs_merged(
            "file:///mnt/usb/.Trash-1000/files/photo.png",
            home_trash
        ));
        assert!(trash_target_needs_merged(
            "file:///home/takeshi/.local/share/Trash/files/sub/nested.txt",
            home_trash
        ));

        let empty_dir = TempDir::new().unwrap();
        assert!(!needs_merged_trash(&path_to_file_uri(empty_dir.path())));
        let _ = needs_merged_trash("trash:///");
    }

    #[test]
    fn scan_cloud_drives_discovers_all_supported_providers_and_sidebar_order() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        for name in [
            "Dropbox",
            "Google Drive",
            "Nextcloud",
            "ownCloud",
            "OneDrive",
            "iCloud Drive",
            "pCloudDrive",
            "MEGA",
        ] {
            fs::create_dir(home.join(name)).unwrap();
        }
        let cloud = scan_cloud_drives(home);
        assert_eq!(cloud.len(), 8);
        assert!(cloud.iter().all(|c| c.section == SidebarSection::Cloud));
        assert!(cloud.iter().all(|c| !c.removable));

        let tags = TagManager::with_config_path(home.join("tags.json"));
        let sidebar = build_sidebar_places(home, &[], &cloud, &tags);
        let sections: Vec<SidebarSection> = sidebar.iter().map(|p| p.section).collect();
        assert!(sections.contains(&SidebarSection::Favorites));
        assert!(sections.contains(&SidebarSection::Cloud));
        assert!(sections.contains(&SidebarSection::Locations));
        assert!(sections.contains(&SidebarSection::Tags));
    }

    #[test]
    fn uri_classification_and_round_trip() {
        assert!(is_non_native_uri("trash:///"));
        assert!(is_non_native_uri("sftp://user@host/path"));
        assert!(is_non_native_uri("smb://server/share"));
        assert!(!is_non_native_uri("file:///tmp/local"));
        assert!(!is_non_native_uri("/tmp/local"));
        assert!(!is_non_native_uri("notes:todo.txt"));

        assert_eq!(uri_to_local_path("sftp://host/path"), None);
        assert_eq!(uri_to_local_path("file://remotehost/tmp/x"), None);
        assert_eq!(
            uri_to_local_path("file://localhost/tmp/a%20b"),
            Some(PathBuf::from("/tmp/a b"))
        );

        let p = Path::new("/tmp/dir name/café #1.txt");
        let uri = path_to_file_uri(p);
        assert_eq!(uri_to_local_path(&uri).as_deref(), Some(p));
    }

    #[test]
    fn media_dirs_and_builtin_dedup_prevent_duplicate_downloads_in_sidebar() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let downloads = home.join("Downloads");
        let pictures = home.join("Pictures");
        let nixos = home.join("nixos");
        fs::create_dir(&downloads).unwrap();
        fs::create_dir(&pictures).unwrap();
        fs::create_dir(&nixos).unwrap();

        let bookmarks_file = dir.path().join("bookmarks");
        add_gtk_bookmark_to(&bookmarks_file, &downloads, Some("Downloads")).unwrap();
        add_gtk_bookmark_to(&bookmarks_file, &nixos, Some("nixos")).unwrap();
        let bookmarks = load_gtk_bookmarks_from(&bookmarks_file);

        let tags = TagManager::with_config_path(home.join("tags.json"));
        let sidebar = build_sidebar_places(home, &bookmarks, &[], &tags);

        let downloads_count = sidebar
            .iter()
            .filter(|p| p.path.as_deref() == Some(downloads.as_path()))
            .count();
        assert_eq!(downloads_count, 1);

        assert!(sidebar
            .iter()
            .any(|p| p.kind == PlaceKind::Pictures && p.path.as_deref() == Some(pictures.as_path())));
        assert!(sidebar
            .iter()
            .any(|p| p.kind == PlaceKind::Bookmark && p.path.as_deref() == Some(nixos.as_path())));
        assert_eq!(sidebar[0].kind, PlaceKind::Applications);
    }
}
