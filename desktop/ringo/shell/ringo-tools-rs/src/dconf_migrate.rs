//! Idempotent, backed-up dconf & user-config migrator from legacy GNOME/Pulsar
//! to Ringo. Replaces `desktop/ringo/ui/scripts/ringo-dconf-migrate.py`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub type DconfDump = BTreeMap<String, BTreeMap<String, String>>;

pub const EXTENSION_MIGRATIONS: &[(&str, &str)] = &[
    (
        "/org/gnome/shell/extensions/macos-desktop/widgets",
        "/org/ringo/shell/extensions/desktop/widgets",
    ),
    (
        "/org/gnome/shell/extensions/macos-desktop",
        "/org/ringo/shell/extensions/desktop",
    ),
    (
        "/org/gnome/shell/extensions/dash-to-dock",
        "/org/ringo/shell/extensions/dock",
    ),
    (
        "/org/gnome/shell/extensions/liquid-glass",
        "/org/ringo/shell/extensions/liquid-glass",
    ),
    (
        "/org/gnome/shell/extensions/global-menu",
        "/org/ringo/shell/extensions/global-menu",
    ),
    (
        "/org/gnome/shell/extensions/shotzy",
        "/org/ringo/shell/extensions/circle-to-search",
    ),
    (
        "/org/gnome/shell/extensions/ding",
        "/org/ringo/shell/extensions/desktop-icons",
    ),
    (
        "/org/gnome/shell/extensions/macos-control-centre-lg/layout",
        "/org/ringo/shell/extensions/control-center/layout",
    ),
    (
        "/org/gnome/shell/extensions/fullscreen-space",
        "/org/ringo/shell/extensions/fullscreen-space",
    ),
    (
        "/org/gnome/shell/extensions/nixos-panel-button",
        "/org/ringo/shell/extensions/panel-button",
    ),
    (
        "/org/gnome/shell/extensions/appindicator",
        "/org/ringo/shell/extensions/appindicator",
    ),
    (
        "/org/gnome/shell/extensions/blur-my-shell",
        "/org/ringo/shell/extensions/blur",
    ),
    (
        "/org/gnome/shell/extensions/tiling-assistant",
        "/org/ringo/shell/extensions/tiling",
    ),
];

pub const LEGACY_RESET_PATHS: &[&str] = &[
    "/org/gnome/shell/extensions/macos-desktop/",
    "/org/gnome/shell/extensions/dash-to-dock/",
    "/org/gnome/shell/extensions/liquid-glass/",
    "/org/gnome/shell/extensions/global-menu/",
    "/org/gnome/shell/extensions/shotzy/",
    "/org/gnome/shell/extensions/ding/",
    "/org/gnome/shell/extensions/macos-control-centre-lg/",
    "/org/gnome/shell/extensions/fullscreen-space/",
    "/org/gnome/shell/extensions/nixos-panel-button/",
    "/org/gnome/shell/extensions/appindicator/",
    "/org/gnome/shell/extensions/blur-my-shell/",
    "/org/gnome/shell/extensions/tiling-assistant/",
];

pub const LEGACY_FINDER: &str = "io.github.egely1337.Mayonnaise.Finder.desktop";
pub const LEGACY_RINGO_FINDER: &str = "org.ringo.Finder.desktop";
pub const RINGO_FILES_RS: &str = "org.ringo.FilesRs.desktop";

fn run_dconf(args: &[&str], input: Option<&str>, check: bool) -> Result<String, String> {
    let mut cmd = Command::new("dconf");
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to execute dconf {}: {e}", args.join(" ")))?;
    if let Some(text) = input {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| format!("failed to write to dconf stdin: {e}"))?;
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for dconf: {e}"))?;
    if check && !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "dconf {} failed ({}): {}",
            args.join(" "),
            output.status,
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn parse_dconf_dump(dump_text: &str) -> DconfDump {
    let mut data: DconfDump = BTreeMap::new();
    let mut current: Option<String> = None;
    for raw in dump_text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim_matches('/');
            let abs = if sec.is_empty() {
                "/".to_string()
            } else {
                format!("/{sec}")
            };
            data.entry(abs.clone()).or_default();
            current = Some(abs);
            continue;
        }
        if let (Some(ref sec), Some((k, v))) = (&current, line.split_once('=')) {
            data.entry(sec.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    data
}

pub fn format_dconf_dump(data: &DconfDump) -> String {
    let mut blocks = Vec::new();
    for (path, items) in data {
        if items.is_empty() {
            continue;
        }
        let header = path.trim_matches('/');
        let mut lines = vec![format!("[{header}]")];
        for (k, v) in items {
            lines.push(format!("{k}={v}"));
        }
        blocks.push(lines.join("\n"));
    }
    if blocks.is_empty() {
        String::new()
    } else {
        format!("{}\n", blocks.join("\n\n"))
    }
}

fn unquote_single(val: &str) -> Option<&str> {
    if val.len() >= 2 && val.starts_with('\'') && val.ends_with('\'') {
        Some(&val[1..val.len() - 1])
    } else {
        None
    }
}

pub fn map_gtk_theme(val: &str) -> Option<String> {
    let name = unquote_single(val)?;
    if name == "WhiteSur-Dark" {
        return Some("'Ringo-Dark'".to_string());
    }
    if name == "WhiteSur-Light" {
        return Some("'Ringo-Light'".to_string());
    }
    for (prefix, new_prefix) in [
        ("WhiteSur-Dark-macOS", "Ringo-Dark"),
        ("WhiteSur-Light-macOS", "Ringo-Light"),
    ] {
        if name == prefix || name.starts_with(&format!("{prefix}-matugen-")) {
            return Some(format!("'{new_prefix}'"));
        }
        if let Some(rest) = name.strip_prefix(prefix) {
            if rest.starts_with('-') {
                return Some(format!("'{new_prefix}{rest}'"));
            }
        }
    }
    None
}

pub fn map_icon_theme(val: &str) -> Option<String> {
    let name = unquote_single(val)?;
    let exact = match name {
        "WhiteSur-dark" | "MacTahoe-blue-dark" => Some("Ringo-Icons-Dark"),
        "WhiteSur" | "MacTahoe-blue-light" => Some("Ringo-Icons-Light"),
        "MacTahoe-blue" => Some("Ringo-Icons-Base"),
        _ => None,
    };
    if let Some(mapped) = exact {
        return Some(format!("'{mapped}'"));
    }
    if name.starts_with("WhiteSur-Dark-macOS-matugen-") {
        return Some("'Ringo-Icons-Dark'".to_string());
    }
    if name.starts_with("WhiteSur-Light-macOS-matugen-") {
        return Some("'Ringo-Icons-Light'".to_string());
    }
    if let Some(suffix) = name.strip_prefix("WhiteSur-Dark-macOS-") {
        return Some(format!("'Ringo-Dark-{suffix}'"));
    }
    if let Some(suffix) = name.strip_prefix("WhiteSur-Light-macOS-") {
        return Some(format!("'Ringo-Light-{suffix}'"));
    }
    None
}

pub fn map_cursor_theme(val: &str) -> Option<String> {
    match val {
        "'MacTahoe-dark'" | "'WhiteSur-cursors'" => Some("'Ringo-Cursor-Dark'".to_string()),
        "'MacTahoe'" => Some("'Ringo-Cursor-Light'".to_string()),
        _ => None,
    }
}

pub fn map_sound_theme(val: &str) -> Option<String> {
    if val == "'bigsur'" {
        Some("'ringo'".to_string())
    } else {
        None
    }
}

pub fn map_wallpaper(val: &str) -> Option<String> {
    let uri = unquote_single(val)?;
    if !uri.starts_with("file:///run/current-system/sw/share/backgrounds/") {
        return None;
    }
    const RINGO_DEFAULT_WP: &str = "ringo-wallpapers/lofi-boy-landscape-3840x2160-15195.jpg";
    for old in [
        "pulsar-os-tahoe.png",
        "ringo-tahoe.png",
        "MacTahoe/MacTahoe-day.jpeg",
        "MacTahoe/MacTahoe-night.jpeg",
        "Ringo/Ringo-day.jpeg",
        "Ringo/Ringo-night.jpeg",
    ] {
        if let Some(prefix) = uri.strip_suffix(old) {
            return Some(format!("'{prefix}{RINGO_DEFAULT_WP}'"));
        }
    }
    None
}

pub fn has_legacy_state(full_dump: &DconfDump) -> bool {
    for path in full_dump.keys() {
        for (old_prefix, _) in EXTENSION_MIGRATIONS {
            if path == *old_prefix || path.starts_with(&format!("{old_prefix}/")) {
                return true;
            }
        }
    }
    if let Some(iface) = full_dump.get("/org/gnome/desktop/interface") {
        if iface.get("gtk-theme").and_then(|v| map_gtk_theme(v)).is_some()
            || iface.get("icon-theme").and_then(|v| map_icon_theme(v)).is_some()
            || iface.get("cursor-theme").and_then(|v| map_cursor_theme(v)).is_some()
        {
            return true;
        }
    }
    if let Some(snd) = full_dump.get("/org/gnome/desktop/sound") {
        if snd.get("theme-name").and_then(|v| map_sound_theme(v)).is_some() {
            return true;
        }
    }
    if let Some(bg) = full_dump.get("/org/gnome/desktop/background") {
        if bg.get("picture-uri").and_then(|v| map_wallpaper(v)).is_some()
            || bg
                .get("picture-uri-dark")
                .and_then(|v| map_wallpaper(v))
                .is_some()
        {
            return true;
        }
    }
    if let Some(shell) = full_dump.get("/org/gnome/shell") {
        if shell
            .get("favorite-apps")
            .is_some_and(|v| v.contains(LEGACY_FINDER) || v.contains(LEGACY_RINGO_FINDER))
            || shell
                .get("app-picker-layout")
                .is_some_and(|v| v.contains(LEGACY_FINDER) || v.contains(LEGACY_RINGO_FINDER))
        {
            return true;
        }
    }
    false
}

pub fn build_migration_payload(full_dump: &DconfDump) -> DconfDump {
    let mut payload: DconfDump = BTreeMap::new();

    for (path, items) in full_dump {
        for (old_prefix, new_prefix) in EXTENSION_MIGRATIONS {
            if path == *old_prefix || path.starts_with(&format!("{old_prefix}/")) {
                let suffix = &path[old_prefix.len()..];
                let dst = format!("{new_prefix}{suffix}");
                let existing = full_dump.get(&dst);
                for (key, value) in items {
                    if existing.is_some_and(|m| m.contains_key(key)) {
                        continue;
                    }
                    payload
                        .entry(dst.clone())
                        .or_default()
                        .insert(key.clone(), value.clone());
                }
                break;
            }
        }
    }

    if let Some(iface) = full_dump.get("/org/gnome/desktop/interface") {
        let pairs: [(&str, fn(&str) -> Option<String>); 3] = [
            ("gtk-theme", map_gtk_theme),
            ("icon-theme", map_icon_theme),
            ("cursor-theme", map_cursor_theme),
        ];
        for (key, mapper) in pairs {
            if let Some(mapped) = iface.get(key).and_then(|v| mapper(v)) {
                payload
                    .entry("/org/gnome/desktop/interface".to_string())
                    .or_default()
                    .insert(key.to_string(), mapped);
            }
        }
    }

    if let Some(snd) = full_dump.get("/org/gnome/desktop/sound") {
        if let Some(mapped) = snd.get("theme-name").and_then(|v| map_sound_theme(v)) {
            payload
                .entry("/org/gnome/desktop/sound".to_string())
                .or_default()
                .insert("theme-name".to_string(), mapped);
        }
    }

    if let Some(bg) = full_dump.get("/org/gnome/desktop/background") {
        for key in ["picture-uri", "picture-uri-dark"] {
            if let Some(mapped) = bg.get(key).and_then(|v| map_wallpaper(v)) {
                payload
                    .entry("/org/gnome/desktop/background".to_string())
                    .or_default()
                    .insert(key.to_string(), mapped);
            }
        }
    }

    if let Some(shell) = full_dump.get("/org/gnome/shell") {
        for key in ["favorite-apps", "app-picker-layout"] {
            if let Some(val) = shell.get(key) {
                let updated = val
                    .replace(LEGACY_FINDER, RINGO_FILES_RS)
                    .replace(LEGACY_RINGO_FINDER, RINGO_FILES_RS);
                if updated != *val {
                    payload
                        .entry("/org/gnome/shell".to_string())
                        .or_default()
                        .insert(key.to_string(), updated);
                }
            }
        }
    }

    payload
}

pub fn migrate_mimeapps(config_home: &Path) -> Result<bool, String> {
    let mimeapps = config_home.join("mimeapps.list");
    let Ok(meta) = fs::symlink_metadata(&mimeapps) else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(false);
    }
    let orig = fs::read_to_string(&mimeapps)
        .map_err(|e| format!("{}: {e}", mimeapps.display()))?;
    let updated = orig
        .replace(LEGACY_FINDER, RINGO_FILES_RS)
        .replace(LEGACY_RINGO_FINDER, RINGO_FILES_RS);
    if updated != orig {
        let tmp = config_home.join("mimeapps.list.ringo-tmp");
        fs::write(&tmp, updated).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, &mimeapps).map_err(|e| format!("{}: {e}", mimeapps.display()))?;
        return Ok(true);
    }
    Ok(false)
}

pub fn cleanup_legacy_managed_themes(data_home: &Path, home: &Path) -> usize {
    let mut removed = 0;
    let markers = [".nixos-macos-theme", ".nixos-macos-accent"];
    let roots = [
        data_home.join("themes"),
        data_home.join("icons"),
        home.join(".themes"),
        home.join(".icons"),
    ];
    for base in roots {
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if markers.iter().any(|m| path.join(m).exists()) {
                let _ = fs::remove_dir_all(&path);
                removed += 1;
            }
        }
    }
    removed
}

fn format_local_timestamp() -> String {
    unsafe {
        let now: libc::time_t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

pub fn run_migrate() -> Result<(), String> {
    let home = std::env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let data_home = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let state_home = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"));

    let state_dir = state_home.join("ringo");
    let marker = state_dir.join("dconf-migration-v1.done");
    if marker.exists() {
        return Ok(());
    }

    let raw_dump = run_dconf(&["dump", "/"], None, true)?;
    let full_dump = parse_dconf_dump(&raw_dump);
    fs::create_dir_all(&state_dir).map_err(|e| format!("{}: {e}", state_dir.display()))?;

    if has_legacy_state(&full_dump) {
        let stamp = format_local_timestamp();
        let backup_path = state_dir.join(format!("pre-ringo-dconf-backup-{stamp}.ini"));
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&backup_path)
            .map_err(|e| format!("{}: {e}", backup_path.display()))?;
        f.write_all(raw_dump.as_bytes())
            .map_err(|e| format!("{}: {e}", backup_path.display()))?;
        drop(f);

        let meta = fs::metadata(&backup_path)
            .map_err(|e| format!("{}: {e}", backup_path.display()))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err("backup failed or empty; aborting migration".to_string());
        }

        let payload = build_migration_payload(&full_dump);
        let ini_payload = format_dconf_dump(&payload);
        if !ini_payload.is_empty() {
            run_dconf(&["load", "/"], Some(&ini_payload), true)?;
        }

        for old_branch in LEGACY_RESET_PATHS {
            let trimmed = old_branch.trim_end_matches('/');
            if full_dump
                .keys()
                .any(|p| p == trimmed || p.starts_with(*old_branch))
            {
                let _ = run_dconf(&["reset", "-f", old_branch], None, false);
            }
        }
    }

    migrate_mimeapps(&config_home)?;
    cleanup_legacy_managed_themes(&data_home, &home);
    fs::write(&marker, "migrated\n").map_err(|e| format!("{}: {e}", marker.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_install_no_legacy_state() {
        let dump = parse_dconf_dump(
            "[org/gnome/desktop/interface]\n\
color-scheme='prefer-dark'\n\
gtk-theme='Ringo-Dark'\n\
icon-theme='Ringo-Icons-Dark'\n",
        );
        assert!(!has_legacy_state(&dump));
        assert!(build_migration_payload(&dump).is_empty());
    }

    #[test]
    fn full_legacy_migration_and_custom_wallpaper_preservation() {
        let dump = parse_dconf_dump(
            "[org/gnome/desktop/interface]\n\
gtk-theme='WhiteSur-Dark-macOS-matugen-aac868cf'\n\
icon-theme='WhiteSur-Dark-macOS-matugen-aac868cf'\n\
cursor-theme='MacTahoe-dark'\n\
\n\
[org/gnome/desktop/sound]\n\
theme-name='bigsur'\n\
\n\
[org/gnome/desktop/background]\n\
picture-uri='file:///home/takeshi/.local/share/backgrounds/my-custom.jpeg'\n\
picture-uri-dark='file:///run/current-system/sw/share/backgrounds/pulsar-os-tahoe.png'\n\
\n\
[org/gnome/shell]\n\
favorite-apps=['io.github.egely1337.Mayonnaise.Finder.desktop', 'firefox.desktop']\n\
\n\
[org/gnome/shell/extensions/macos-desktop]\n\
glass-tint=0.42\n\
\n\
[org/gnome/shell/extensions/macos-desktop/widgets]\n\
widget-city='Tokyo'\n\
\n\
[org/gnome/shell/extensions/dash-to-dock]\n\
dock-position='BOTTOM'\n\
\n\
[org/gnome/shell/extensions/shotzy]\n\
hotkey=['<Super>s']\n\
\n\
[org/gnome/shell/extensions/ding]\n\
icon-size='small'\n\
\n\
[org/gnome/shell/extensions/macos-control-centre-lg/layout]\n\
columns=2\n\
\n\
[org/gnome/shell/extensions/blur-my-shell/panel]\n\
blur=true\n",
        );
        assert!(has_legacy_state(&dump));
        let payload = build_migration_payload(&dump);
        assert_eq!(payload["/org/gnome/desktop/interface"]["gtk-theme"], "'Ringo-Dark'");
        assert_eq!(
            payload["/org/gnome/desktop/interface"]["icon-theme"],
            "'Ringo-Icons-Dark'"
        );
        assert_eq!(
            payload["/org/gnome/desktop/interface"]["cursor-theme"],
            "'Ringo-Cursor-Dark'"
        );
        assert_eq!(payload["/org/gnome/desktop/sound"]["theme-name"], "'ringo'");
        assert!(!payload["/org/gnome/desktop/background"].contains_key("picture-uri"));
        assert_eq!(
            payload["/org/gnome/desktop/background"]["picture-uri-dark"],
            "'file:///run/current-system/sw/share/backgrounds/ringo-wallpapers/lofi-boy-landscape-3840x2160-15195.jpg'"
        );
        assert!(
            payload["/org/gnome/shell"]["favorite-apps"].contains(RINGO_FILES_RS)
        );
        assert!(
            !payload["/org/gnome/shell"]["favorite-apps"].contains(LEGACY_FINDER)
        );
        assert!(
            !payload["/org/gnome/shell"]["favorite-apps"].contains(LEGACY_RINGO_FINDER)
        );
        assert_eq!(
            payload["/org/ringo/shell/extensions/desktop"]["glass-tint"],
            "0.42"
        );
        assert_eq!(
            payload["/org/ringo/shell/extensions/desktop/widgets"]["widget-city"],
            "'Tokyo'"
        );
        assert_eq!(
            payload["/org/ringo/shell/extensions/dock"]["dock-position"],
            "'BOTTOM'"
        );
        assert_eq!(
            payload["/org/ringo/shell/extensions/circle-to-search"]["hotkey"],
            "['<Super>s']"
        );
        assert_eq!(
            payload["/org/ringo/shell/extensions/desktop-icons"]["icon-size"],
            "'small'"
        );
        assert_eq!(
            payload["/org/ringo/shell/extensions/control-center/layout"]["columns"],
            "2"
        );
        assert_eq!(
            payload["/org/ringo/shell/extensions/blur/panel"]["blur"],
            "true"
        );
    }

    #[test]
    fn existing_ringo_keys_are_never_overwritten() {
        let dump = parse_dconf_dump(
            "[org/gnome/shell/extensions/dash-to-dock]\n\
dock-position='LEFT'\n\
background-opacity=0.1\n\
\n\
[org/ringo/shell/extensions/dock]\n\
dock-position='BOTTOM'\n",
        );
        let payload = build_migration_payload(&dump);
        assert!(!payload["/org/ringo/shell/extensions/dock"].contains_key("dock-position"));
        assert_eq!(
            payload["/org/ringo/shell/extensions/dock"]["background-opacity"],
            "0.1"
        );
    }

    #[test]
    fn accent_theme_mapping_preserves_accent_suffix() {
        assert_eq!(
            map_gtk_theme("'WhiteSur-Light-macOS-purple'").as_deref(),
            Some("'Ringo-Light-purple'")
        );
        assert_eq!(
            map_icon_theme("'WhiteSur-Dark-macOS-green'").as_deref(),
            Some("'Ringo-Dark-green'")
        );
        assert_eq!(
            map_gtk_theme("'WhiteSur-Light-macOS-matugen-12345678'").as_deref(),
            Some("'Ringo-Light'")
        );
        assert_eq!(map_gtk_theme("'Adwaita'"), None);
    }

    #[test]
    fn mimeapps_and_legacy_theme_cleanup() {
        let td = tempfile::tempdir().unwrap();
        let cfg = td.path().join("config");
        let data = td.path().join("data");
        let home = td.path().join("home");
        fs::create_dir_all(&cfg).unwrap();
        fs::create_dir_all(data.join("themes/WhiteSur-Dark-macOS")).unwrap();
        fs::create_dir_all(data.join("themes/UserCustom")).unwrap();
        fs::write(data.join("themes/WhiteSur-Dark-macOS/.nixos-macos-theme"), "x").unwrap();
        let mime = cfg.join("mimeapps.list");
        fs::write(&mime, format!("inode/directory={LEGACY_FINDER}\n")).unwrap();

        assert!(migrate_mimeapps(&cfg).unwrap());
        assert!(fs::read_to_string(&mime).unwrap().contains(RINGO_FILES_RS));
        assert_eq!(cleanup_legacy_managed_themes(&data, &home), 1);
        assert!(!data.join("themes/WhiteSur-Dark-macOS").exists());
        assert!(data.join("themes/UserCustom").exists());
    }

    #[test]
    fn idempotent_end_to_end_with_mock_dconf() {
        use std::os::unix::fs::PermissionsExt;
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let mock_bin = root.join("bin");
        fs::create_dir_all(&mock_bin).unwrap();
        let db_file = root.join("dconf-db.ini");
        let log_file = root.join("dconf.log");
        fs::write(
            &db_file,
            "[org/gnome/shell/extensions/macos-desktop]\nglass-tint=0.33\n",
        )
        .unwrap();

        let mock_dconf = mock_bin.join("dconf");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$1\" = \"dump\" ]; then\n  cat '{}'\nelif [ \"$1\" = \"load\" ]; then\n  cat > /dev/null\nfi\n",
            log_file.display(),
            db_file.display()
        );
        fs::write(&mock_dconf, script).unwrap();
        let mut perms = fs::metadata(&mock_dconf).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_dconf, perms).unwrap();

        let home = root.join("home");
        let cfg = root.join("config");
        let data = root.join("data");
        let state = root.join("state");
        fs::create_dir_all(&home).unwrap();

        let old_path = std::env::var("PATH").unwrap_or_default();
        let mut child_env = vec![
            ("HOME", home.display().to_string()),
            ("XDG_CONFIG_HOME", cfg.display().to_string()),
            ("XDG_DATA_HOME", data.display().to_string()),
            ("XDG_STATE_HOME", state.display().to_string()),
            ("PATH", format!("{}:{old_path}", mock_bin.display())),
        ];
        // Invoke via current executable? Better: test core helper logic directly by setting env under a subprocess
        // or calling run_migrate() inside a single-threaded mutex guard.
        // We use a static mutex so parallel tests never race on process env.
        let _guard = ENV_LOCK.lock().unwrap();
        let saved: Vec<(&str, Option<String>)> = child_env
            .iter()
            .map(|(k, _)| (*k, std::env::var(k).ok()))
            .collect();
        for (k, v) in child_env.drain(..) {
            std::env::set_var(k, v);
        }
        let r1 = run_migrate();
        let first_calls = fs::read_to_string(&log_file)
            .unwrap_or_default()
            .lines()
            .count();
        let r2 = run_migrate();
        let second_calls = fs::read_to_string(&log_file)
            .unwrap_or_default()
            .lines()
            .count();
        for (k, prev) in saved {
            match prev {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        r1.unwrap();
        r2.unwrap();
        assert!(state.join("ringo/dconf-migration-v1.done").is_file());
        let backups: Vec<_> = fs::read_dir(state.join("ringo"))
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("pre-ringo-dconf-backup-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(fs::read_to_string(backups[0].path())
            .unwrap()
            .contains("glass-tint=0.33"));
        assert!(first_calls >= 2);
        assert_eq!(first_calls, second_calls);
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
}
