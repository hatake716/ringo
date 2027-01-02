//! Core logic shared between `ringo-appearance-apply` and integration tests.

pub mod accent_assets;
pub mod accent_icons;
pub mod accent_io;
pub mod accent_runtime;
pub mod app_store_icons;
pub mod apply_helper;
pub mod audit_core;
pub mod before_light;
pub mod codex_catalog;
pub mod console_theme;
pub mod dconf_check;
pub mod dconf_migrate;
pub mod gtk_palette;
pub mod ini;
pub mod matugen;
pub mod normalize_icons;
pub mod opencode_theme;
pub mod pulsar_build;
pub mod symbolic_logo;
pub mod symbolize;
pub mod tuigreet_theme;
pub mod verify;
pub mod vscodium_theme;
pub mod xml_dom;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use accent_io::ACCENT_NAMES;
use before_light::{BeforeLight, PROG, home_dir, host_config_home, host_data_home};
use ini::{IniText, Skip, open_ini, read_ini, write_atomic};

pub const FCITX_DARK_THEME: &str = "ringo-glass";
pub const KDE_COLORS_ENV: &str = "RINGO_APPEARANCE_KDE_COLORS";
pub const KDENLIVE_RC_NAMES: &[&str] = &[
    "kdenliverc",
    "kdenlive-flatpakrc",
    "kdenlive-appimagerc",
];
const KDENLIVE_FIRST_RUN_SCHEMES: &[&str] = &["BreezeDark", "BreezeDark.colors"];
const KDENLIVE_MARK: &str = "RingoAppearanceColorSchemePath";
const KDENLIVE_USER_CHOICE: &str = "chosen-in-kdenlive";

const KDE_WM_COLOR_KEYS: &[&str] = &[
    "activeBackground",
    "activeBlend",
    "activeForeground",
    "inactiveBackground",
    "inactiveBlend",
    "inactiveForeground",
];

const KDE_MANAGED_KEYS: &[(&str, &str)] = &[
    ("General", "ColorScheme"),
    ("General", "Name"),
    ("General", "ColorSchemeHash"),
    ("Icons", "Theme"),
    ("WM", "activeBackground"),
    ("WM", "activeBlend"),
    ("WM", "activeForeground"),
    ("WM", "inactiveBackground"),
    ("WM", "inactiveBlend"),
    ("WM", "inactiveForeground"),
];

pub struct Names {
    pub gtk_theme: &'static str,
    pub icon_theme: &'static str,
    pub kvantum: &'static str,
    pub fcitx: &'static str,
    pub kde_colors: &'static str,
    pub kdenlive_colors: &'static str,
}

pub fn names_for(mode: &str) -> Names {
    if mode == "light" {
        Names {
            gtk_theme: "Ringo-Light",
            icon_theme: "Ringo-Icons-Light",
            kvantum: "RingoLight",
            fcitx: "ringo-glass-light",
            kde_colors: "RingoLight",
            kdenlive_colors: "RingoLight",
        }
    } else {
        Names {
            gtk_theme: "Ringo-Dark",
            icon_theme: "Ringo-Icons-Dark",
            kvantum: "RingoDark",
            fcitx: "ringo-glass",
            kde_colors: "RingoDark",
            kdenlive_colors: "RingoDark",
        }
    }
}

pub fn log_msg(message: &str) {
    eprintln!("{PROG}: {message}");
}

pub fn strip_quotes(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b[b.len() - 1] && (b[0] == b'\'' || b[0] == b'"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

pub struct CmdOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

pub fn run_cmd(cmd: &[&str], timeout_secs: u64) -> Option<CmdOutput> {
    let mut c = Command::new(cmd[0]);
    c.args(&cmd[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            log_msg(&format!("{}: {e}", cmd[0]));
            return None;
        }
    };

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let t_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = out_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let t_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = err_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(1),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = t_out.join();
                    let _ = t_err.join();
                    log_msg(&format!("{}: timed out", cmd[0]));
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                log_msg(&format!("{}: {e}", cmd[0]));
                return None;
            }
        }
    };

    let stdout_bytes = t_out.join().unwrap_or_default();
    let stderr_bytes = t_err.join().unwrap_or_default();
    Some(CmdOutput {
        status,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

pub fn current_mode() -> Option<String> {
    let cp = run_cmd(
        &[
            "gsettings",
            "get",
            "org.gnome.desktop.interface",
            "color-scheme",
        ],
        15,
    )?;
    if cp.status != 0 {
        log_msg(&format!("color-scheme を読めない: {}", cp.stderr.trim()));
        return None;
    }
    let val = strip_quotes(cp.stdout.trim());
    Some(if val == "prefer-dark" {
        "dark".to_string()
    } else {
        "light".to_string()
    })
}

#[derive(Default)]
pub struct ApplyResult {
    pub changed: Vec<PathBuf>,
    pub problems: usize,
    pub kinds: BTreeSet<&'static str>,
    pub host_fcitx_changed: bool,
    pub host_ghostty_changed: bool,
    pub host_opencode_changed: bool,
}

pub fn edit_file<F>(path: &Path, kind: &'static str, result: &mut ApplyResult, edit: F) -> bool
where
    F: FnOnce(&mut IniText),
{
    let work = || -> Result<bool, Skip> {
        let Some(mut ini) = open_ini(path)? else {
            return Ok(false);
        };
        let before = ini.to_bytes();
        edit(&mut ini);
        let after = ini.to_bytes();
        if after == before {
            return Ok(false);
        }
        write_atomic(path, &after)?;
        Ok(true)
    };
    match work() {
        Ok(true) => {
            result.changed.push(path.to_path_buf());
            result.kinds.insert(kind);
            true
        }
        Ok(false) => false,
        Err(reason) => {
            log_msg(&format!("{}: {reason}", path.display()));
            result.problems += 1;
            false
        }
    }
}

pub struct Restorable {
    pub to_light: Option<Box<dyn Fn(&mut IniText, &mut ApplyResult) -> Result<(), Skip>>>,
    pub restore: Box<dyn Fn(&mut IniText, &IniText, &mut ApplyResult) -> Result<(), Skip>>,
    pub looks_light: Box<dyn Fn(&IniText) -> bool>,
    pub to_dark: Box<dyn Fn(&mut IniText, &mut ApplyResult) -> Result<(), Skip>>,
}

pub fn restored_bytes(
    current: &[u8],
    original: &[u8],
    spec: &Restorable,
    result: &mut ApplyResult,
) -> Result<Vec<u8>, Skip> {
    if let Some(ref tl) = spec.to_light {
        let mut expected = IniText::from_bytes(original);
        tl(&mut expected, result)?;
        if expected.to_bytes() == current {
            return Ok(original.to_vec());
        }
    }
    let mut ini = IniText::from_bytes(current);
    (spec.restore)(&mut ini, &IniText::from_bytes(original), result)?;
    Ok(ini.to_bytes())
}

pub fn edit_restorable(
    path: &Path,
    kind: &'static str,
    spec: &Restorable,
    mode: &str,
    store: &BeforeLight,
    discard_backup: bool,
    result: &mut ApplyResult,
) -> bool {
    let mut work = || -> Result<bool, Skip> {
        let Some(mut ini) = open_ini(path)? else {
            if mode == "dark"
                && !path.exists()
                && !fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
                && discard_backup
            {
                store.discard(path);
            }
            return Ok(false);
        };
        let before = ini.to_bytes();
        if mode == "light" {
            if let Some(ref tl) = spec.to_light {
                tl(&mut ini, result)?;
            }
            let after = ini.to_bytes();
            if after == before {
                return Ok(false);
            }
            let _ = ini::writable_target(path)?;
            if store.load(path)?.is_none() {
                store.save(path, &before)?;
            }
            write_atomic(path, &after)?;
            return Ok(true);
        }

        let original = store.load(path)?;
        let after = if let Some(ref orig_bytes) = original {
            restored_bytes(&before, orig_bytes, spec, result)?
        } else if (spec.looks_light)(&ini) {
            (spec.to_dark)(&mut ini, result)?;
            ini.to_bytes()
        } else {
            before.clone()
        };
        if after != before {
            write_atomic(path, &after)?;
        }
        if original.is_some() && discard_backup {
            store.discard(path);
        }
        Ok(after != before)
    };

    match work() {
        Ok(true) => {
            result.changed.push(path.to_path_buf());
            result.kinds.insert(kind);
            true
        }
        Ok(false) => false,
        Err(reason) => {
            log_msg(&format!("{}: {reason}", path.display()));
            result.problems += 1;
            false
        }
    }
}

pub fn restore_key(ini: &mut IniText, original: &IniText, section: &str, key: &str) {
    match original.line_of(Some(section), key) {
        None => ini.remove(Some(section), key),
        Some(line) => ini.put_line(Some(section), key, &line),
    }
}

pub fn kvconfig_set(ini: &mut IniText, theme: &str) {
    let in_root = ini.get(None, "theme").is_some();
    let in_general = ini.get(Some("General"), "theme").is_some();
    if in_root {
        ini.set(None, "theme", theme);
    }
    if in_general || !in_root {
        ini.set(Some("General"), "theme", theme);
    }
}

pub fn qtct_spec() -> Restorable {
    let light_icons = names_for("light").icon_theme.to_string();
    Restorable {
        to_light: Some(Box::new(|ini, _| {
            ini.set(Some("Appearance"), "icon_theme", names_for("light").icon_theme);
            Ok(())
        })),
        restore: Box::new(|ini, original, _| {
            restore_key(ini, original, "Appearance", "icon_theme");
            if !original.has_section("Appearance") {
                ini.drop_if_empty("Appearance");
            }
            Ok(())
        }),
        looks_light: Box::new(move |ini| ini.get(Some("Appearance"), "icon_theme").as_deref() == Some(light_icons.as_str())),
        to_dark: Box::new(|ini, _| {
            ini.set(Some("Appearance"), "icon_theme", names_for("dark").icon_theme);
            Ok(())
        }),
    }
}

#[derive(Clone)]
pub struct KdeScheme {
    pub name: String,
    pub title: Option<String>,
    pub groups: Vec<(String, Vec<Vec<u8>>)>,
    pub wm: Vec<(String, String)>,
}

fn is_kde_scheme_group(name: &str) -> bool {
    name.starts_with("Colors:") || name.starts_with("ColorEffects:")
}

pub fn load_kde_scheme(scheme_name: &str) -> Result<KdeScheme, String> {
    let dir = std::env::var(KDE_COLORS_ENV).unwrap_or_default();
    if dir.is_empty() {
        return Err(format!("{KDE_COLORS_ENV} が無いので kdeglobals は飛ばす"));
    }
    let path = Path::new(&dir).join(format!("{scheme_name}.colors"));
    let scheme = read_ini(&path).map_err(|e| format!("{}: {e} (kdeglobals は飛ばす)", path.display()))?;
    let groups = scheme.groups(is_kde_scheme_group);
    if !groups.iter().any(|(n, _)| n.starts_with("Colors:")) {
        return Err(format!("{}: [Colors:*] が無い (kdeglobals は飛ばす)", path.display()));
    }
    let mut wm = Vec::new();
    for &key in KDE_WM_COLOR_KEYS {
        if let Some(val) = scheme.get(Some("WM"), key) {
            wm.push((key.to_string(), val));
        }
    }
    Ok(KdeScheme {
        name: scheme
            .get(Some("General"), "ColorScheme")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| scheme_name.to_string()),
        title: scheme.get(Some("General"), "Name"),
        groups,
        wm,
    })
}

fn apply_kdeglobals(ini: &mut IniText, icon_theme: &str, scheme: &KdeScheme) {
    ini.replace_groups(is_kde_scheme_group, &scheme.groups);
    for (k, v) in &scheme.wm {
        ini.set(Some("WM"), k, v);
    }
    ini.set(Some("General"), "ColorScheme", &scheme.name);
    if let Some(ref t) = scheme.title {
        ini.set(Some("General"), "Name", t);
    }
    ini.remove(Some("General"), "ColorSchemeHash");
    ini.set(Some("Icons"), "Theme", icon_theme);
}

pub fn kdeglobals_spec(light: Option<KdeScheme>) -> Restorable {
    let light_name = names_for("light").kde_colors.to_string();
    let light_icons = names_for("light").icon_theme.to_string();
    Restorable {
        to_light: light.map(|l| {
            Box::new(move |ini: &mut IniText, _: &mut ApplyResult| {
                apply_kdeglobals(ini, &light_icons, &l);
                Ok(())
            }) as Box<dyn Fn(&mut IniText, &mut ApplyResult) -> Result<(), Skip>>
        }),
        restore: Box::new(|ini, original, _| {
            ini.replace_groups(is_kde_scheme_group, &original.groups(is_kde_scheme_group));
            for &(sec, key) in KDE_MANAGED_KEYS {
                restore_key(ini, original, sec, key);
            }
            for sec in ["General", "Icons", "WM"] {
                if !original.has_section(sec) {
                    ini.drop_if_empty(sec);
                }
            }
            Ok(())
        }),
        looks_light: Box::new(move |ini| {
            ini.get(Some("General"), "ColorScheme").as_deref() == Some(light_name.as_str())
        }),
        to_dark: Box::new(|ini, _| {
            let dark = load_kde_scheme(names_for("dark").kde_colors).map_err(Skip)?;
            apply_kdeglobals(ini, names_for("dark").icon_theme, &dark);
            Ok(())
        }),
    }
}

pub fn is_matugen_kde_scheme_id(id: &str) -> bool {
    let rest = id
        .strip_prefix("RingoAccentLight-matugen-")
        .or_else(|| id.strip_prefix("RingoAccentDark-matugen-"));
    let Some(hex) = rest else {
        return false;
    };
    hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn edit_kdenlive(ini: &mut IniText, mode: &str, scheme_name: Option<&str>) {
    let mut ids: BTreeSet<String> = ["RingoLight", "RingoDark"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for m in ["Light", "Dark"] {
        for a in ACCENT_NAMES {
            ids.insert(format!("RingoAccent{m}-{a}"));
        }
    }
    let files: BTreeSet<String> = ids.iter().map(|i| format!("{i}.colors")).collect();
    let chosen_name = scheme_name.unwrap_or(names_for(mode).kdenlive_colors);
    let chosen_file = format!("{chosen_name}.colors");

    let scheme_id = ini.get(Some("UiSettings"), "ColorScheme");
    let path = ini.get(Some("UiSettings"), "ColorSchemePath");
    let mark = ini.get(Some("UiSettings"), KDENLIVE_MARK);

    let is_managed_id = |v: &str| ids.contains(v) || is_matugen_kde_scheme_id(v);
    let is_managed_file = |v: &str| {
        files.contains(v)
            || v.strip_suffix(".colors")
                .is_some_and(is_matugen_kde_scheme_id)
    };

    let scheme_ok_none = |s: &Option<String>, is_file: bool| match s.as_deref() {
        None | Some("") => true,
        Some(v) => {
            KDENLIVE_FIRST_RUN_SCHEMES.contains(&v)
                || if is_file {
                    is_managed_file(v)
                } else {
                    is_managed_id(v)
                }
        }
    };

    if let Some(ref m) = mark {
        if m == KDENLIVE_USER_CHOICE {
            return;
        }
        let m_base = m.strip_suffix(".colors").unwrap_or(m.as_str());
        if scheme_id.as_deref() != Some(m_base)
            || (path.is_some() && path.as_deref() != Some(m.as_str()))
        {
            ini.set(Some("UiSettings"), KDENLIVE_MARK, KDENLIVE_USER_CHOICE);
            return;
        }
    } else if !scheme_ok_none(&scheme_id, false) || !scheme_ok_none(&path, true) {
        return;
    } else if let Some(ref sid) = scheme_id {
        if is_managed_id(sid) && path.as_deref() != Some(&format!("{sid}.colors")) {
            ini.set(Some("UiSettings"), KDENLIVE_MARK, KDENLIVE_USER_CHOICE);
            return;
        }
    }

    ini.set(Some("UiSettings"), "ColorScheme", chosen_name);
    ini.set(Some("UiSettings"), "ColorSchemePath", &chosen_file);
    if ini.has_section("version") {
        ini.set(Some("UiSettings"), KDENLIVE_MARK, &chosen_file);
    } else {
        ini.remove(Some("UiSettings"), KDENLIVE_MARK);
    }
}

pub fn flatpak_config_homes() -> Vec<PathBuf> {
    let apps = home_dir().join(".var").join("app");
    let rd = match fs::read_dir(&apps) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            log_msg(&format!("{}: {e}", apps.display()));
            return Vec::new();
        }
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    entries.sort();
    entries.into_iter().map(|p| p.join("config")).collect()
}

fn kvantum_theme_present(root: &Path, theme: &str) -> bool {
    let dir = root.join("Kvantum").join(theme);
    dir.join(format!("{theme}.kvconfig")).is_file() || dir.join(format!("{theme}.svg")).is_file()
}

fn flatpak_fcitx_theme_present(root: &Path, theme: &str) -> bool {
    root.parent()
        .map(|p| {
            p.join("data")
                .join("fcitx5")
                .join("themes")
                .join(theme)
                .join("theme.conf")
                .is_file()
        })
        .unwrap_or(false)
}

fn kde_color_scheme_present(scheme_file: &str) -> bool {
    host_data_home()
        .join("color-schemes")
        .join(scheme_file)
        .is_file()
}

pub fn read_app_icon_style() -> &'static str {
    matugen::read_extension_key(ringo_common::icon_style::KEY)
        .map(|raw| ringo_common::icon_style::normalize(&raw))
        .unwrap_or(ringo_common::icon_style::DEFAULT)
}

pub fn is_pixel_art_icon_style() -> bool {
    read_app_icon_style() == ringo_common::icon_style::PIXEL_ART
}

fn read_native_accent_hex() -> String {
    let raw = run_cmd(
        &[
            "gsettings",
            "get",
            "org.gnome.desktop.interface",
            "accent-color",
        ],
        10,
    )
    .filter(|cp| cp.status == 0)
    .map(|cp| strip_quotes(cp.stdout.trim()).to_string())
    .unwrap_or_else(|| "blue".to_string());
    match raw.trim().to_ascii_lowercase().as_str() {
        "purple" => "#9141ac",
        "pink" => "#d56199",
        "red" => "#e62d42",
        "orange" => "#ed5b00",
        "yellow" => "#c88800",
        "green" => "#3a944a",
        "teal" => "#2190a4",
        "slate" => "#6f8396",
        _ => "#3584e4",
    }
    .to_string()
}

/// Summary of appearance cache disk usage or deletion.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct CacheClearStats {
    pub removed_dirs: usize,
    pub removed_files: usize,
    pub freed_bytes: u64,
}

impl CacheClearStats {
    pub fn add(&mut self, other: &Self) {
        self.removed_dirs += other.removed_dirs;
        self.removed_files += other.removed_files;
        self.freed_bytes += other.freed_bytes;
    }
}

pub(crate) fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if meta.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for ent in entries.flatten() {
                total = total.saturating_add(dir_size_bytes(&ent.path()));
            }
        }
    }
    total
}

/// Returns `(config_root, data_root, is_host)` tuples covering the host user
/// environment and any Flatpak app sandboxes.
pub fn appearance_roots() -> Vec<(PathBuf, PathBuf, bool)> {
    let mut roots = vec![(host_config_home(), host_data_home(), true)];
    for fp in flatpak_config_homes() {
        let data = fp
            .parent()
            .map(|p| p.join("data"))
            .unwrap_or_else(|| fp.clone());
        roots.push((fp, data, false));
    }
    roots
}

fn handle_cache_dir(path: &Path, stats: &mut CacheClearStats, delete: bool) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let bytes = dir_size_bytes(path);
    if !delete || fs::remove_dir_all(path).is_ok() {
        stats.removed_dirs += 1;
        stats.freed_bytes = stats.freed_bytes.saturating_add(bytes);
    }
}

fn handle_cache_file(path: &Path, stats: &mut CacheClearStats, delete: bool) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return;
    }
    let bytes = meta.len();
    if !delete || fs::remove_file(path).is_ok() {
        stats.removed_files += 1;
        stats.freed_bytes = stats.freed_bytes.saturating_add(bytes);
    }
}

fn is_static_accent_dir(name: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| ACCENT_NAMES.contains(&rest))
    })
}

fn scan_or_clear_appearance_caches(
    roots: &[(PathBuf, PathBuf, bool)],
    state_dir: &Path,
    delete: bool,
) -> CacheClearStats {
    let mut stats = if delete {
        matugen::purge_matugen_caches(roots, state_dir)
    } else {
        matugen::measure_matugen_caches(roots, state_dir)
    };

    for (cfg_root, data_root, is_host) in roots {
        let icons_dir = data_root.join("icons");
        if *is_host {
            // Host-only normalized fallback icon cache.
            handle_cache_dir(&icons_dir.join("Ringo-Icons-Normalized"), &mut stats, delete);
        }

        if let Ok(entries) = fs::read_dir(&icons_dir) {
            for ent in entries.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                let path = ent.path();
                if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                    || !path.is_dir()
                {
                    continue;
                }
                if *is_host && name.starts_with("Ringo-Icons-PixelArt") {
                    handle_cache_dir(&path, &mut stats, delete);
                    continue;
                }
                if name.starts_with(ringo_common::icon_style::PIXEL_ART_WRAPPER_PREFIX)
                    && accent_io::read_marker(&path.join(accent_io::MARKER_NAME))
                        .ok()
                        .flatten()
                        .is_some_and(|m| m.source.starts_with("pixel-art::"))
                {
                    handle_cache_dir(&path, &mut stats, delete);
                    continue;
                }
                if (name.starts_with("RingoFoldersLight-")
                    || name.starts_with("RingoFoldersDark-")
                    || is_static_accent_dir(&name, &["Ringo-Light-", "Ringo-Dark-"]))
                    && accent_io::read_marker(&path.join(accent_io::MARKER_NAME))
                        .ok()
                        .flatten()
                        .is_some_and(|m| m.owner == accent_io::OWNER)
                {
                    handle_cache_dir(&path, &mut stats, delete);
                }
            }
        }

        if let Ok(entries) = fs::read_dir(data_root.join("themes")) {
            for ent in entries.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                let path = ent.path();
                if is_static_accent_dir(&name, &["Ringo-Light-", "Ringo-Dark-"])
                    && !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                    && path.is_dir()
                    && accent_io::read_marker(&path.join(accent_io::MARKER_NAME))
                        .ok()
                        .flatten()
                        .is_some_and(|m| m.owner == accent_io::OWNER)
                {
                    handle_cache_dir(&path, &mut stats, delete);
                }
            }
        }

        if let Ok(entries) = fs::read_dir(cfg_root.join("Kvantum")) {
            for ent in entries.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                let path = ent.path();
                if is_static_accent_dir(&name, &["RingoAccentLight-", "RingoAccentDark-"])
                    && !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                    && path.is_dir()
                    && accent_io::read_marker(&path.join(accent_io::MARKER_NAME))
                        .ok()
                        .flatten()
                        .is_some_and(|m| m.owner == accent_io::OWNER)
                {
                    handle_cache_dir(&path, &mut stats, delete);
                }
            }
        }

        if let Ok(entries) = fs::read_dir(data_root.join("fcitx5").join("themes")) {
            for ent in entries.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                let path = ent.path();
                if is_static_accent_dir(&name, &["RingoAccentLight-", "RingoAccentDark-"])
                    && !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                    && path.is_dir()
                    && accent_io::read_marker(&path.join(accent_io::MARKER_NAME))
                        .ok()
                        .flatten()
                        .is_some_and(|m| m.owner == accent_io::OWNER)
                {
                    handle_cache_dir(&path, &mut stats, delete);
                }
            }
        }
    }

    // Pixel-art Stage-1 grid caches, state JSONs, and normalized icon state JSON.
    let state_ringo = state_dir.join("ringo");
    handle_cache_file(&state_ringo.join("normalized-icons-v1.json"), &mut stats, delete);
    if let Ok(entries) = fs::read_dir(&state_ringo) {
        for ent in entries.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            let path = ent.path();
            if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            if name.starts_with("pixel-art-grid-") && path.is_dir() {
                handle_cache_dir(&path, &mut stats, delete);
            } else if name.starts_with("pixel-art-icons")
                && name.ends_with(".json")
                && path.is_file()
            {
                handle_cache_file(&path, &mut stats, delete);
            }
        }
    }

    stats
}

pub fn measure_appearance_caches() -> CacheClearStats {
    scan_or_clear_appearance_caches(&appearance_roots(), &before_light::state_home(), false)
}

pub fn clear_appearance_caches() -> CacheClearStats {
    scan_or_clear_appearance_caches(&appearance_roots(), &before_light::state_home(), true)
}

pub fn clear_appearance_caches_in(
    roots: &[(PathBuf, PathBuf, bool)],
    state_dir: &Path,
) -> CacheClearStats {
    scan_or_clear_appearance_caches(roots, state_dir, true)
}

/// Ensures `~/.local/share/icons/Ringo-Icons-PixelArt-<rrggbb>` is generated from
/// iPhone-style icons using `accent_hex`. Generated accent themes remain cached on
/// disk for instant switching back.
pub fn ensure_pixel_art_icons_generated(accent_hex: &str, result: &mut ApplyResult) -> bool {
    let desktop_dirs = normalize_icons::default_desktop_dirs();
    let icon_dirs = normalize_icons::default_icon_dirs();
    let pixmap_dirs = normalize_icons::default_pixmap_dirs();
    let primary_themes = normalize_icons::default_pixel_art_primary_themes();
    let out_dir = normalize_icons::default_pixel_art_output_dir_for_accent(accent_hex);
    let state_file = normalize_icons::default_pixel_art_state_file_for_accent(accent_hex);
    let grid_cache_dir = normalize_icons::default_pixel_art_grid_cache_dir();
    match normalize_icons::run_pixel_art_with_accent(
        &desktop_dirs,
        &icon_dirs,
        &pixmap_dirs,
        &primary_themes,
        accent_hex,
        &out_dir,
        &state_file,
        &grid_cache_dir,
    ) {
        Ok(stats) => {
            if stats.processed > 0 || stats.removed > 0 {
                result.changed.push(out_dir);
                result.kinds.insert("icons");
            }
            true
        }
        Err(e) => {
            log_msg(&format!("pixel-art icon generation failed: {e}"));
            result.problems += 1;
            false
        }
    }
}

/// Creates or updates `<data_root>/icons/Ringo-PixelArt-<base_theme>-<rrggbb>/index.theme`
/// with `Inherits=Ringo-Icons-PixelArt-<rrggbb>,<base_theme>`. Previously generated
/// wrappers are kept cached on disk for instant switching.
pub fn ensure_pixel_art_wrapper(
    data_root: &Path,
    base_theme: &str,
    accent_hex: &str,
    result: &mut ApplyResult,
) -> Result<String, String> {
    let base_clean = ringo_common::icon_style::strip_pixel_art_wrapper(base_theme).trim();
    if base_clean.is_empty()
        || base_clean.contains('/')
        || base_clean.contains('\\')
        || base_clean.contains(',')
        || base_clean == "."
        || base_clean == ".."
    {
        return Err(format!("invalid base icon theme for pixel-art wrapper: {base_theme:?}"));
    }
    let slug = ringo_common::icon_style::accent_hex_slug(accent_hex);
    let wrapper = ringo_common::icon_style::pixel_art_wrapper_name_for_accent(base_clean, &slug);
    let pixel_theme = ringo_common::icon_style::pixel_art_theme_name_for_accent(&slug);
    let target = data_root.join("icons").join(&wrapper);
    accent_io::safe_under_trusted(&target, data_root).map_err(|e| e.0)?;
    if fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("symlink pixel-art wrapper dir: {}", target.display()));
    }

    let content = format!(
        "[Icon Theme]\n\
Name={wrapper}\n\
Comment=Icons8-style accent-colored pixel art app icon wrapper over {base_clean} (#{slug})\n\
Inherits={pixel_theme},{base_clean}\n\
Directories=apps/256\n\
\n\
[apps/256]\n\
Size=256\n\
Context=Applications\n\
Type=Scalable\n\
MinSize=16\n\
MaxSize=512\n"
    );
    let expected_marker_src = format!("pixel-art::{base_clean}::{slug}");
    let idx_path = target.join("index.theme");
    let marker_path = target.join(accent_io::MARKER_NAME);
    let cache_file = target.join("icon-theme.cache");
    let apps_dir = target.join("apps/256");
    let apps_has_entries = fs::read_dir(&apps_dir)
        .ok()
        .is_some_and(|mut d| d.next().is_some());

    // O(1) cache hit: avoid rewriting files or spawning gtk-update-icon-cache.
    // Note: wrapper `apps/256` is normally empty because icons live in the inherited
    // `Ringo-Icons-PixelArt-<rrggbb>` theme, and `gtk-update-icon-cache` skips writing
    // `icon-theme.cache` for empty icon themes.
    let cache_fresh = if apps_has_entries {
        let idx_mtime = fs::metadata(&idx_path).and_then(|m| m.modified()).ok();
        let cache_mtime = fs::metadata(&cache_file).and_then(|m| m.modified()).ok();
        matches!((idx_mtime, cache_mtime), (Some(im), Some(cm)) if cm >= im)
    } else {
        true
    };
    if target.is_dir()
        && apps_dir.is_dir()
        && cache_fresh
        && fs::read_to_string(&idx_path).ok().as_deref() == Some(content.as_str())
        && accent_io::read_marker(&marker_path)
            .ok()
            .flatten()
            .is_some_and(|m| m.source == expected_marker_src)
    {
        return Ok(wrapper);
    }

    fs::create_dir_all(&apps_dir).map_err(|e| format!("{}: {e}", apps_dir.display()))?;
    let idx_changed =
        accent_io::atomic_text(&idx_path, &content, data_root).map_err(|e| e.0)?;

    let marker_payload = serde_json::to_string(&accent_io::MarkerData {
        owner: accent_io::OWNER.to_string(),
        version: accent_io::VERSION,
        source: expected_marker_src,
    })
    .map_err(|e| e.to_string())?;
    let _ = accent_io::atomic_text(&marker_path, &marker_payload, data_root);

    if idx_changed || (apps_has_entries && !cache_file.is_file()) {
        if apps_has_entries {
            let _ = Command::new("gtk-update-icon-cache")
                .args(["--force", "--ignore-theme-index"])
                .arg(&target)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        result.changed.push(target);
        result.kinds.insert("icons");
    } else if apps_has_entries {
        let _ = accent_io::refresh_icon_cache(&target, data_root);
    }
    Ok(wrapper)
}

pub fn apply_mode(mode: &str, accent: Option<&str>) -> ApplyResult {
    if let Ok(accent_env) = std::env::var("RINGO_APPEARANCE_ACCENT_ASSETS") {
        return accent_runtime::apply_with_accent(&accent_env, mode, accent);
    }

    let names = names_for(mode);
    let mut result = ApplyResult::default();
    let active_icon_name = if is_pixel_art_icon_style() {
        let accent_hex = read_native_accent_hex();
        if ensure_pixel_art_icons_generated(&accent_hex, &mut result) {
            ensure_pixel_art_wrapper(&host_data_home(), names.icon_theme, &accent_hex, &mut result)
                .unwrap_or_else(|e| {
                    log_msg(&format!("pixel-art wrapper: {e}"));
                    names.icon_theme.to_string()
                })
        } else {
            names.icon_theme.to_string()
        }
    } else {
        names.icon_theme.to_string()
    };
    let host = host_config_home();
    let mut roots = vec![host.clone()];
    roots.extend(flatpak_config_homes());
    let store = BeforeLight::new();
    let qtct = qtct_spec();

    let mut reasons = Vec::new();
    let any_kg = roots.iter().any(|r| {
        let p = r.join("kdeglobals");
        p.exists() || fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink())
    });
    let kde = if mode == "dark" || any_kg {
        match load_kde_scheme(names_for("light").kde_colors) {
            Ok(light_scheme) => Some(kdeglobals_spec(Some(light_scheme))),
            Err(reason) => {
                if mode == "light" {
                    reasons.push(reason);
                    None
                } else {
                    Some(kdeglobals_spec(None))
                }
            }
        }
    } else {
        None
    };

    let mut missing: BTreeMap<String, usize> = BTreeMap::new();
    for root in &roots {
        for gen in ["gtk-3.0", "gtk-4.0"] {
            let cs = if *root == host && gen == "gtk-4.0" {
                Some(mode)
            } else {
                None
            };
            edit_file(&root.join(gen).join("settings.ini"), "gtk", &mut result, |ini| {
                ini.set(Some("Settings"), "gtk-theme-name", names.gtk_theme);
                ini.set(Some("Settings"), "gtk-icon-theme-name", &active_icon_name);
                if let Some(scheme) = cs {
                    ini.set(Some("Settings"), "gtk-interface-color-scheme", scheme);
                }
                ini.remove(Some("Settings"), "gtk-application-prefer-dark-theme");
            });
        }

        let kvconfig = root.join("Kvantum").join("kvantum.kvconfig");
        if mode == "light" && kvconfig.exists() && !kvantum_theme_present(root, names.kvantum) {
            *missing
                .entry(format!("Kvantum のテーマ {}", names.kvantum))
                .or_insert(0) += 1;
        } else {
            edit_file(&kvconfig, "qt", &mut result, |ini| {
                kvconfig_set(ini, names.kvantum);
            });
        }

        for qtct_name in ["qt5ct", "qt6ct"] {
            edit_restorable(
                &root.join(qtct_name).join(format!("{qtct_name}.conf")),
                "qt",
                &qtct,
                mode,
                &store,
                true,
                &mut result,
            );
        }

        let classicui = root.join("fcitx5").join("conf").join("classicui.conf");
        if mode == "light"
            && *root != host
            && classicui.exists()
            && !flatpak_fcitx_theme_present(root, names.fcitx)
        {
            *missing
                .entry(format!("fcitx5 のテーマ {}", names.fcitx))
                .or_insert(0) += 1;
        } else if edit_file(&classicui, "fcitx", &mut result, |ini| {
            ini.set(None, "Theme", names.fcitx);
            ini.set(None, "DarkTheme", FCITX_DARK_THEME);
            ini.set(None, "UseDarkTheme", "True");
        }) && *root == host
        {
            result.host_fcitx_changed = true;
        }

        if let Some(ref kde_spec) = kde {
            edit_restorable(
                &root.join("kdeglobals"),
                "qt",
                kde_spec,
                mode,
                &store,
                true,
                &mut result,
            );
        }

        let scheme_file = format!("{}.colors", names.kdenlive_colors);
        for rc_name in KDENLIVE_RC_NAMES {
            let rc = root.join(rc_name);
            if rc.exists() && !kde_color_scheme_present(&scheme_file) {
                *missing
                    .entry(format!("KDE の配色 {scheme_file}"))
                    .or_insert(0) += 1;
            } else {
                edit_file(&rc, "kdenlive", &mut result, |ini| {
                    edit_kdenlive(ini, mode, None);
                });
            }
        }
    }

    for (what, count) in missing {
        log_msg(&format!(
            "{what} がまだ無いので、{count} 箇所は前の名前のまま (次のログインで配られる)"
        ));
    }
    for r in reasons {
        log_msg(&r);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accent_io::install_tree;
    use std::os::unix::fs::symlink;

    #[test]
    fn kdenlive_respects_user_choice_and_first_run_mark() {
        let mut first_run = IniText::from_str_text("[UiSettings]\nColorScheme=BreezeDark\n");
        edit_kdenlive(&mut first_run, "light", None);
        assert_eq!(first_run.get(Some("UiSettings"), "ColorScheme").as_deref(), Some("RingoLight"));
        assert!(first_run.get(Some("UiSettings"), KDENLIVE_MARK).is_none());

        let mut initialized = IniText::from_str_text("[version]\nVersion=1\n[UiSettings]\nColorScheme=BreezeDark\n");
        edit_kdenlive(&mut initialized, "light", None);
        assert_eq!(initialized.get(Some("UiSettings"), KDENLIVE_MARK).as_deref(), Some("RingoLight.colors"));

        initialized.set(Some("UiSettings"), "ColorScheme", "RingoDark");
        edit_kdenlive(&mut initialized, "light", None);
        assert_eq!(initialized.get(Some("UiSettings"), KDENLIVE_MARK).as_deref(), Some(KDENLIVE_USER_CHOICE));
        assert_eq!(initialized.get(Some("UiSettings"), "ColorScheme").as_deref(), Some("RingoDark"));
    }

    #[test]
    fn accent_io_rejects_symlinks_and_unowned_targets() {
        let td = tempfile::tempdir().unwrap();
        let trusted = td.path().join("data");
        let root = td.path().join("assets");
        fs::create_dir_all(&trusted).unwrap();
        fs::create_dir_all(root.join("icons/Ringo-Light-blue")).unwrap();
        fs::write(
            root.join("icons/Ringo-Light-blue/index.theme"),
            "[Icon Theme]\nName=Ringo-Light-blue\n",
        )
        .unwrap();

        let unowned = trusted.join("icons/Ringo-Light-blue");
        fs::create_dir_all(&unowned).unwrap();
        assert!(install_tree(&root, "icons/Ringo-Light-blue", &unowned, &trusted).is_err());

        let clean = trusted.join("icons/Ringo-Light-blue-clean");
        assert!(install_tree(&root, "icons/Ringo-Light-blue", &clean, &trusted).unwrap());
        assert!(!install_tree(&root, "icons/Ringo-Light-blue", &clean, &trusted).unwrap());

        symlink(&root, trusted.join("sym-escape")).unwrap();
        assert!(accent_io::safe_under_trusted(&trusted.join("sym-escape/foo"), &trusted).is_err());
    }

    #[test]
    fn restorable_roundtrip_preserves_original_dark_bytes() {
        let original = b"[General]\nColorScheme=CosmicDark\n# user comment\n\n[Icons]\nTheme=breeze-dark\n";
        let qtct_orig = b"[Appearance]\ncustom_palette=false\n";
        let td = tempfile::tempdir().unwrap();
        let store = BeforeLight {
            directory: td.path().join("before-light"),
        };
        let qtct_path = td.path().join("qt6ct.conf");
        fs::write(&qtct_path, qtct_orig).unwrap();
        let spec = qtct_spec();
        let mut res = ApplyResult::default();
        assert!(edit_restorable(&qtct_path, "qt", &spec, "light", &store, true, &mut res));
        let mid = IniText::from_bytes(&fs::read(&qtct_path).unwrap());
        assert_eq!(mid.get(Some("Appearance"), "icon_theme").as_deref(), Some("Ringo-Icons-Light"));
        assert!(edit_restorable(&qtct_path, "qt", &spec, "dark", &store, true, &mut res));
        assert_eq!(fs::read(&qtct_path).unwrap(), qtct_orig);

        let mut kde_ini = IniText::from_bytes(original);
        kde_ini.set(Some("General"), "ColorScheme", "RingoLight");
    }

    #[test]
    fn pixel_art_wrapper_creates_valid_index_theme() {
        let td = tempfile::tempdir().unwrap();
        let data = td.path().join("data");
        let mut res = ApplyResult::default();
        let wrapper =
            ensure_pixel_art_wrapper(&data, "Ringo-PixelArt-Ringo-Dark-blue-3584e4", "#e62d42", &mut res)
                .unwrap();
        assert_eq!(wrapper, "Ringo-PixelArt-Ringo-Dark-blue-e62d42");
        let idx = fs::read_to_string(data.join("icons").join(&wrapper).join("index.theme")).unwrap();
        assert!(idx.contains("Name=Ringo-PixelArt-Ringo-Dark-blue-e62d42"));
        assert!(idx.contains("Inherits=Ringo-Icons-PixelArt-e62d42,Ringo-Dark-blue"));
        assert!(idx.contains("Directories=apps/256"));
        assert!(idx.contains("[apps/256]"));
        assert!(data.join("icons").join(&wrapper).join("apps/256").is_dir());
        assert!(data.join("icons").join(&wrapper).join(accent_io::MARKER_NAME).is_file());
        assert!(ensure_pixel_art_wrapper(&data, "../escape", "#e62d42", &mut res).is_err());

        // Switching accent retains BOTH managed wrapper directories for instant switch-back.
        let w2 = ensure_pixel_art_wrapper(&data, &wrapper, "#3a944a", &mut res).unwrap();
        assert_eq!(w2, "Ringo-PixelArt-Ringo-Dark-blue-3a944a");
        assert!(data.join("icons").join(&wrapper).is_dir());
        assert!(data.join("icons").join(&w2).is_dir());

        // Re-calling on the previously cached wrapper is a fast cache hit (no new changes).
        let changed_before = res.changed.len();
        let w_again = ensure_pixel_art_wrapper(&data, "Ringo-Dark-blue", "#e62d42", &mut res).unwrap();
        assert_eq!(w_again, wrapper);
        assert_eq!(res.changed.len(), changed_before);

        // Explicit cache clear removes both wrappers and reports freed bytes.
        let cleared = clear_appearance_caches_in(
            &[(td.path().join("cfg"), data.clone(), true)],
            &td.path().join("state"),
        );
        assert!(cleared.removed_dirs >= 2);
        assert!(cleared.freed_bytes > 0);
        assert!(!data.join("icons").join(&wrapper).exists());
        assert!(!data.join("icons").join(&w2).exists());
    }
}
