use std::cmp::Ordering;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::i18n::{tr, tr_with_lang, uses_japanese};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileKind {
    Directory,
    Regular,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    #[default]
    Icons,
    List,
    Columns,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    #[default]
    Name,
    DateModified,
    Size,
    Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortOrder {
    #[default]
    Ascending,
    Descending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortOptions {
    pub key: SortKey,
    pub order: SortOrder,
    pub folders_first: bool,
    pub show_hidden: bool,
}

impl Default for SortOptions {
    fn default() -> Self {
        Self {
            key: SortKey::Name,
            order: SortOrder::Ascending,
            folders_first: true,
            show_hidden: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: FileKind,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_hidden: bool,
    pub is_executable: bool,
    pub is_writable: bool,
    pub size: u64,
    pub modified_secs: i64,
    pub created_secs: i64,
    pub accessed_secs: i64,
    pub mime_type: String,
    pub kind_label: String,
    pub icon_name: String,
    pub tags: Vec<String>,
    pub children_count: Option<usize>,
    pub symlink_target: Option<PathBuf>,
}

impl FileEntry {
    pub fn extension(&self) -> Option<&str> {
        if self.is_dir {
            return None;
        }
        Path::new(&self.name).extension().and_then(|s| s.to_str())
    }

    pub fn stem(&self) -> &str {
        if self.is_dir {
            return &self.name;
        }
        Path::new(&self.name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&self.name)
    }

    pub fn formatted_size(&self) -> String {
        if self.is_dir {
            "--".to_string()
        } else {
            format_size(self.size)
        }
    }

    pub fn formatted_modified(&self) -> String {
        format_timestamp(self.modified_secs)
    }
}

/// Natural, case-insensitive filename comparison (`"file 2" < "file 10"`).
///
/// Numeric runs are compared by stripped-leading-zero digit count and lexicographic
/// digits so arbitrarily long numbers never overflow an integer type.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ra = a;
    let mut rb = b;

    while !ra.is_empty() && !rb.is_empty() {
        let ba = ra.as_bytes()[0];
        let bb = rb.as_bytes()[0];

        if ba.is_ascii_digit() && bb.is_ascii_digit() {
            let da_end = ra
                .bytes()
                .position(|c| !c.is_ascii_digit())
                .unwrap_or(ra.len());
            let db_end = rb
                .bytes()
                .position(|c| !c.is_ascii_digit())
                .unwrap_or(rb.len());

            let num_a = &ra[..da_end];
            let num_b = &rb[..db_end];
            let sig_a = num_a.trim_start_matches('0');
            let sig_b = num_b.trim_start_matches('0');

            let ord = sig_a.len().cmp(&sig_b.len()).then_with(|| sig_a.cmp(sig_b));
            if ord != Ordering::Equal {
                return ord;
            }

            ra = &ra[da_end..];
            rb = &rb[db_end..];
            continue;
        }

        let ca = ra.chars().next().expect("non-empty str");
        let cb = rb.chars().next().expect("non-empty str");
        let ord = ca.to_lowercase().cmp(cb.to_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }

        ra = &ra[ca.len_utf8()..];
        rb = &rb[cb.len_utf8()..];
    }

    (!ra.is_empty())
        .cmp(&!rb.is_empty())
        .then_with(|| a.cmp(b))
}

/// Formats byte counts using macOS Finder's decimal SI units.
pub fn format_size(bytes: u64) -> String {
    format_size_with_lang(uses_japanese(), bytes)
}

pub(crate) fn format_size_with_lang(ja: bool, bytes: u64) -> String {
    if bytes == 0 {
        return tr_with_lang(ja, "Zero bytes").into_owned();
    }
    if bytes < 1_000 {
        if ja {
            return format!("{bytes} バイト");
        }
        return if bytes == 1 {
            "1 byte".to_string()
        } else {
            format!("{bytes} bytes")
        };
    }
    if bytes < 1_000_000 {
        return format!("{:.0} KB", bytes as f64 / 1e3);
    }
    if bytes < 1_000_000_000 {
        return format!("{:.1} MB", bytes as f64 / 1e6);
    }
    if bytes < 1_000_000_000_000 {
        return format!("{:.2} GB", bytes as f64 / 1e9);
    }
    format!("{:.2} TB", bytes as f64 / 1e12)
}

/// Formats a Unix timestamp in seconds relative to the current local date.
pub fn format_timestamp(secs: i64) -> String {
    format_timestamp_with_lang(uses_japanese(), secs, Local::now())
}

pub(crate) fn format_timestamp_with_lang(
    ja: bool,
    secs: i64,
    now: DateTime<Local>,
) -> String {
    if secs <= 0 {
        return "--".to_string();
    }
    let Some(utc) = DateTime::from_timestamp(secs, 0) else {
        return "--".to_string();
    };
    let when = utc.with_timezone(&Local);
    let time_str = when.format("%H:%M").to_string();
    let today = now.date_naive();
    let when_date = when.date_naive();

    if when_date == today {
        return if ja {
            format!("今日 {time_str}")
        } else {
            format!("Today at {time_str}")
        };
    }
    if today.pred_opt() == Some(when_date) {
        return if ja {
            format!("昨日 {time_str}")
        } else {
            format!("Yesterday at {time_str}")
        };
    }
    if ja {
        when.format("%Y年%m月%d日 %H:%M").to_string()
    } else {
        let date_str = when.format("%-d %b %Y").to_string();
        format!("{date_str} at {time_str}")
    }
}

/// Queries available free bytes for unprivileged users on the filesystem containing `path`.
pub fn filesystem_free_bytes(path: &Path) -> Option<u64> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Some((stat.f_bavail as u64).saturating_mul(block_size))
}

/// Sorts `entries` in-place according to `sort`.
pub fn sort_entries(entries: &mut [FileEntry], sort: &SortOptions) {
    entries.sort_by(|a, b| {
        if sort.folders_first && a.is_dir != b.is_dir {
            return b.is_dir.cmp(&a.is_dir);
        }

        let primary = match sort.key {
            SortKey::Name => natural_cmp(&a.name, &b.name),
            SortKey::DateModified => a.modified_secs.cmp(&b.modified_secs),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Kind => natural_cmp(&a.kind_label, &b.kind_label),
        };

        let ordered = match sort.order {
            SortOrder::Ascending => primary,
            SortOrder::Descending => primary.reverse(),
        };

        ordered.then_with(|| {
            let tie = natural_cmp(&a.name, &b.name);
            if sort.key == SortKey::Name && sort.order == SortOrder::Descending {
                tie.reverse()
            } else {
                tie
            }
        })
    });
}

pub(crate) fn detect_mime_icon_kind(
    path: &Path,
    name: &str,
    is_dir: bool,
    is_symlink: bool,
    broken_symlink: bool,
    is_executable: bool,
) -> (String, String, String) {
    if is_dir {
        let label = if is_symlink {
            tr("Alias").into_owned()
        } else {
            tr("Folder").into_owned()
        };
        return (
            "inode/directory".to_string(),
            "folder".to_string(),
            label,
        );
    }

    if broken_symlink {
        return (
            "inode/symlink".to_string(),
            "emblem-symbolic-link".to_string(),
            tr("Alias").into_owned(),
        );
    }

    let (gio_str, uncertain) = gio_guess_by_filename(path);
    let mime_type = if !uncertain && !gio_str.is_empty() && gio_str != "application/octet-stream" {
        gio_str
    } else if let Some(mg) = mime_guess::from_path(path).first_raw() {
        mg.to_string()
    } else if is_executable {
        "application/x-executable".to_string()
    } else if !gio_str.is_empty() {
        gio_str
    } else {
        "application/octet-stream".to_string()
    };

    let icon_name = icon_for_mime(&mime_type);
    let kind_label = if is_symlink {
        tr("Alias").into_owned()
    } else {
        describe_kind(name, &mime_type, is_executable)
    };

    (mime_type, icon_name, kind_label)
}

/// Calls `g_content_type_guess` with `data = NULL` so GIO guesses purely from the
/// filename without treating empty slices (`data_size == 0`) as `application/x-zerosize`.
fn gio_guess_by_filename(path: &Path) -> (String, bool) {
    use gio::glib::translate::{from_glib, from_glib_full, ToGlibPtr};
    unsafe {
        let mut uncertain = std::mem::MaybeUninit::uninit();
        let c_path = path.to_glib_none();
        let res: gio::glib::GString = from_glib_full(gio::ffi::g_content_type_guess(
            c_path.0,
            std::ptr::null(),
            0,
            uncertain.as_mut_ptr(),
        ));
        (res.to_string(), from_glib(uncertain.assume_init()))
    }
}

fn icon_for_mime(mime: &str) -> String {
    if mime == "inode/directory" {
        return "folder".to_string();
    }
    if mime == "inode/symlink" {
        return "emblem-symbolic-link".to_string();
    }
    if mime == "application/pdf" {
        return "application-pdf".to_string();
    }
    if mime.starts_with("image/") {
        return "image-x-generic".to_string();
    }
    if mime.starts_with("video/") {
        return "video-x-generic".to_string();
    }
    if mime.starts_with("audio/") {
        return "audio-x-generic".to_string();
    }
    if mime == "text/html" || mime == "application/xhtml+xml" {
        return "text-html".to_string();
    }
    if mime.starts_with("font/")
        || mime.contains("font")
        || mime == "application/vnd.ms-opentype"
    {
        return "font-x-generic".to_string();
    }
    if matches!(
        mime,
        "application/zip"
            | "application/x-tar"
            | "application/gzip"
            | "application/x-gzip"
            | "application/x-bzip2"
            | "application/x-xz"
            | "application/zstd"
            | "application/x-7z-compressed"
            | "application/vnd.rar"
            | "application/x-rar-compressed"
            | "application/vnd.debian.binary-package"
            | "application/x-rpm"
            | "application/java-archive"
    ) {
        return "package-x-generic".to_string();
    }
    if matches!(
        mime,
        "application/x-executable"
            | "application/x-pie-executable"
            | "application/x-sharedlib"
            | "application/x-msdos-program"
            | "application/x-appimage"
            | "application/vnd.appimage"
    ) {
        return "application-x-executable".to_string();
    }
    if matches!(
        mime,
        "application/x-iso9660-image"
            | "application/x-apple-diskimage"
            | "application/x-raw-disk-image"
    ) {
        return "media-optical".to_string();
    }
    if matches!(
        mime,
        "application/x-shellscript"
            | "text/x-python"
            | "text/x-rust"
            | "text/rust"
            | "text/x-csrc"
            | "text/x-c++src"
            | "application/javascript"
            | "text/javascript"
            | "text/typescript"
    ) {
        return "text-x-script".to_string();
    }
    if mime.starts_with("text/")
        || matches!(
            mime,
            "application/json" | "application/xml" | "application/toml" | "application/x-yaml"
        )
    {
        return "text-x-generic".to_string();
    }

    gio::content_type_get_generic_icon_name(mime)
        .map(|s| s.to_string())
        .unwrap_or_else(|| "text-x-generic".to_string())
}

fn describe_kind(name: &str, mime: &str, is_executable: bool) -> String {
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if let Some(en) = extension_kind_en(&ext) {
        return tr(en).into_owned();
    }
    if is_executable {
        return tr("Unix executable").into_owned();
    }
    if matches!(name, "Makefile" | "Dockerfile" | "PKGBUILD") {
        return tr("Build script").into_owned();
    }
    if !ext.is_empty() {
        return format!("{}{}", ext.to_ascii_uppercase(), tr(" file"));
    }
    if mime.starts_with("image/") {
        return tr("Image").into_owned();
    }
    if mime.starts_with("video/") {
        return tr("Video").into_owned();
    }
    if mime.starts_with("audio/") {
        return tr("Audio").into_owned();
    }
    if mime == "application/pdf" {
        return tr("PDF Document").into_owned();
    }
    if mime == "text/plain" {
        return tr("Plain Text").into_owned();
    }
    tr("Document").into_owned()
}

fn extension_kind_en(ext: &str) -> Option<&'static str> {
    let s = match ext {
        "png" => "PNG image",
        "jpg" | "jpeg" => "JPEG image",
        "gif" => "GIF image",
        "webp" => "WebP image",
        "bmp" => "BMP image",
        "tga" => "TGA image",
        "tif" | "tiff" => "TIFF image",
        "heic" => "HEIC image",
        "avif" => "AVIF image",
        "ico" => "Windows icon",
        "svg" => "SVG document",
        "psd" => "Photoshop document",
        "xcf" => "GIMP image",
        "kra" => "Krita document",
        "mp4" | "m4v" => "MPEG-4 movie",
        "mkv" => "Matroska video",
        "webm" => "WebM video",
        "mov" => "QuickTime movie",
        "avi" => "AVI movie",
        "wmv" => "Windows Media video",
        "flv" => "Flash video",
        "mpg" | "mpeg" => "MPEG video",
        "3gp" => "3GPP video",
        "ogv" => "Ogg video",
        "mp3" => "MP3 audio",
        "flac" => "FLAC audio",
        "wav" => "Waveform audio",
        "ogg" => "Ogg Vorbis audio",
        "opus" => "Opus audio",
        "m4a" => "MPEG-4 audio",
        "aac" => "AAC audio",
        "aiff" => "AIFF audio",
        "pdf" => "PDF document",
        "txt" => "Plain Text",
        "md" => "Markdown document",
        "rst" => "reStructuredText",
        "log" => "Log file",
        "json" => "JSON document",
        "xml" => "XML document",
        "yaml" | "yml" => "YAML document",
        "toml" => "TOML document",
        "ini" | "conf" | "cfg" => "Configuration file",
        "desktop" => "Desktop entry",
        "srt" => "Subtitles",
        "c" => "C source",
        "h" => "C header",
        "cpp" | "cc" | "cxx" => "C++ source",
        "hpp" => "C++ header",
        "py" => "Python script",
        "js" | "mjs" => "JavaScript",
        "ts" => "TypeScript",
        "tsx" => "TypeScript JSX",
        "jsx" => "JavaScript JSX",
        "rs" => "Rust source",
        "go" => "Go source",
        "java" => "Java source",
        "kt" => "Kotlin source",
        "swift" => "Swift source",
        "cs" => "C# source",
        "rb" => "Ruby script",
        "lua" => "Lua script",
        "sh" | "bash" | "zsh" | "fish" => "Shell script",
        "cmake" => "CMake script",
        "glsl" | "vert" | "frag" => "GLSL shader",
        "css" => "CSS style sheet",
        "sql" => "SQL script",
        "html" | "htm" => "HTML document",
        "zip" => "ZIP archive",
        "tar" => "tar archive",
        "gz" => "gzip archive",
        "tgz" => "gzip tar archive",
        "xz" => "XZ archive",
        "bz2" => "bzip2 archive",
        "zst" => "Zstandard archive",
        "7z" => "7-Zip archive",
        "rar" => "RAR archive",
        "deb" => "Debian package",
        "rpm" => "RPM package",
        "jar" => "Java archive",
        "iso" | "img" => "Disk image",
        "dmg" => "Apple disk image",
        "qcow2" => "QEMU disk image",
        "ttf" => "TrueType font",
        "otf" => "OpenType font",
        "woff" | "woff2" => "Web font",
        "doc" | "docx" => "Word document",
        "odt" => "OpenDocument text",
        "rtf" => "Rich Text document",
        "epub" => "EPUB book",
        "xls" | "xlsx" => "Excel spreadsheet",
        "ods" => "OpenDocument spreadsheet",
        "csv" => "CSV document",
        "ppt" | "pptx" => "PowerPoint presentation",
        "odp" => "OpenDocument presentation",
        "so" => "Shared library",
        "appimage" => "AppImage",
        "exe" => "Windows executable",
        "bin" => "Binary",
        _ => return None,
    };
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn make_entry(name: &str, is_dir: bool, size: u64, modified: i64, kind_label: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from("/tmp").join(name),
            kind: if is_dir {
                FileKind::Directory
            } else {
                FileKind::Regular
            },
            is_dir,
            is_symlink: false,
            is_hidden: name.starts_with('.'),
            is_executable: false,
            is_writable: true,
            size,
            modified_secs: modified,
            created_secs: 0,
            accessed_secs: 0,
            mime_type: String::new(),
            kind_label: kind_label.to_string(),
            icon_name: String::new(),
            tags: Vec::new(),
            children_count: None,
            symlink_target: None,
        }
    }

    #[test]
    fn natural_cmp_orders_numbers_without_overflow() {
        assert_eq!(natural_cmp("file 2.txt", "file 10.txt"), Ordering::Less);
        assert_eq!(natural_cmp("File 10.txt", "file 2.txt"), Ordering::Greater);
        assert_eq!(natural_cmp("alpha", "BETA"), Ordering::Less);
        assert_eq!(
            natural_cmp(
                "img99999999999999999999999999999999999999.png",
                "img100000000000000000000000000000000000000.png"
            ),
            Ordering::Less
        );
        assert_eq!(natural_cmp("01", "1"), Ordering::Less);
        assert_eq!(natural_cmp("01b", "1a"), Ordering::Greater);
        assert_eq!(natural_cmp("item2", "item2"), Ordering::Equal);
    }

    #[test]
    fn sort_entries_honors_folders_first_and_keys() {
        let mut entries = vec![
            make_entry("file 10.txt", false, 50, 100, "Plain Text"),
            make_entry("file 2.txt", false, 300, 200, "Archive"),
            make_entry("zeta", true, 0, 50, "Folder"),
            make_entry("alpha", true, 0, 300, "Folder"),
        ];

        sort_entries(&mut entries, &SortOptions::default());
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "zeta", "file 2.txt", "file 10.txt"]);

        let desc_size = SortOptions {
            key: SortKey::Size,
            order: SortOrder::Descending,
            folders_first: true,
            show_hidden: false,
        };
        sort_entries(&mut entries, &desc_size);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "zeta", "file 2.txt", "file 10.txt"]);

        let no_folders_first = SortOptions {
            key: SortKey::Name,
            order: SortOrder::Descending,
            folders_first: false,
            show_hidden: false,
        };
        sort_entries(&mut entries, &no_folders_first);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["zeta", "file 10.txt", "file 2.txt", "alpha"]);
    }

    #[test]
    fn format_size_matches_decimal_finder_units() {
        assert_eq!(format_size_with_lang(false, 0), "Zero bytes");
        assert_eq!(format_size_with_lang(true, 0), "0 バイト");
        assert_eq!(format_size_with_lang(false, 1), "1 byte");
        assert_eq!(format_size_with_lang(false, 512), "512 bytes");
        assert_eq!(format_size_with_lang(true, 512), "512 バイト");
        assert_eq!(format_size_with_lang(false, 12_300), "12 KB");
        assert_eq!(format_size_with_lang(false, 1_500_000), "1.5 MB");
        assert_eq!(format_size_with_lang(false, 2_500_000_000), "2.50 GB");
    }

    #[test]
    fn format_timestamp_handles_today_yesterday_and_older() {
        let now = Local.with_ymd_and_hms(2026, 12, 8, 15, 30, 0).unwrap();
        let today = Local.with_ymd_and_hms(2026, 12, 8, 9, 5, 0).unwrap().timestamp();
        let yest = Local.with_ymd_and_hms(2026, 12, 7, 18, 45, 0).unwrap().timestamp();
        let older = Local.with_ymd_and_hms(2026, 10, 3, 7, 12, 0).unwrap().timestamp();

        assert_eq!(format_timestamp_with_lang(false, today, now), "Today at 09:05");
        assert_eq!(format_timestamp_with_lang(true, today, now), "今日 09:05");
        assert_eq!(
            format_timestamp_with_lang(false, yest, now),
            "Yesterday at 18:45"
        );
        assert_eq!(format_timestamp_with_lang(true, yest, now), "昨日 18:45");
        assert_eq!(
            format_timestamp_with_lang(false, older, now),
            "3 Oct 2026 at 07:12"
        );
        assert_eq!(
            format_timestamp_with_lang(true, older, now),
            "2026年10月03日 07:12"
        );
        assert_eq!(format_timestamp_with_lang(false, 0, now), "--");
    }

    #[test]
    fn filesystem_free_bytes_queries_root_or_temp() {
        let free = filesystem_free_bytes(Path::new("/"));
        assert!(free.is_some());
        assert!(filesystem_free_bytes(Path::new("/nonexistent_finder_path_12345")).is_none());
    }
}
