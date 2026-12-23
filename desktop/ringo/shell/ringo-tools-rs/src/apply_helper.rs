//! Runtime helpers called by `apply-ringo-desktop`.
//! Replaces the 4 inline Python scripts in `desktop/ringo/ui/apply.nix`.

use std::fs;
use std::path::Path;

const FILES_RS_DESKTOP: &str = "org.ringo.FilesRs.desktop";
const LEGACY_DIR: &[&str] = &[
    "org.ringo.Finder.desktop",
    "io.github.egely1337.Mayonnaise.Finder.desktop",
    "org.gnome.Nautilus.desktop",
    "nautilus.desktop",
    "thunar.desktop",
];
const LEGACY_TRASH: &[&str] = &[
    "org.ringo.Finder.desktop",
    "io.github.egely1337.Mayonnaise.Finder.desktop",
    "org.gnome.Nautilus.desktop",
    "nautilus.desktop",
];

fn write_atomic_text(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }
    let tmp = path.with_file_name(format!(
        "{}.tmp",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
    ));
    fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(())
}

/// Port of `apply.nix:295-380`: ensure `inode/directory` and
/// `x-scheme-handler/trash` point to `org.ringo.FilesRs.desktop` when unset or
/// still pointing at legacy Finder/Nautilus/Thunar.
pub fn ensure_files_rs_mimeapps(path: &Path) -> Result<bool, String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Ok(false);
        }
    }
    let mut lines: Vec<String> = match fs::read_to_string(path) {
        Ok(s) => s.lines().map(|l| l.to_string()).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };

    let mut section: Option<String> = None;
    let mut default_header: Option<usize> = None;
    let mut default_end: usize = 0;
    let mut dir_idx: Option<usize> = None;
    let mut dir_val: Option<String> = None;
    let mut trash_idx: Option<usize> = None;
    let mut trash_val: Option<String> = None;

    for (idx, line) in lines.iter().enumerate() {
        let text = line.trim();
        if text.starts_with('[') && text.ends_with(']') {
            let sec = &text[1..text.len() - 1];
            section = Some(sec.to_string());
            if sec == "Default Applications" {
                default_header = Some(idx);
                default_end = idx + 1;
            }
            continue;
        }
        if section.as_deref() == Some("Default Applications") {
            if !text.is_empty() {
                default_end = idx + 1;
            }
            if !text.starts_with('#') {
                if let Some((k, v)) = text.split_once('=') {
                    let key = k.trim();
                    let val_clean = v.trim().trim_end_matches(';').to_string();
                    if key == "inode/directory" {
                        dir_idx = Some(idx);
                        dir_val = Some(val_clean);
                    } else if key == "x-scheme-handler/trash" {
                        trash_idx = Some(idx);
                        trash_val = Some(val_clean);
                    }
                }
            }
        }
    }

    let mut changed = false;
    if default_header.is_none() {
        let mut new_block = vec![
            "[Default Applications]".to_string(),
            format!("inode/directory={FILES_RS_DESKTOP}"),
            format!("x-scheme-handler/trash={FILES_RS_DESKTOP}"),
        ];
        if !lines.is_empty() {
            new_block.push(String::new());
        }
        new_block.extend(lines);
        lines = new_block;
        changed = true;
    } else {
        match dir_idx {
            None => {
                lines.insert(default_end, format!("inode/directory={FILES_RS_DESKTOP}"));
                default_end += 1;
                changed = true;
            }
            Some(idx) if dir_val.as_deref().is_some_and(|v| LEGACY_DIR.contains(&v)) => {
                lines[idx] = format!("inode/directory={FILES_RS_DESKTOP}");
                changed = true;
            }
            _ => {}
        }

        match trash_idx {
            None => {
                lines.insert(
                    default_end,
                    format!("x-scheme-handler/trash={FILES_RS_DESKTOP}"),
                );
                changed = true;
            }
            Some(idx) if trash_val.as_deref().is_some_and(|v| LEGACY_TRASH.contains(&v)) => {
                lines[idx] = format!("x-scheme-handler/trash={FILES_RS_DESKTOP}");
                changed = true;
            }
            _ => {}
        }
    }

    if changed {
        write_atomic_text(path, &format!("{}\n", lines.join("\n")))?;
    }
    Ok(changed)
}

/// Port of `apply.nix:394-412`: parse a GVariant string array (with optional
/// `@as ` prefix), append missing shortcuts, and format as a Python/GVariant
/// single-quoted string list.
pub fn merge_custom_keybindings(existing: &str, additions: &[&str]) -> String {
    let mut values = parse_gvariant_string_list(existing).unwrap_or_default();
    for shortcut in additions {
        if !values.iter().any(|v| v == shortcut) {
            values.push((*shortcut).to_string());
        }
    }
    let formatted: Vec<String> = values
        .iter()
        .map(|s| {
            let mut q = String::with_capacity(s.len() + 2);
            q.push('\'');
            for ch in s.chars() {
                match ch {
                    '\\' => q.push_str("\\\\"),
                    '\'' => q.push_str("\\'"),
                    _ => q.push(ch),
                }
            }
            q.push('\'');
            q
        })
        .collect();
    format!("[{}]", formatted.join(", "))
}

fn parse_gvariant_string_list(raw: &str) -> Option<Vec<String>> {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("@as ") {
        s = rest.trim_start();
    }
    if !(s.starts_with('[') && s.ends_with(']')) {
        return None;
    }
    let inner = s[1..s.len() - 1].trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let mut items = Vec::new();
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let quote = chars[i];
        if quote != '\'' && quote != '"' {
            return None;
        }
        i += 1;
        let mut val = String::new();
        let mut closed = false;
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' && i + 1 < chars.len() {
                val.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == quote {
                closed = true;
                i += 1;
                break;
            }
            val.push(c);
            i += 1;
        }
        if !closed {
            return None;
        }
        items.push(val);
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i < chars.len() && chars[i] != ',' {
            return None;
        }
    }
    Some(items)
}

/// Port of `apply.nix:455-496`: add an entry to `[Context] filesystems=` in a
/// Flatpak global overrides file unless an entry for the same target path
/// (ignoring `!` and `:mode`) already exists.
pub fn add_flatpak_global_fs(path: &Path, entry: &str) -> Result<bool, String> {
    let target = entry.split_once(':').map_or(entry, |(a, _)| a);
    let mut lines: Vec<String> = match fs::read_to_string(path) {
        Ok(s) => s.lines().map(|l| l.to_string()).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };

    let mut section: Option<String> = None;
    let mut context_end: Option<usize> = None;
    let mut updated_existing = false;

    for idx in 0..lines.len() {
        let text = lines[idx].trim().to_string();
        if text.starts_with('[') && text.ends_with(']') {
            let sec = &text[1..text.len() - 1];
            section = Some(sec.to_string());
            if sec == "Context" {
                context_end = Some(idx + 1);
            }
            continue;
        }
        if section.as_deref() != Some("Context") {
            continue;
        }
        context_end = Some(idx + 1);
        if let Some(rest) = text.strip_prefix("filesystems=") {
            let mut items: Vec<String> = rest
                .split(';')
                .filter(|item| !item.is_empty())
                .map(|s| s.to_string())
                .collect();
            if items.iter().any(|item| {
                let stripped = item.trim_start_matches('!');
                let t = stripped.split_once(':').map_or(stripped, |(a, _)| a);
                t == target
            }) {
                return Ok(false);
            }
            items.push(entry.to_string());
            lines[idx] = format!("filesystems={};", items.join(";"));
            updated_existing = true;
            break;
        }
    }

    if !updated_existing {
        match context_end {
            None => {
                let mut head = vec![
                    "[Context]".to_string(),
                    format!("filesystems={entry};"),
                    String::new(),
                ];
                head.extend(lines);
                lines = head;
            }
            Some(pos) => {
                lines.insert(pos, format!("filesystems={entry};"));
            }
        }
    }

    write_atomic_text(path, &format!("{}\n", lines.join("\n")))?;
    Ok(true)
}

/// Port of `apply.nix:790-855`: add `!wayland;x11;` to `[Context] sockets=`
/// and `QT_QPA_PLATFORM=xcb` to `[Environment]` if the user has not already
/// configured any `wayland`/`x11`/`fallback-x11` socket preference.
pub fn force_flatpak_x11(path: &Path) -> Result<bool, String> {
    let orig = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut lines: Vec<String> = orig.lines().map(|l| l.to_string()).collect();

    let find = |lines: &[String], section: &str, key: &str| {
        let mut current: Option<String> = None;
        let mut header: Option<usize> = None;
        let mut found: Option<usize> = None;
        let mut end: Option<usize> = None;
        for (idx, line) in lines.iter().enumerate() {
            let text = line.trim();
            if text.starts_with('[') && text.ends_with(']') {
                if current.as_deref() == Some(section) {
                    break;
                }
                let sec = &text[1..text.len() - 1];
                current = Some(sec.to_string());
                if sec == section {
                    header = Some(idx);
                    end = Some(idx + 1);
                }
                continue;
            }
            if current.as_deref() == Some(section) {
                if !text.is_empty() {
                    end = Some(idx + 1);
                }
                if let Some((k, _)) = text.split_once('=') {
                    if k.trim() == key {
                        found = Some(idx);
                    }
                }
            }
        }
        (header, found, end)
    };

    let put = |lines: &mut Vec<String>, section: &str, key: &str, value: &str| {
        let (header, found, end) = find(lines, section, key);
        if let Some(idx) = found {
            lines[idx] = format!("{key}={value}");
        } else if let Some(pos) = end {
            if header.is_some() {
                lines.insert(pos, format!("{key}={value}"));
            }
        } else {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{section}]"));
            lines.push(format!("{key}={value}"));
        }
    };

    let (_, found_sockets, _) = find(&lines, "Context", "sockets");
    let sockets: Vec<String> = match found_sockets {
        None => Vec::new(),
        Some(idx) => lines[idx]
            .split_once('=')
            .map(|(_, v)| {
                v.split(';')
                    .filter(|item| !item.is_empty())
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default(),
    };
    if sockets.iter().any(|item| {
        matches!(
            item.trim_start_matches('!'),
            "wayland" | "x11" | "fallback-x11"
        )
    }) {
        return Ok(false);
    }

    let mut new_sockets = sockets;
    new_sockets.push("!wayland".to_string());
    new_sockets.push("x11".to_string());
    put(
        &mut lines,
        "Context",
        "sockets",
        &format!("{};", new_sockets.join(";")),
    );
    if find(&lines, "Environment", "QT_QPA_PLATFORM").1.is_none() {
        put(&mut lines, "Environment", "QT_QPA_PLATFORM", "xcb");
    }

    let text = format!("{}\n", lines.join("\n"));
    if fs::read_to_string(path).ok().as_deref() == Some(text.as_str()) {
        return Ok(false);
    }
    write_atomic_text(path, &text)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mimeapps_updates_legacy_and_creates_when_missing() {
        let td = tempfile::tempdir().unwrap();
        let p = td.path().join("mimeapps.list");
        assert!(ensure_files_rs_mimeapps(&p).unwrap());
        let txt = fs::read_to_string(&p).unwrap();
        assert!(txt.contains("inode/directory=org.ringo.FilesRs.desktop"));
        assert!(txt.contains("x-scheme-handler/trash=org.ringo.FilesRs.desktop"));
        assert!(!ensure_files_rs_mimeapps(&p).unwrap());

        fs::write(
            &p,
            "[Default Applications]\ninode/directory=org.gnome.Nautilus.desktop;\n",
        )
        .unwrap();
        assert!(ensure_files_rs_mimeapps(&p).unwrap());
        let txt2 = fs::read_to_string(&p).unwrap();
        assert!(txt2.contains("inode/directory=org.ringo.FilesRs.desktop"));
        assert!(txt2.contains("x-scheme-handler/trash=org.ringo.FilesRs.desktop"));

        // Legacy org.ringo.Finder.desktop upgrades to org.ringo.FilesRs.desktop
        fs::write(
            &p,
            "[Default Applications]\ninode/directory=org.ringo.Finder.desktop\nx-scheme-handler/trash=org.ringo.Finder.desktop\n",
        )
        .unwrap();
        assert!(ensure_files_rs_mimeapps(&p).unwrap());
        let txt3 = fs::read_to_string(&p).unwrap();
        assert!(txt3.contains("inode/directory=org.ringo.FilesRs.desktop"));
        assert!(txt3.contains("x-scheme-handler/trash=org.ringo.FilesRs.desktop"));

        // User choice is preserved
        fs::write(
            &p,
            "[Default Applications]\ninode/directory=custom.desktop\nx-scheme-handler/trash=custom.desktop\n",
        )
        .unwrap();
        assert!(!ensure_files_rs_mimeapps(&p).unwrap());
    }

    #[test]
    fn merge_keybindings_handles_empty_as_and_duplicates() {
        assert_eq!(
            merge_custom_keybindings("@as []", &["/a/", "/b/"]),
            "['/a/', '/b/']"
        );
        assert_eq!(
            merge_custom_keybindings("['/x/', '/a/']", &["/a/", "/b/"]),
            "['/x/', '/a/', '/b/']"
        );
        assert_eq!(
            merge_custom_keybindings("not-a-list", &["/a/"]),
            "['/a/']"
        );
    }

    #[test]
    fn flatpak_global_fs_respects_existing_and_bang() {
        let td = tempfile::tempdir().unwrap();
        let p = td.path().join("global");
        assert!(add_flatpak_global_fs(&p, "xdg-data/color-schemes:ro").unwrap());
        assert!(!add_flatpak_global_fs(&p, "xdg-data/color-schemes:ro").unwrap());
        assert!(add_flatpak_global_fs(&p, "xdg-data/themes:ro").unwrap());
        let txt = fs::read_to_string(&p).unwrap();
        assert!(txt.contains("filesystems=xdg-data/color-schemes:ro;xdg-data/themes:ro;"));

        fs::write(&p, "[Context]\nfilesystems=!xdg-data/themes;\n").unwrap();
        assert!(!add_flatpak_global_fs(&p, "xdg-data/themes:ro").unwrap());
    }

    #[test]
    fn flatpak_x11_adds_when_unset_and_respects_user_choice() {
        let td = tempfile::tempdir().unwrap();
        let p = td.path().join("org.kde.kdenlive");
        assert!(force_flatpak_x11(&p).unwrap());
        let txt = fs::read_to_string(&p).unwrap();
        assert!(txt.contains("sockets=!wayland;x11;"));
        assert!(txt.contains("QT_QPA_PLATFORM=xcb"));
        assert!(!force_flatpak_x11(&p).unwrap());

        fs::write(&p, "[Context]\nsockets=!x11;!fallback-x11;\n").unwrap();
        assert!(!force_flatpak_x11(&p).unwrap());
    }
}
