//! macOS accent-colour runtime.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::accent_icons::{decorate_spec, edit_config_icons};
use crate::accent_io::{
    ACCENT_NAMES, MODES, Manifest, atomic_text, install_file, install_tree, load_manifest,
};
use crate::before_light::{BeforeLight, state_home};
use crate::ini::{IniText, read_ini};
use crate::{
    ApplyResult, KDENLIVE_RC_NAMES, KdeScheme, edit_file, edit_kdenlive, edit_restorable,
    flatpak_config_homes, host_config_home, host_data_home, kdeglobals_spec, kvconfig_set,
    load_kde_scheme, log_msg, names_for, qtct_spec, run_cmd, strip_quotes,
};

const ACCENT_OVERLAY_KEYS: &[&str] = &[
    "BackgroundNormal",
    "BackgroundAlternate",
    "DecorationFocus",
    "DecorationHover",
    "ForegroundNormal",
    "ForegroundInactive",
    "ForegroundActive",
    "ForegroundLink",
];
const ACCENT_PRESERVE_KEYS: &[&str] = &[
    "ForegroundNegative",
    "ForegroundPositive",
    "ForegroundNeutral",
    "ForegroundVisited",
];
const OTHER_ACCENT_KEYS: &[&str] = &[
    "DecorationFocus",
    "DecorationHover",
    "ForegroundActive",
    "ForegroundLink",
];

#[derive(Clone, Default)]
struct RootAvail {
    gtk: bool,
    kvantum: bool,
    fcitx: bool,
    qt5ct: bool,
    qt6ct: bool,
    icons: bool,
}

impl RootAvail {
    fn all_true() -> Self {
        Self {
            gtk: true,
            kvantum: true,
            fcitx: true,
            qt5ct: true,
            qt6ct: true,
            icons: true,
        }
    }
}

fn read_native() -> Option<String> {
    let cp = run_cmd(
        &[
            "gsettings",
            "get",
            "org.gnome.desktop.interface",
            "accent-color",
        ],
        15,
    )?;
    if cp.status != 0 {
        return None;
    }
    let raw = strip_quotes(cp.stdout.trim()).to_string();
    if ACCENT_NAMES.contains(&raw.as_str()) {
        Some(raw)
    } else {
        None
    }
}

fn install_resources(
    root_path: &Path,
    manifest: &Manifest,
    native: &str,
    roots: &[(PathBuf, PathBuf, bool)],
    result: &mut ApplyResult,
) -> (BTreeMap<PathBuf, RootAvail>, bool) {
    let light_e = manifest.entry(native, "light").unwrap();
    let dark_e = manifest.entry(native, "dark").unwrap();
    let host_cfg = host_config_home();
    let host_data = host_data_home();
    let mut avail: BTreeMap<PathBuf, RootAvail> = BTreeMap::new();
    avail.insert(host_cfg.clone(), RootAvail::all_true());
    let mut global_kde_ok = true;

    // Host GTK & icon prewarm (all 9 accents x 2 modes)
    for &accent_name in ACCENT_NAMES {
        for &mode_key in MODES {
            let pe = manifest.entry(accent_name, mode_key).unwrap();
            let dst = host_data.join("themes").join(&pe.gtk_theme);
            match install_tree(root_path, &pe.gtk_source, &dst, &host_data) {
                Ok(true) => {
                    result.changed.push(dst);
                    result.kinds.insert("gtk");
                }
                Ok(false) => {}
                Err(e) => {
                    log_msg(&format!("gtk prewarm {accent_name}/{mode_key}: {e}"));
                    result.problems += 1;
                    avail.get_mut(&host_cfg).unwrap().gtk = false;
                }
            }
        }
    }

    for &accent_name in ACCENT_NAMES {
        for &mode_key in MODES {
            let pe = manifest.entry(accent_name, mode_key).unwrap();
            let dst = host_data.join("icons").join(&pe.icon_theme);
            match install_tree(root_path, &pe.icon_source, &dst, &host_data) {
                Ok(true) => {
                    result.changed.push(dst);
                    result.kinds.insert("icons");
                }
                Ok(false) => {}
                Err(e) => {
                    log_msg(&format!("icons prewarm {accent_name}/{mode_key}: {e}"));
                    result.problems += 1;
                    avail.get_mut(&host_cfg).unwrap().icons = false;
                }
            }
        }
    }

    for (cfg_root, data_root, is_host) in roots {
        let a = avail
            .entry(cfg_root.clone())
            .or_insert_with(RootAvail::all_true);

        if !*is_host {
            for mode_e in [light_e, dark_e] {
                let dst = data_root.join("themes").join(&mode_e.gtk_theme);
                match install_tree(root_path, &mode_e.gtk_source, &dst, data_root) {
                    Ok(true) => {
                        result.changed.push(dst);
                        result.kinds.insert("gtk");
                    }
                    Ok(false) => {}
                    Err(e) => {
                        log_msg(&format!("gtk install {}: {e}", cfg_root.display()));
                        result.problems += 1;
                        a.gtk = false;
                    }
                }
            }
            for mode_e in [light_e, dark_e] {
                let dst = data_root.join("icons").join(&mode_e.icon_theme);
                match install_tree(root_path, &mode_e.icon_source, &dst, data_root) {
                    Ok(true) => {
                        result.changed.push(dst);
                        result.kinds.insert("icons");
                    }
                    Ok(false) => {}
                    Err(e) => {
                        log_msg(&format!("icons install {}: {e}", cfg_root.display()));
                        result.problems += 1;
                        a.icons = false;
                    }
                }
            }
        }

        for mode_e in [light_e, dark_e] {
            let kv_dst = cfg_root.join("Kvantum").join(&mode_e.kvantum);
            match install_tree(root_path, &mode_e.kvantum_source, &kv_dst, cfg_root) {
                Ok(true) => {
                    result.changed.push(kv_dst);
                    result.kinds.insert("qt");
                }
                Ok(false) => {}
                Err(e) => {
                    log_msg(&format!("kvantum install {}: {e}", cfg_root.display()));
                    result.problems += 1;
                    a.kvantum = false;
                }
            }

            let fc_dst = data_root.join("fcitx5").join("themes").join(&mode_e.fcitx);
            match install_tree(root_path, &mode_e.fcitx_source, &fc_dst, data_root) {
                Ok(true) => {
                    result.changed.push(fc_dst);
                    result.kinds.insert("fcitx");
                    if *is_host {
                        result.host_fcitx_changed = true;
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    log_msg(&format!("fcitx install {}: {e}", cfg_root.display()));
                    result.problems += 1;
                    a.fcitx = false;
                }
            }
        }

        for (qt_name, is_qt5) in [("qt5ct", true), ("qt6ct", false)] {
            let qt_dir = cfg_root.join(qt_name).join("colors").join("ringo-accent");
            match install_tree(root_path, qt_name, &qt_dir, cfg_root) {
                Ok(changed) => {
                    if changed {
                        result.changed.push(qt_dir.clone());
                        result.kinds.insert("qt");
                    }
                    for mode_e in [light_e, dark_e] {
                        let src_rel = if is_qt5 {
                            &mode_e.qt5ct_source
                        } else {
                            &mode_e.qt6ct_source
                        };
                        let basename = Path::new(src_rel)
                            .file_name()
                            .unwrap_or_default();
                        if !qt_dir.join(basename).is_file() {
                            log_msg(&format!(
                                "{qt_name} missing {} in {}",
                                basename.to_string_lossy(),
                                cfg_root.display()
                            ));
                            result.problems += 1;
                            if is_qt5 {
                                a.qt5ct = false;
                            } else {
                                a.qt6ct = false;
                            }
                            break;
                        }
                    }
                }
                Err(e) => {
                    log_msg(&format!("{qt_name} install {}: {e}", cfg_root.display()));
                    result.problems += 1;
                    if is_qt5 {
                        a.qt5ct = false;
                    } else {
                        a.qt6ct = false;
                    }
                }
            }
        }

        if *is_host {
            for mode_e in [light_e, dark_e] {
                let target = host_data
                    .join("color-schemes")
                    .join(format!("{}.colors", mode_e.kde_colors));
                match install_file(root_path, &mode_e.kde_source, &target, &host_data) {
                    Ok(true) => {
                        result.changed.push(target);
                        result.kinds.insert("qt");
                    }
                    Ok(false) => {}
                    Err(e) => {
                        log_msg(&format!("kde-colors install: {e}"));
                        result.problems += 1;
                        global_kde_ok = false;
                    }
                }
            }
        }
    }

    (avail, global_kde_ok)
}

fn edit_configs(
    root_path: &Path,
    manifest: &Manifest,
    native: &str,
    mode: &str,
    pixel_accent_hex: Option<&str>,
    roots: &[(PathBuf, PathBuf, bool)],
    avail: &BTreeMap<PathBuf, RootAvail>,
    result: &mut ApplyResult,
) {
    let entry = manifest.entry(native, mode).unwrap();
    let dark_entry = manifest.entry(native, "dark").unwrap();
    let store = BeforeLight::new();

    for (cfg_root, data_root, is_host) in roots {
        let a = &avail[cfg_root];
        let effective_gtk_icon = match (a.icons, pixel_accent_hex) {
            (true, Some(hex)) => {
                crate::ensure_pixel_art_wrapper(data_root, &entry.icon_theme, hex, result)
                    .unwrap_or_else(|e| {
                        log_msg(&format!("pixel-art wrapper {}: {e}", data_root.display()));
                        entry.icon_theme.clone()
                    })
            }
            _ => entry.icon_theme.clone(),
        };
        if a.gtk {
            for gen in ["gtk-3.0", "gtk-4.0"] {
                let cs = if *is_host && gen == "gtk-4.0" {
                    Some(mode)
                } else {
                    None
                };
                edit_file(&cfg_root.join(gen).join("settings.ini"), "gtk", result, |ini| {
                    ini.set(Some("Settings"), "gtk-theme-name", &entry.gtk_theme);
                    if a.icons {
                        ini.set(Some("Settings"), "gtk-icon-theme-name", &effective_gtk_icon);
                    }
                    if let Some(scheme) = cs {
                        ini.set(Some("Settings"), "gtk-interface-color-scheme", scheme);
                    }
                    ini.remove(Some("Settings"), "gtk-application-prefer-dark-theme");
                });
            }
        }
        if a.kvantum {
            edit_file(&cfg_root.join("Kvantum").join("kvantum.kvconfig"), "qt", result, |ini| {
                kvconfig_set(ini, &entry.kvantum);
            });
        }
        for (qt_name, enabled, src_rel) in [
            ("qt5ct", a.qt5ct, &entry.qt5ct_source),
            ("qt6ct", a.qt6ct, &entry.qt6ct_source),
        ] {
            if !enabled {
                continue;
            }
            let conf = cfg_root.join(qt_name).join(format!("{qt_name}.conf"));
            if a.icons {
                let decorated = decorate_spec(
                    qtct_spec(),
                    root_path.to_path_buf(),
                    manifest.clone(),
                    native.to_string(),
                    mode.to_string(),
                    data_root.clone(),
                    "Appearance",
                    "icon_theme",
                    true,
                );
                let pc_before = result.problems;
                edit_restorable(&conf, "qt", &decorated, mode, &store, true, result);
                if result.problems == pc_before {
                    edit_config_icons(
                        root_path,
                        manifest,
                        native,
                        mode,
                        data_root,
                        &conf,
                        "Appearance",
                        "icon_theme",
                        result,
                    );
                    if let Some(hex) = pixel_accent_hex {
                        if let Ok(Some(cur_ini)) = crate::ini::open_ini(&conf) {
                            if let Some(cur_icon) = cur_ini.get(Some("Appearance"), "icon_theme") {
                                if let Ok(wrapped) =
                                    crate::ensure_pixel_art_wrapper(data_root, &cur_icon, hex, result)
                                {
                                    edit_file(&conf, "qt", result, |ini| {
                                        ini.set(Some("Appearance"), "icon_theme", &wrapped);
                                    });
                                }
                            }
                        }
                    }
                }
            }
            let palette_name = Path::new(src_rel).file_name().unwrap_or_default();
            let palette = cfg_root
                .join(qt_name)
                .join("colors")
                .join("ringo-accent")
                .join(palette_name);
            if palette.is_file() {
                let pal_str = palette.to_string_lossy().into_owned();
                edit_file(&conf, "qt", result, |ini| {
                    ini.set(Some("Appearance"), "color_scheme_path", &pal_str);
                    ini.set(Some("Appearance"), "custom_palette", "true");
                });
            }
        }
        if a.fcitx {
            let classicui = cfg_root.join("fcitx5").join("conf").join("classicui.conf");
            let changed = edit_file(&classicui, "fcitx", result, |ini| {
                ini.set(None, "Theme", &entry.fcitx);
                ini.set(None, "DarkTheme", &dark_entry.fcitx);
                ini.set(None, "UseDarkTheme", "True");
                ini.set(None, "UseAccentColor", "False");
            });
            if changed && *is_host {
                result.host_fcitx_changed = true;
            }
        }
    }
}

fn kde_overlay_keys(ini: &mut IniText, generated_ini: &IniText) {
    for (section, body) in generated_ini.groups(|n| n.starts_with("Colors:")) {
        let is_selection_active = section == "Colors:Selection";
        if section == "Colors:Selection][Inactive" {
            continue;
        }
        for line_bytes in body {
            let line = String::from_utf8_lossy(&line_bytes);
            let stripped = line.trim();
            if stripped.is_empty() || stripped.starts_with(['#', ';', '[']) {
                continue;
            }
            let Some((raw_k, raw_v)) = stripped.split_once('=') else {
                continue;
            };
            let key = raw_k.trim();
            if is_selection_active {
                if ACCENT_PRESERVE_KEYS.contains(&key) || !ACCENT_OVERLAY_KEYS.contains(&key) {
                    continue;
                }
            } else if !OTHER_ACCENT_KEYS.contains(&key) {
                continue;
            }
            let val = raw_v.trim();
            ini.set(Some(&section), key, val);
        }
    }
}

fn edit_kde(
    root_path: &Path,
    manifest: &Manifest,
    native: &str,
    mode: &str,
    pixel_accent_hex: Option<&str>,
    roots: &[(PathBuf, PathBuf, bool)],
    avail: &BTreeMap<PathBuf, RootAvail>,
    global_kde_ok: bool,
    result: &mut ApplyResult,
) {
    if !global_kde_ok {
        return;
    }
    let any_kg = roots.iter().any(|(r, _, _)| {
        let p = r.join("kdeglobals");
        p.exists() || fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink())
    });
    if !any_kg {
        return;
    }

    let light_res = load_kde_scheme(names_for("light").kde_colors);
    let light_opt: Option<KdeScheme> = match light_res {
        Ok(s) => Some(s),
        Err(msg) => {
            if mode == "light" {
                log_msg(&format!("kde light scheme error sentinel: {msg}"));
                result.problems += 1;
                return;
            }
            None
        }
    };

    let entry = manifest.entry(native, mode).unwrap();
    let gen_path = root_path.join(&entry.kde_source);
    let generated_ini = match read_ini(&gen_path) {
        Ok(i) => i,
        Err(e) => {
            log_msg(&format!("kde generated {}: {e}", gen_path.display()));
            result.problems += 1;
            return;
        }
    };
    let gen_color_scheme = generated_ini
        .get(Some("General"), "ColorScheme")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| entry.kde_colors.clone());
    let gen_name = generated_ini.get(Some("General"), "Name");
    let store = BeforeLight::new();

    for (cfg_root, data_root, _is_host) in roots {
        let kg = cfg_root.join("kdeglobals");
        if !kg.exists() && !fs::symlink_metadata(&kg).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        let icons_enabled = avail[cfg_root].icons;
        let base_spec = kdeglobals_spec(light_opt.clone());
        let decorated = decorate_spec(
            base_spec,
            root_path.to_path_buf(),
            manifest.clone(),
            native.to_string(),
            mode.to_string(),
            data_root.clone(),
            "Icons",
            "Theme",
            icons_enabled,
        );
        let pc_before = result.problems;
        if mode == "light" {
            match read_ini(&kg) {
                Ok(cur_ini) => {
                    let cur = cur_ini.get(Some("General"), "ColorScheme").unwrap_or_default();
                    if !cur.starts_with("RingoAccentLight-") {
                        edit_restorable(&kg, "qt", &decorated, mode, &store, icons_enabled, result);
                    }
                }
                Err(e) => {
                    log_msg(&format!("kde read_ini {}: {e}", kg.display()));
                    result.problems += 1;
                    continue;
                }
            }
        } else {
            edit_restorable(&kg, "qt", &decorated, mode, &store, icons_enabled, result);
        }

        edit_file(&kg, "qt", result, |ini| {
            kde_overlay_keys(ini, &generated_ini);
            ini.set(Some("General"), "ColorScheme", &gen_color_scheme);
            if let Some(ref nm) = gen_name {
                ini.set(Some("General"), "Name", nm);
            }
            ini.remove(Some("General"), "ColorSchemeHash");
        });

        if icons_enabled && result.problems == pc_before {
            edit_config_icons(
                root_path,
                manifest,
                native,
                mode,
                data_root,
                &kg,
                "Icons",
                "Theme",
                result,
            );
            if let Some(hex) = pixel_accent_hex {
                if let Ok(Some(cur_ini)) = crate::ini::open_ini(&kg) {
                    if let Some(cur_icon) = cur_ini.get(Some("Icons"), "Theme") {
                        if let Ok(wrapped) =
                            crate::ensure_pixel_art_wrapper(data_root, &cur_icon, hex, result)
                        {
                            edit_file(&kg, "qt", result, |ini| {
                                ini.set(Some("Icons"), "Theme", &wrapped);
                            });
                        }
                    }
                }
            }
        }
    }
}

fn edit_kdenlive_accent(
    manifest: &Manifest,
    native: &str,
    mode: &str,
    roots: &[(PathBuf, PathBuf, bool)],
    global_kde_ok: bool,
    result: &mut ApplyResult,
) {
    if !global_kde_ok {
        return;
    }
    let entry = manifest.entry(native, mode).unwrap();
    let scheme_name = &entry.kdenlive_colors;
    let scheme_file = format!("{scheme_name}.colors");
    if !host_data_home()
        .join("color-schemes")
        .join(&scheme_file)
        .is_file()
    {
        log_msg(&format!("kdenlive scheme not installed: {scheme_file}"));
        result.problems += 1;
        return;
    }
    for (cfg_root, _, _) in roots {
        for rc_name in KDENLIVE_RC_NAMES {
            let rc = cfg_root.join(rc_name);
            if !rc.exists() {
                continue;
            }
            edit_file(&rc, "kdenlive", result, |ini| {
                edit_kdenlive(ini, mode, Some(scheme_name));
            });
        }
    }
}

fn publish_state(manifest: &Manifest, native: &str, result: &mut ApplyResult) {
    if result.problems != 0 {
        return;
    }
    let st_home = state_home();
    let light_e = manifest.entry(native, "light").unwrap();
    let dark_e = manifest.entry(native, "dark").unwrap();
    let payload = serde_json::json!({
        "version": 1,
        "native": native,
        "color": dark_e.background,
        "light": light_e.background,
    })
    .to_string()
        + "\n";
    let target = st_home.join("ringo-appearance-apply").join("accent.json");
    match atomic_text(&target, &payload, &st_home) {
        Ok(true) => {
            result.changed.push(target);
            result.kinds.insert("state");
        }
        Ok(false) => {}
        Err(e) => {
            log_msg(&format!("state publish: {e}"));
            result.problems += 1;
        }
    }
}

pub fn apply_with_accent(root_env: &str, mode: &str, native_override: Option<&str>) -> ApplyResult {
    let mut result = ApplyResult::default();
    if root_env.is_empty() {
        log_msg("RINGO_APPEARANCE_ACCENT_ASSETS not set");
        result.problems = 1;
        return result;
    }
    let root_path = Path::new(root_env);
    let manifest = match load_manifest(root_path) {
        Ok(m) => m,
        Err(e) => {
            log_msg(&format!("manifest: {e}"));
            result.problems = 1;
            return result;
        }
    };
    let mut native = match native_override {
        Some(n) => n.to_string(),
        None => match read_native() {
            Some(n) => n,
            None => {
                log_msg("accent-color unreadable or invalid; no configs changed");
                result.problems = 1;
                return result;
            }
        },
    };
    if !ACCENT_NAMES.contains(&native.as_str()) {
        log_msg(&format!("unknown native {native:?}"));
        result.problems = 1;
        return result;
    }
    if mode != "light" && mode != "dark" {
        log_msg(&format!("invalid mode {mode:?}"));
        result.problems = 1;
        return result;
    }

    if native_override.is_none() {
        if let Some(matugen_result) = crate::matugen::apply_multicolor(root_env, mode) {
            return matugen_result;
        }
        if let Some(fresh_native) = read_native() {
            native = fresh_native;
        }
        crate::matugen::clear_multicolor_state(&native);
    }

    let host_cfg = host_config_home();
    let host_data = host_data_home();
    let mut roots = vec![(host_cfg, host_data, true)];
    for fp in flatpak_config_homes() {
        let data = fp.parent().map(|p| p.join("data")).unwrap_or_else(|| fp.clone());
        roots.push((fp, data, false));
    }

    crate::matugen::cleanup_dynamic_assets(&roots, &mut result);

    let pixel_accent_hex = if crate::is_pixel_art_icon_style() {
        let hex = manifest.entry(&native, "dark").unwrap().background.clone();
        if crate::ensure_pixel_art_icons_generated(&hex, &mut result) {
            Some(hex)
        } else {
            None
        }
    } else {
        None
    };

    let (avail, global_kde_ok) =
        install_resources(root_path, &manifest, &native, &roots, &mut result);
    edit_configs(
        root_path,
        &manifest,
        &native,
        mode,
        pixel_accent_hex.as_deref(),
        &roots,
        &avail,
        &mut result,
    );
    edit_kde(
        root_path,
        &manifest,
        &native,
        mode,
        pixel_accent_hex.as_deref(),
        &roots,
        &avail,
        global_kde_ok,
        &mut result,
    );
    edit_kdenlive_accent(&manifest, &native, mode, &roots, global_kde_ok, &mut result);
    crate::console_theme::sync_fixed_accent(&manifest, &native, &mut result);
    crate::vscodium_theme::sync_fixed_accent(&manifest, &native, mode, &mut result);
    crate::opencode_theme::sync_fixed_accent(&manifest, &native, mode, &mut result);
    publish_state(&manifest, &native, &mut result);
    result
}
