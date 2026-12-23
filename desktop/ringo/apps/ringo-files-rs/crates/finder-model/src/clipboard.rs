use std::path::PathBuf;

use crate::places::{path_to_file_uri, uri_to_local_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardMode {
    Copy,
    Cut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardPayload {
    pub mode: ClipboardMode,
    pub paths: Vec<PathBuf>,
}

/// Formats `payload` in `x-special/gnome-copied-files` format (`copy\nfile:///...`).
pub fn format_gnome_copied_files(payload: &ClipboardPayload) -> String {
    if payload.paths.is_empty() {
        return String::new();
    }
    let header = match payload.mode {
        ClipboardMode::Copy => "copy",
        ClipboardMode::Cut => "cut",
    };
    let mut out = String::from(header);
    for path in &payload.paths {
        out.push('\n');
        out.push_str(&path_to_file_uri(path));
    }
    out
}

/// Parses `x-special/gnome-copied-files` text into a [`ClipboardPayload`].
pub fn parse_gnome_copied_files(text: &str) -> Option<ClipboardPayload> {
    let mut lines = text.lines();
    let header = lines.next()?.trim_end_matches('\r').trim();
    let mode = match header {
        "copy" => ClipboardMode::Copy,
        "cut" => ClipboardMode::Cut,
        _ => return None,
    };

    let rest = lines.collect::<Vec<_>>().join("\n");
    let paths = parse_uri_list(&rest);
    if paths.is_empty() {
        return None;
    }
    Some(ClipboardPayload { mode, paths })
}

/// Formats `paths` as a CRLF-terminated `text/uri-list` payload.
pub fn format_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        out.push_str(&path_to_file_uri(path));
        out.push_str("\r\n");
    }
    out
}

/// Parses a `text/uri-list` (or newline-separated local file URIs/paths) payload.
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') || line.contains('\0') {
            continue;
        }
        if line.starts_with("file://") {
            if let Some(path) = uri_to_local_path(line) {
                paths.push(path);
            }
        } else if let Some(after_scheme) = line.strip_prefix("file:/") {
            let reconstructed = format!("file:///{after_scheme}");
            if let Some(path) = uri_to_local_path(&reconstructed) {
                paths.push(path);
            }
        } else if line.starts_with('/') {
            paths.push(PathBuf::from(line));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_list_and_gnome_copied_files_round_trip_with_special_chars() {
        let paths = vec![
            PathBuf::from("/tmp/hello world.txt"),
            PathBuf::from("/tmp/100% legit/日本語 ファイル.png"),
            PathBuf::from("/tmp/a#b&c"),
        ];

        let uri_list = format_uri_list(&paths);
        assert!(uri_list.contains("file:///tmp/hello%20world.txt\r\n"));
        assert!(uri_list.contains("file:///tmp/100%25%20legit/"));
        assert!(uri_list.contains("file:///tmp/a%23b%26c\r\n"));
        assert_eq!(parse_uri_list(&uri_list), paths);

        // Comments, blank lines, and remote URIs are ignored safely.
        let messy = "# comment\r\n\r\nfile:///tmp/one%20two\r\nsftp://host/remote\r\nfile://otherhost/bad\r\nfile://localhost/tmp/three\r\n";
        assert_eq!(
            parse_uri_list(messy),
            vec![PathBuf::from("/tmp/one two"), PathBuf::from("/tmp/three")]
        );

        let payload = ClipboardPayload {
            mode: ClipboardMode::Cut,
            paths: paths.clone(),
        };
        let encoded = format_gnome_copied_files(&payload);
        assert!(encoded.starts_with("cut\n"));
        assert_eq!(parse_gnome_copied_files(&encoded), Some(payload));

        assert_eq!(parse_gnome_copied_files("invalid\nfile:///tmp/a"), None);
        assert_eq!(parse_gnome_copied_files("copy\n"), None);
        assert_eq!(
            format_gnome_copied_files(&ClipboardPayload {
                mode: ClipboardMode::Copy,
                paths: Vec::new()
            }),
            ""
        );
    }
}
