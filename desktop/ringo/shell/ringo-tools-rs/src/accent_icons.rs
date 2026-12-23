//! Portable generated folder icon-theme wrappers for macOS accents.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::accent_io::{
    ACCENT_NAMES, AccentError, MARKER_NAME, Manifest, atomic_text, expected_marker_source,
    install_tree, read_marker, refresh_icon_cache, safe_under_trusted,
};
use crate::ini::{IniText, open_ini, read_ini};
use crate::{ApplyResult, Restorable, current_mode, edit_file, host_data_home, names_for, restore_key, run_cmd, strip_quotes};

pub fn is_managed_static(name: &str) -> bool {
    let base = ringo_common::icon_style::strip_pixel_art_wrapper(name);
    if let Some(rest) = base.strip_prefix("Ringo-Light-") {
        return ACCENT_NAMES.contains(&rest) || is_matugen_suffix(rest);
    }
    if let Some(rest) = base.strip_prefix("Ringo-Dark-") {
        return ACCENT_NAMES.contains(&rest) || is_matugen_suffix(rest);
    }
    false
}

fn is_matugen_suffix(rest: &str) -> bool {
    let Some(hex) = rest.strip_prefix("matugen-") else {
        return false;
    };
    hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_dynamic(name: &str) -> Option<(&'static str, &str)> {
    let (mode, tail) = if let Some(t) = name.strip_prefix("RingoFoldersLight-") {
        ("Light", t)
    } else if let Some(t) = name.strip_prefix("RingoFoldersDark-") {
        ("Dark", t)
    } else {
        return None;
    };
    let (native, hex16) = tail.split_once('-')?;
    if !ACCENT_NAMES.contains(&native) {
        return None;
    }
    if hex16.len() != 16 || !hex16.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    Some((mode, native))
}

pub fn is_managed_light(name: &str) -> bool {
    let base = ringo_common::icon_style::strip_pixel_art_wrapper(name);
    if let Some(rest) = base.strip_prefix("Ringo-Light-") {
        return ACCENT_NAMES.contains(&rest) || is_matugen_suffix(rest);
    }
    if base == "Ringo-Icons-Light" && base != name {
        return true;
    }
    matches!(parse_dynamic(base), Some(("Light", _)))
}

fn validate_base(base: &str) -> Result<String, AccentError> {
    if base.is_empty() {
        return Err(AccentError("base must be nonempty string".to_string()));
    }
    if base.chars().any(|c| (c as u32) < 32 || (c as u32) == 127) {
        return Err(AccentError(format!("control char in base: {base:?}")));
    }
    if base.contains('/') || base.contains('\\') || base.contains(',') {
        return Err(AccentError(format!("invalid chars in base: {base:?}")));
    }
    if base == "." || base == ".." {
        return Err(AccentError(format!("dot/dotdot base: {base:?}")));
    }
    Ok(base.to_string())
}

fn unwrap_static(name: &str) -> Result<String, AccentError> {
    let base = ringo_common::icon_style::strip_pixel_art_wrapper(name);
    if base
        .strip_prefix("Ringo-Light-")
        .is_some_and(|r| ACCENT_NAMES.contains(&r) || is_matugen_suffix(r))
    {
        return Ok("Ringo-Icons-Light".to_string());
    }
    if base
        .strip_prefix("Ringo-Dark-")
        .is_some_and(|r| ACCENT_NAMES.contains(&r) || is_matugen_suffix(r))
    {
        return Ok("Ringo-Icons-Dark".to_string());
    }
    Err(AccentError(format!("not a known static: {name:?}")))
}

fn read_own_base(idx_path: &Path) -> Result<String, AccentError> {
    let ini = read_ini(idx_path)
        .map_err(|e| AccentError(format!("cannot read index: {}: {e}", idx_path.display())))?;
    let val = ini
        .get(Some("Icon Theme"), "X-NixOS-Folder-Base")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AccentError(format!("no X-NixOS-Folder-Base in: {}", idx_path.display())))?;
    validate_base(&val)
}

fn validate_reserved_name(name: &str) -> Result<(), AccentError> {
    let base = ringo_common::icon_style::strip_pixel_art_wrapper(name);
    if is_managed_static(base) || parse_dynamic(base).is_some() {
        return Ok(());
    }
    if base.starts_with("RingoFolders")
        || base.starts_with("Ringo-Light-")
        || base.starts_with("Ringo-Dark-")
    {
        return Err(AccentError(format!("malformed reserved name: {name:?}")));
    }
    Ok(())
}

fn ready_index(
    target: &Path,
    data_root: &Path,
    asset_root: &Path,
    icon_source: &str,
) -> Result<(), AccentError> {
    let idx = target.join("index.theme");
    let meta = fs::symlink_metadata(&idx)
        .map_err(|_| AccentError(format!("missing index: {}", idx.display())))?;
    if meta.file_type().is_symlink() {
        return Err(AccentError(format!("symlink index: {}", idx.display())));
    }
    if !meta.is_file() {
        return Err(AccentError(format!("missing index: {}", idx.display())));
    }
    safe_under_trusted(&idx, data_root)?;
    let mk = target.join(MARKER_NAME);
    let marker = read_marker(&mk)?
        .ok_or_else(|| AccentError(format!("unowned target: {}", target.display())))?;
    let expected_src = expected_marker_source(asset_root, icon_source)?;
    if marker.source != expected_src {
        return Err(AccentError(format!(
            "marker source mismatch: {:?} != {:?}",
            marker.source, expected_src
        )));
    }
    Ok(())
}

fn unwrap_dynamic(name: &str, data_root: &Path) -> Result<String, AccentError> {
    let mut seen = HashSet::new();
    let mut current = name.to_string();
    for _ in 0..8 {
        if !seen.insert(current.clone()) {
            return Err(AccentError(format!("cycle detected: {current}")));
        }
        if is_managed_static(&current) {
            return unwrap_static(&current);
        }
        let Some((mode_cap, native)) = parse_dynamic(&current) else {
            return Ok(current);
        };
        let idx = data_root.join("icons").join(&current).join("index.theme");
        safe_under_trusted(&idx, data_root)?;
        let meta = fs::symlink_metadata(&idx)
            .map_err(|_| AccentError(format!("missing index: {}", idx.display())))?;
        if meta.file_type().is_symlink() {
            return Err(AccentError(format!("symlink index: {}", idx.display())));
        }
        if !meta.is_file() {
            return Err(AccentError(format!("missing index: {}", idx.display())));
        }
        let mk = idx.parent().unwrap().join(MARKER_NAME);
        let marker = read_marker(&mk)?
            .ok_or_else(|| AccentError(format!("unowned wrapper: {current}")))?;
        let (left, right) = marker
            .source
            .split_once("::")
            .ok_or_else(|| AccentError(format!("marker source missing :: separator: {:?}", marker.source)))?;
        if !Path::new(left).is_absolute() {
            return Err(AccentError(format!(
                "marker source left not absolute: {left:?}"
            )));
        }
        let expected_right = format!("icons/Ringo-{mode_cap}-{native}");
        if right != expected_right {
            return Err(AccentError(format!(
                "marker source right mismatch: {right:?} != {expected_right:?}"
            )));
        }
        let base = read_own_base(&idx)?;
        validate_reserved_name(&base)?;
        if is_managed_static(&base) {
            return unwrap_static(&base);
        }
        if parse_dynamic(&base).is_none() {
            return Ok(base);
        }
        current = base;
    }
    Err(AccentError(format!("unwrap chain exceeded 8: {name}")))
}

fn wrapper_name(asset_root: &Path, native: &str, mode: &str, base: &str) -> Result<String, AccentError> {
    let resolved = fs::canonicalize(asset_root)
        .map_err(|e| AccentError(format!("asset_root resolve {}: {e}", asset_root.display())))?;
    let m = if mode == "light" { "Light" } else { "Dark" };
    let mut hasher = Sha256::new();
    hasher.update(format!("{}\0{base}", resolved.display()).as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    Ok(format!("RingoFolders{m}-{native}-{}", &digest[..16]))
}

pub fn ensure_theme_for_base(
    asset_root: &Path,
    manifest: &Manifest,
    native: &str,
    mode: &str,
    data_root: &Path,
    raw_base: &str,
    result: &mut ApplyResult,
) -> Result<String, AccentError> {
    if !ACCENT_NAMES.contains(&native) {
        return Err(AccentError(format!("invalid native: {native:?}")));
    }
    if mode != "light" && mode != "dark" {
        return Err(AccentError(format!("invalid mode: {mode:?}")));
    }
    let mut base = validate_base(raw_base)?;
    validate_reserved_name(&base)?;

    if is_managed_static(&base) {
        base = unwrap_static(&base)?;
    } else if parse_dynamic(&base).is_some() {
        base = unwrap_dynamic(&base, data_root)?;
    }

    let entry = manifest.entry(native, mode)?;
    let target_base = if mode == "light" { "Ringo-Icons-Light" } else { "Ringo-Icons-Dark" };

    if base == target_base {
        let wrapper = entry.icon_theme.clone();
        let target = data_root.join("icons").join(&wrapper);
        let changed = install_tree(asset_root, &entry.icon_source, &target, data_root)?;
        ready_index(&target, data_root, asset_root, &entry.icon_source)?;
        if changed {
            result.changed.push(target);
            result.kinds.insert("qt");
        }
        return Ok(wrapper);
    }

    let wrapper = wrapper_name(asset_root, native, mode, &base)?;
    let target = data_root.join("icons").join(&wrapper);
    let changed = install_tree(asset_root, &entry.icon_source, &target, data_root)?;
    let src_idx = asset_root.join(&entry.icon_source).join("index.theme");
    if fs::symlink_metadata(&src_idx).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(AccentError(format!(
            "symlink source index: {}",
            src_idx.display()
        )));
    }
    let mut ini = read_ini(&src_idx).map_err(|e| AccentError(e.0))?;
    ini.set(Some("Icon Theme"), "Name", &wrapper);
    ini.set(Some("Icon Theme"), "Inherits", &base);
    ini.set(Some("Icon Theme"), "X-NixOS-Folder-Base", &base);
    let idx_text = String::from_utf8(ini.to_bytes())
        .map_err(|e| AccentError(format!("non-utf8 index.theme: {e}")))?;

    let idx_changed = atomic_text(&target.join("index.theme"), &idx_text, data_root)?;
    let cache_changed = refresh_icon_cache(&target, data_root)?;
    if changed || idx_changed || cache_changed {
        result.changed.push(target);
        result.kinds.insert("qt");
    }
    Ok(wrapper)
}

pub fn decorate_spec(
    spec: Restorable,
    asset_root: PathBuf,
    manifest: Manifest,
    native: String,
    mode: String,
    data_root: PathBuf,
    section: &'static str,
    key: &'static str,
    enabled: bool,
) -> Restorable {
    let orig_to_light = spec.to_light;
    let orig_restore = spec.restore;
    let orig_looks_light = spec.looks_light;
    let orig_to_dark = spec.to_dark;

    if !enabled {
        let orig_restore_2 = std::sync::Arc::new(orig_restore);
        let orig_restore_b = std::sync::Arc::clone(&orig_restore_2);
        return Restorable {
            to_light: orig_to_light.map(|tl| {
                Box::new(move |ini: &mut IniText, res: &mut ApplyResult| -> Result<(), crate::ini::Skip> {
                    let before = ini.clone();
                    tl(ini, res)?;
                    restore_key(ini, &before, section, key);
                    if !before.has_section(section) {
                        ini.drop_if_empty(section);
                    }
                    Ok(())
                }) as Box<dyn Fn(&mut IniText, &mut ApplyResult) -> Result<(), crate::ini::Skip>>
            }),
            restore: Box::new(move |ini, original, res| {
                let before = ini.clone();
                (orig_restore_b)(ini, original, res)?;
                restore_key(ini, &before, section, key);
                if !before.has_section(section) {
                    ini.drop_if_empty(section);
                }
                Ok(())
            }),
            looks_light: orig_looks_light,
            to_dark: Box::new(move |ini, res| {
                let before = ini.clone();
                (orig_to_dark)(ini, res)?;
                restore_key(ini, &before, section, key);
                if !before.has_section(section) {
                    ini.drop_if_empty(section);
                }
                Ok(())
            }),
        };
    }

    let mode_for_ensure = mode.clone();
    let ensure = std::sync::Arc::new(
        move |base: &str, res: &mut ApplyResult| -> Result<String, crate::ini::Skip> {
            ensure_theme_for_base(&asset_root, &manifest, &native, &mode_for_ensure, &data_root, base, res)
                .map_err(|e| crate::ini::Skip(e.0))
        },
    );

    let ensure_tl = std::sync::Arc::clone(&ensure);
    let ensure_rs = std::sync::Arc::clone(&ensure);
    let ensure_td = std::sync::Arc::clone(&ensure);
    let dark_icon_default = names_for("dark").icon_theme.to_string();
    let light_icon_default = names_for("light").icon_theme.to_string();

    let looks_light: Box<dyn Fn(&IniText) -> bool> = Box::new(move |ini: &IniText| {
        if (orig_looks_light)(ini) {
            return true;
        }
        ini.get(Some(section), key)
            .is_some_and(|v| is_managed_light(&v))
    });

    let restore: Box<dyn Fn(&mut IniText, &IniText, &mut ApplyResult) -> Result<(), crate::ini::Skip>> =
        Box::new(move |ini, original, res| {
            let base = original
                .get(Some(section), key)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "hicolor".to_string());
            let ready = ensure_rs(&base, res)?;
            (orig_restore)(ini, original, res)?;
            ini.set(Some(section), key, &ready);
            Ok(())
        });

    let to_dark: Box<dyn Fn(&mut IniText, &mut ApplyResult) -> Result<(), crate::ini::Skip>> =
        Box::new(move |ini, res| {
            let ready = ensure_td(&dark_icon_default, res)?;
            (orig_to_dark)(ini, res)?;
            ini.set(Some(section), key, &ready);
            Ok(())
        });

    let to_light = if mode == "dark" {
        None
    } else {
        let orig_tl = orig_to_light;
        Some(Box::new(
            move |ini: &mut IniText, res: &mut ApplyResult| -> Result<(), crate::ini::Skip> {
                let current = ini.get(Some(section), key);
                let base = match current {
                    Some(ref c) if is_managed_light(c) => c.as_str(),
                    _ => light_icon_default.as_str(),
                };
                let ready = ensure_tl(base, res)?;
                if let Some(ref tl) = orig_tl {
                    tl(ini, res)?;
                }
                ini.set(Some(section), key, &ready);
                Ok(())
            },
        )
            as Box<dyn Fn(&mut IniText, &mut ApplyResult) -> Result<(), crate::ini::Skip>>)
    };

    Restorable {
        to_light,
        restore,
        looks_light,
        to_dark,
    }
}

pub fn edit_config_icons(
    asset_root: &Path,
    manifest: &Manifest,
    native: &str,
    mode: &str,
    data_root: &Path,
    config_path: &Path,
    section: &str,
    key: &str,
    result: &mut ApplyResult,
) {
    if !ACCENT_NAMES.contains(&native) {
        crate::log_msg(&format!(
            "accent_icons: invalid native {native:?} for {}",
            config_path.display()
        ));
        result.problems += 1;
        return;
    }
    if mode != "light" && mode != "dark" {
        crate::log_msg(&format!(
            "accent_icons: invalid mode {mode:?} for {}",
            config_path.display()
        ));
        result.problems += 1;
        return;
    }
    let ini = match open_ini(config_path) {
        Ok(Some(i)) => i,
        Ok(None) => return,
        Err(e) => {
            crate::log_msg(&format!("accent_icons: {}: {e}", config_path.display()));
            result.problems += 1;
            return;
        }
    };
    let current_base = ini
        .get(Some(section), key)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "hicolor".to_string());
    let ready = match ensure_theme_for_base(
        asset_root,
        manifest,
        native,
        mode,
        data_root,
        &current_base,
        result,
    ) {
        Ok(r) => r,
        Err(e) => {
            crate::log_msg(&format!("accent_icons: {}: {e}", config_path.display()));
            result.problems += 1;
            return;
        }
    };
    edit_file(config_path, "qt", result, |ini_obj| {
        ini_obj.set(Some(section), key, &ready);
    });
}

pub fn sync_gnome_icons(result: &mut ApplyResult) {
    let Ok(asset_root_str) = std::env::var("RINGO_APPEARANCE_ACCENT_ASSETS") else {
        return;
    };
    if asset_root_str.is_empty() {
        return;
    }
    let asset_root = Path::new(&asset_root_str);
    let manifest = match crate::accent_io::load_manifest(asset_root) {
        Ok(m) => m,
        Err(_) => {
            crate::log_msg("sync_gnome_icons: manifest load failed");
            result.problems += 1;
            return;
        }
    };

    const SCHEMA: &str = "org.gnome.desktop.interface";

    let read_fresh = || -> Option<(String, String)> {
        let mode = current_mode()?;
        let cp = run_cmd(&["gsettings", "get", SCHEMA, "accent-color"], 15)?;
        if cp.status != 0 {
            return None;
        }
        let native = strip_quotes(cp.stdout.trim()).to_string();
        if !ACCENT_NAMES.contains(&native.as_str()) {
            return None;
        }
        Some((mode, native))
    };

    let validate_installed = |mode: &str, native: &str| -> Option<String> {
        let entry = manifest.entry(native, mode).ok()?;
        let host_data = host_data_home();
        let resolved_root = fs::canonicalize(asset_root).ok()?;
        let theme_name = &entry.icon_theme;
        let index_path = host_data.join("icons").join(theme_name).join("index.theme");
        let meta = fs::symlink_metadata(&index_path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        safe_under_trusted(&index_path, &host_data).ok()?;
        let mk = index_path.parent()?.join(MARKER_NAME);
        let src = read_marker(&mk).ok()??;
        let expected = format!("{}::{}", resolved_root.display(), entry.icon_source);
        if src.source != expected {
            return None;
        }
        Some(theme_name.clone())
    };

    let Some((mode1, native1)) = read_fresh() else {
        return;
    };
    if validate_installed(&mode1, &native1).is_none() {
        crate::log_msg("sync_gnome_icons: installed target invalid or missing");
        result.problems += 1;
        return;
    }

    let Some(cp) = run_cmd(&["gsettings", "get", SCHEMA, "icon-theme"], 15) else {
        crate::log_msg("sync_gnome_icons: cannot read current icon-theme");
        result.problems += 1;
        return;
    };
    if cp.status != 0 {
        crate::log_msg("sync_gnome_icons: cannot read current icon-theme");
        result.problems += 1;
        return;
    }
    let current = strip_quotes(cp.stdout.trim()).to_string();

    let Some((mode2, native2)) = read_fresh() else {
        return;
    };
    let Some(base_desired) = validate_installed(&mode2, &native2) else {
        crate::log_msg("sync_gnome_icons: revalidation failed");
        result.problems += 1;
        return;
    };

    let desired = if crate::is_pixel_art_icon_style() {
        let accent_hex = manifest
            .entry(&native2, "dark")
            .ok()
            .map(|e| e.background.as_str())
            .unwrap_or(ringo_common::icon_style::DEFAULT_PIXEL_ART_ACCENT);
        if crate::ensure_pixel_art_icons_generated(accent_hex, result) {
            crate::ensure_pixel_art_wrapper(&host_data_home(), &base_desired, accent_hex, result)
                .unwrap_or(base_desired)
        } else {
            base_desired
        }
    } else {
        base_desired
    };

    if current == desired {
        return;
    }

    match run_cmd(&["gsettings", "set", SCHEMA, "icon-theme", &desired], 15) {
        Some(cp_set) if cp_set.status == 0 => {}
        Some(cp_set) => {
            crate::log_msg(&format!(
                "sync_gnome_icons: gsettings set failed: {}",
                cp_set.stderr.trim()
            ));
            result.problems += 1;
        }
        None => {
            crate::log_msg("sync_gnome_icons: gsettings set failed: no result");
            result.problems += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_art_wrapper_names_are_recognized_and_unwrapped() {
        assert!(is_managed_static("Ringo-PixelArt-Ringo-Dark-blue"));
        assert!(is_managed_static("Ringo-PixelArt-Ringo-Dark-blue-3584e4"));
        assert!(is_managed_static("Ringo-PixelArt-Ringo-Light-matugen-12345678"));
        assert!(is_managed_static("Ringo-PixelArt-Ringo-Light-matugen-12345678-ffb3af"));
        assert!(is_managed_light("Ringo-PixelArt-Ringo-Light-blue-6ea6ec"));
        assert!(is_managed_light("Ringo-PixelArt-Ringo-Icons-Light-6ea6ec"));
        assert!(!is_managed_light("Ringo-PixelArt-Ringo-Dark-blue-3584e4"));
        assert_eq!(
            unwrap_static("Ringo-PixelArt-Ringo-Dark-blue-3584e4").unwrap(),
            "Ringo-Icons-Dark"
        );
        assert_eq!(
            unwrap_static("Ringo-PixelArt-Ringo-Light-matugen-12345678-ffb3af").unwrap(),
            "Ringo-Icons-Light"
        );
    }
}
