//! Safe, symlink-refusing, ownership-marked runtime asset installer for
//! macOS accent themes.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MARKER_NAME: &str = ".ringo-accent";
pub const OWNER: &str = "ringo-accent";
pub const VERSION: u64 = 1;

pub const ACCENT_NAMES: &[&str] = &[
    "blue", "purple", "pink", "red", "orange", "yellow", "green", "teal", "slate",
];
pub const MODES: &[&str] = &["light", "dark"];

#[derive(Debug, Clone)]
pub struct AccentError(pub String);

impl std::fmt::Display for AccentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AccentError {}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MarkerData {
    pub owner: String,
    pub version: u64,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct AccentModeEntry {
    pub background: String,
    pub foreground: String,
    pub gtk_theme: String,
    pub icon_theme: String,
    pub kde_colors: String,
    pub kdenlive_colors: String,
    pub kvantum: String,
    pub fcitx: String,
    pub gtk_source: String,
    pub icon_source: String,
    pub kvantum_source: String,
    pub fcitx_source: String,
    pub kde_source: String,
    pub qt5ct_source: String,
    pub qt6ct_source: String,
}

#[derive(Debug, Clone)]
pub struct AccentPair {
    pub light: AccentModeEntry,
    pub dark: AccentModeEntry,
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub accents: std::collections::BTreeMap<String, AccentPair>,
}

impl Manifest {
    pub fn entry(&self, native: &str, mode: &str) -> Result<&AccentModeEntry, AccentError> {
        let pair = self
            .accents
            .get(native)
            .ok_or_else(|| AccentError(format!("unknown native {native:?}")))?;
        match mode {
            "light" => Ok(&pair.light),
            "dark" => Ok(&pair.dark),
            _ => Err(AccentError(format!("invalid mode {mode:?}"))),
        }
    }
}

pub fn marker_json(root: &Path, rel: &str) -> Result<String, AccentError> {
    let resolved = fs::canonicalize(root)
        .map_err(|e| AccentError(format!("cannot resolve root {}: {e}", root.display())))?;
    let source = format!("{}::{rel}", resolved.display());
    serde_json::to_string(&MarkerData {
        owner: OWNER.to_string(),
        version: VERSION,
        source,
    })
    .map_err(|e| AccentError(e.to_string()))
}

pub fn expected_marker_source(root: &Path, rel: &str) -> Result<String, AccentError> {
    let resolved = fs::canonicalize(root)
        .map_err(|e| AccentError(format!("cannot resolve root {}: {e}", root.display())))?;
    Ok(format!("{}::{rel}", resolved.display()))
}

pub fn marker_path(target: &Path, is_dir: bool) -> PathBuf {
    if is_dir {
        target.join(MARKER_NAME)
    } else {
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        target
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("{name}{MARKER_NAME}"))
    }
}

pub fn read_marker(mp: &Path) -> Result<Option<MarkerData>, AccentError> {
    match fs::symlink_metadata(mp) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(AccentError(format!("marker is symlink: {}", mp.display())));
            }
            if !m.is_file() {
                return Ok(None);
            }
        }
        Err(_) => return Ok(None),
    }
    let Ok(raw) = fs::read_to_string(mp) else {
        return Ok(None);
    };
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };
    let Some(obj) = data.as_object() else {
        return Ok(None);
    };
    let Some(ver) = obj.get("version").and_then(|v| v.as_u64()) else {
        return Ok(None);
    };
    if ver != VERSION {
        return Ok(None);
    }
    if obj.get("owner").and_then(|v| v.as_str()) != Some(OWNER) {
        return Ok(None);
    }
    let Some(src) = obj.get("source").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if src.is_empty() {
        return Ok(None);
    }
    Ok(Some(MarkerData {
        owner: OWNER.to_string(),
        version: VERSION,
        source: src.to_string(),
    }))
}

pub fn validate_rel(rel: &str) -> Result<(), AccentError> {
    if rel.is_empty() {
        return Err(AccentError("empty path".to_string()));
    }
    if rel.starts_with('/') {
        return Err(AccentError(format!("absolute path: {rel}")));
    }
    for part in rel.split('/') {
        if part == "." || part == ".." {
            return Err(AccentError(format!("dot/dotdot component in: {rel}")));
        }
        if part.is_empty() {
            return Err(AccentError(format!("empty component in: {rel}")));
        }
    }
    Ok(())
}

fn resolve_source(root: &Path, rel: &str) -> Result<(PathBuf, PathBuf), AccentError> {
    validate_rel(rel)?;
    let root_r = fs::canonicalize(root)
        .map_err(|e| AccentError(format!("root missing {}: {e}", root.display())))?;
    let src = fs::canonicalize(root.join(rel))
        .map_err(|_| AccentError(format!("source missing: {}", root.join(rel).display())))?;
    if !src.starts_with(&root_r) {
        return Err(AccentError(format!("source escapes root: {rel}")));
    }
    Ok((src, root_r))
}

fn check_dir_symlinks(src: &Path, root_resolved: &Path) -> Result<(), AccentError> {
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|e| AccentError(format!("read_dir {}: {e}", dir.display())))?;
        for entry in entries {
            let entry = entry.map_err(|e| AccentError(e.to_string()))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| AccentError(format!("stat {}: {e}", path.display())))?;
            if meta.file_type().is_symlink() {
                return Err(AccentError(format!(
                    "symlink in source tree: {}",
                    path.display()
                )));
            }
            let resolved = fs::canonicalize(&path).map_err(|e| AccentError(e.to_string()))?;
            if !resolved.starts_with(root_resolved) {
                return Err(AccentError(format!(
                    "symlink escape in source tree: {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

fn has_dotdot(p: &Path) -> bool {
    p.components().any(|c| matches!(c, Component::ParentDir))
}

pub fn safe_under_trusted(target: &Path, trusted: &Path) -> Result<(), AccentError> {
    if has_dotdot(target) || has_dotdot(trusted) {
        return Err(AccentError(format!(
            "dotdot in path: target={} trusted={}",
            target.display(),
            trusted.display()
        )));
    }
    let rel = target
        .strip_prefix(trusted)
        .map_err(|_| AccentError(format!("target not under trusted: {}", target.display())))?;
    if rel == Path::new("") || rel == Path::new(".") {
        return Err(AccentError("target is trusted root itself".to_string()));
    }
    let trusted_r = match fs::canonicalize(trusted) {
        Ok(root) => root,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound
            && fs::symlink_metadata(trusted)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {
            // A fresh XDG data home has no children to verify. The installer
            // creates the directory only when it commits the first asset.
            return Ok(());
        }
        Err(err) => return Err(AccentError(format!("trusted {}: {err}", trusted.display()))),
    };
    let mut current = trusted_r.clone();
    for comp in rel.components() {
        if let Component::CurDir = comp {
            continue;
        }
        current.push(comp);
        if let Ok(meta) = fs::symlink_metadata(&current) {
            if meta.file_type().is_symlink() {
                return Err(AccentError(format!(
                    "symlink in generated target path: {}",
                    current.display()
                )));
            }
            let resolved_cur = fs::canonicalize(&current).map_err(|e| AccentError(e.to_string()))?;
            if !resolved_cur.starts_with(&trusted_r) {
                return Err(AccentError(format!(
                    "path escapes trusted: {}",
                    current.display()
                )));
            }
        }
    }
    Ok(())
}

fn check_target_kind(target: &Path, expect_dir: bool) -> Result<(), AccentError> {
    let Ok(meta) = fs::symlink_metadata(target) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        return Err(AccentError(format!(
            "target is symlink: {}",
            target.display()
        )));
    }
    if expect_dir && !meta.is_dir() {
        return Err(AccentError(format!(
            "target exists but not directory: {}",
            target.display()
        )));
    }
    if !expect_dir && !meta.is_file() {
        return Err(AccentError(format!(
            "target exists but not file: {}",
            target.display()
        )));
    }
    Ok(())
}

fn validate_hex(v: Option<&Value>, label: &str) -> Result<String, AccentError> {
    let s = v
        .and_then(|x| x.as_str())
        .ok_or_else(|| AccentError(format!("{label} must be str")))?;
    let b = s.as_bytes();
    if b.len() != 7 || b[0] != b'#' || !b[1..].iter().all(|c| c.is_ascii_hexdigit()) {
        return Err(AccentError(format!("{label} invalid hex: {s:?}")));
    }
    Ok(s.to_string())
}

fn validate_source_syntax(
    rel: &str,
    expected_prefix: &str,
    expected_suffix: &str,
    label: &str,
) -> Result<(), AccentError> {
    validate_rel(rel)?;
    if !rel.starts_with(expected_prefix) {
        return Err(AccentError(format!(
            "{label} must start with {expected_prefix:?}: {rel}"
        )));
    }
    if !expected_suffix.is_empty() && !rel.ends_with(expected_suffix) {
        return Err(AccentError(format!(
            "{label} must end with {expected_suffix:?}: {rel}"
        )));
    }
    Ok(())
}

fn mode_cap(mode: &str) -> &'static str {
    if mode == "light" { "Light" } else { "Dark" }
}

pub fn load_manifest(root: &Path) -> Result<Manifest, AccentError> {
    let mf = root.join("manifest.json");
    if !mf.is_file() {
        return Err(AccentError(format!("manifest missing: {}", mf.display())));
    }
    let raw = fs::read_to_string(&mf).map_err(|e| AccentError(format!("manifest read error: {e}")))?;
    let data: Value =
        serde_json::from_str(&raw).map_err(|e| AccentError(format!("manifest read error: {e}")))?;
    let root_obj = data
        .as_object()
        .ok_or_else(|| AccentError("manifest root must be dict".to_string()))?;
    let ver = root_obj.get("version");
    if ver.and_then(|v| v.as_u64()) != Some(1) {
        return Err(AccentError(format!(
            "manifest version must be exact int 1, got {ver:?}"
        )));
    }
    let accents_obj = root_obj
        .get("accents")
        .and_then(|v| v.as_object())
        .ok_or_else(|| AccentError("accents must be dict".to_string()))?;
    if accents_obj.len() != ACCENT_NAMES.len()
        || !ACCENT_NAMES.iter().all(|a| accents_obj.contains_key(*a))
    {
        return Err(AccentError("accents keys mismatch".to_string()));
    }

    let mut accents = std::collections::BTreeMap::new();
    for &name in ACCENT_NAMES {
        let modes_obj = accents_obj[name]
            .as_object()
            .ok_or_else(|| AccentError(format!("accent {name} modes not dict")))?;
        if modes_obj.len() != 2 || !MODES.iter().all(|m| modes_obj.contains_key(*m)) {
            return Err(AccentError(format!("accent {name} modes keys mismatch")));
        }
        let parse_mode = |mode: &str| -> Result<AccentModeEntry, AccentError> {
            let entry = modes_obj[mode]
                .as_object()
                .ok_or_else(|| AccentError(format!("{name}/{mode} entry not dict")))?;
            let background = validate_hex(entry.get("background"), &format!("{name}/{mode} background"))?;
            let foreground = validate_hex(entry.get("foreground"), &format!("{name}/{mode} foreground"))?;
            let m = mode_cap(mode);
            let exp_gtk = format!("Ringo-{m}-{name}");
            let exp_kde = format!("RingoAccent{m}-{name}");

            let req_str = |k: &str| -> Result<String, AccentError> {
                entry
                    .get(k)
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
                    .ok_or_else(|| AccentError(format!("{name}/{mode} missing {k}")))
            };
            let gtk_theme = req_str("gtk-theme")?;
            if gtk_theme != exp_gtk {
                return Err(AccentError(format!(
                    "{name}/{mode} gtk-theme mismatch: {gtk_theme:?}"
                )));
            }
            let icon_theme = req_str("icon-theme")?;
            if icon_theme != exp_gtk {
                return Err(AccentError(format!(
                    "{name}/{mode} icon-theme mismatch: {icon_theme:?}"
                )));
            }
            let kde_colors = req_str("kde-colors")?;
            if kde_colors != exp_kde {
                return Err(AccentError(format!(
                    "{name}/{mode} kde-colors mismatch: {kde_colors:?}"
                )));
            }
            let kdenlive_colors = req_str("kdenlive-colors")?;
            if kdenlive_colors != exp_kde {
                return Err(AccentError(format!(
                    "{name}/{mode} kdenlive-colors mismatch: {kdenlive_colors:?}"
                )));
            }
            let kvantum = req_str("kvantum")?;
            if kvantum != exp_kde {
                return Err(AccentError(format!(
                    "{name}/{mode} kvantum mismatch: {kvantum:?}"
                )));
            }
            let fcitx = req_str("fcitx")?;
            if fcitx != exp_kde {
                return Err(AccentError(format!("{name}/{mode} fcitx mismatch: {fcitx:?}")));
            }

            let gtk_source = entry.get("gtk-source").and_then(|v| v.as_str()).unwrap_or("");
            let icon_source = entry.get("icon-source").and_then(|v| v.as_str()).unwrap_or("");
            let kvantum_source = entry.get("kvantum-source").and_then(|v| v.as_str()).unwrap_or("");
            let fcitx_source = entry.get("fcitx-source").and_then(|v| v.as_str()).unwrap_or("");
            let kde_source = entry.get("kde-source").and_then(|v| v.as_str()).unwrap_or("");
            let qt5ct_source = entry.get("qt5ct-source").and_then(|v| v.as_str()).unwrap_or("");
            let qt6ct_source = entry.get("qt6ct-source").and_then(|v| v.as_str()).unwrap_or("");

            validate_source_syntax(gtk_source, "themes/", "", &format!("{name}/{mode} gtk-source"))?;
            validate_source_syntax(icon_source, "icons/", "", &format!("{name}/{mode} icon-source"))?;
            validate_source_syntax(kvantum_source, "Kvantum/", "", &format!("{name}/{mode} kvantum-source"))?;
            validate_source_syntax(fcitx_source, "fcitx5/themes/", "", &format!("{name}/{mode} fcitx-source"))?;
            validate_source_syntax(kde_source, "color-schemes/", ".colors", &format!("{name}/{mode} kde-source"))?;
            validate_source_syntax(qt5ct_source, "qt5ct/", ".conf", &format!("{name}/{mode} qt5ct-source"))?;
            validate_source_syntax(qt6ct_source, "qt6ct/", ".conf", &format!("{name}/{mode} qt6ct-source"))?;

            let checks = [
                ("gtk-source", gtk_source, format!("themes/{gtk_theme}")),
                ("icon-source", icon_source, format!("icons/{icon_theme}")),
                ("kvantum-source", kvantum_source, format!("Kvantum/{kvantum}")),
                ("fcitx-source", fcitx_source, format!("fcitx5/themes/{fcitx}")),
                ("kde-source", kde_source, format!("color-schemes/{kde_colors}.colors")),
                ("qt5ct-source", qt5ct_source, format!("qt5ct/{kde_colors}.conf")),
                ("qt6ct-source", qt6ct_source, format!("qt6ct/{kde_colors}.conf")),
            ];
            for (k, actual, expected) in checks {
                if actual != expected {
                    return Err(AccentError(format!(
                        "{name}/{mode} {k} exact mismatch: {actual:?} != {expected:?}"
                    )));
                }
            }

            Ok(AccentModeEntry {
                background,
                foreground,
                gtk_theme,
                icon_theme,
                kde_colors,
                kdenlive_colors,
                kvantum,
                fcitx,
                gtk_source: gtk_source.to_string(),
                icon_source: icon_source.to_string(),
                kvantum_source: kvantum_source.to_string(),
                fcitx_source: fcitx_source.to_string(),
                kde_source: kde_source.to_string(),
                qt5ct_source: qt5ct_source.to_string(),
                qt6ct_source: qt6ct_source.to_string(),
            })
        };

        accents.insert(
            name.to_string(),
            AccentPair {
                light: parse_mode("light")?,
                dark: parse_mode("dark")?,
            },
        );
    }

    Ok(Manifest { accents })
}

fn copy_tree_fix_perms(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755))?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        let meta = fs::metadata(&sp)?;
        if meta.is_dir() {
            copy_tree_fix_perms(&sp, &dp)?;
        } else {
            fs::copy(&sp, &dp)?;
            fs::set_permissions(&dp, fs::Permissions::from_mode(0o644))?;
        }
    }
    Ok(())
}

fn create_temp_dir_in(parent: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    let pid = std::process::id();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0..64u32 {
        let p = parent.join(format!("{prefix}{pid}.{nonce}.{attempt}"));
        match fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate staging directory",
    ))
}

fn create_temp_file_in(parent: &Path, prefix: &str) -> std::io::Result<(File, PathBuf)> {
    let pid = std::process::id();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0..64u32 {
        let p = parent.join(format!("{prefix}{pid}.{nonce}.{attempt}"));
        match OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .mode(0o600)
            .open(&p)
        {
            Ok(f) => return Ok((f, p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate temp file",
    ))
}

pub fn refresh_icon_cache(target: &Path, trusted: &Path) -> Result<bool, AccentError> {
    let cache = target.join("icon-theme.cache");
    let Ok(meta) = fs::symlink_metadata(&cache) else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() {
        return Err(AccentError(format!(
            "icon cache is symlink: {}",
            cache.display()
        )));
    }
    safe_under_trusted(&cache, trusted)?;
    if !meta.is_file() {
        return Err(AccentError(format!(
            "icon cache not regular file: {}",
            cache.display()
        )));
    }

    let mtime_ns = |m: &fs::Metadata| -> i64 {
        use std::os::unix::fs::MetadataExt;
        m.mtime() * 1_000_000_000 + m.mtime_nsec()
    };
    let dir_meta = fs::metadata(target).map_err(|e| AccentError(e.to_string()))?;
    let idx_meta = fs::metadata(target.join("index.theme")).map_err(|e| AccentError(e.to_string()))?;
    let cache_ns = mtime_ns(&meta);
    let required_ns = mtime_ns(&dir_meta).max(mtime_ns(&idx_meta));
    if cache_ns >= required_ns {
        return Ok(false);
    }

    let ts = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        libc::timespec {
            tv_sec: required_ns.div_euclid(1_000_000_000),
            tv_nsec: required_ns.rem_euclid(1_000_000_000),
        },
    ];
    let cpath = std::ffi::CString::new(cache.as_os_str().as_bytes())
        .map_err(|e| AccentError(e.to_string()))?;
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), ts.as_ptr(), 0) };
    if rc != 0 {
        return Err(AccentError(format!(
            "refresh_icon_cache failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(true)
}

pub fn install_tree(
    root: &Path,
    rel: &str,
    target: &Path,
    trusted: &Path,
) -> Result<bool, AccentError> {
    let (src, root_resolved) = resolve_source(root, rel)?;
    if !src.is_dir() {
        return Err(AccentError(format!("source not a directory: {}", src.display())));
    }
    safe_under_trusted(target, trusted)?;
    check_target_kind(target, true)?;
    let mp = marker_path(target, true);
    if fs::symlink_metadata(&mp).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(AccentError(format!("marker is symlink: {}", mp.display())));
    }
    let expected = marker_json(root, rel)?;
    let expected_src = expected_marker_source(root, rel)?;

    if target.is_dir() {
        match read_marker(&mp)? {
            Some(existing) if existing.source == expected_src => {
                if rel.starts_with("icons/") {
                    return refresh_icon_cache(target, trusted);
                }
                return Ok(false);
            }
            Some(_) => {}
            None => {
                return Err(AccentError(format!(
                    "unowned target directory, refusing overwrite: {}",
                    target.display()
                )));
            }
        }
    }

    check_dir_symlinks(&src, &root_resolved)?;
    let parent = target
        .parent()
        .ok_or_else(|| AccentError("target missing parent".to_string()))?;
    fs::create_dir_all(parent).map_err(|e| AccentError(e.to_string()))?;
    let mut staging = create_temp_dir_in(parent, ".accent-staging-")
        .map_err(|e| AccentError(e.to_string()))?;

    let mut backup: Option<PathBuf> = None;
    let res = (|| -> Result<(), AccentError> {
        copy_tree_fix_perms(&src, &staging)
            .map_err(|e| AccentError(format!("install_tree failed: {e}")))?;
        let mk_staging = staging.join(MARKER_NAME);
        fs::write(&mk_staging, expected.as_bytes())
            .map_err(|e| AccentError(format!("install_tree failed: {e}")))?;
        fs::set_permissions(&mk_staging, fs::Permissions::from_mode(0o644))
            .map_err(|e| AccentError(format!("install_tree failed: {e}")))?;

        if target.exists() {
            let bak = PathBuf::from(format!("{}.accent-backup-{}", target.display(), std::process::id()));
            fs::rename(target, &bak)
                .map_err(|e| AccentError(format!("install_tree failed: {e}")))?;
            backup = Some(bak);
        }
        if let Err(e) = fs::rename(&staging, target) {
            if let Some(ref bak) = backup {
                if bak.exists() && !target.exists() && fs::rename(bak, target).is_err() {
                    return Err(AccentError(format!(
                        "install_tree failed AND rollback failed; backup retained at: {}",
                        bak.display()
                    )));
                }
                backup = None;
            }
            return Err(AccentError(format!("install_tree failed: {e}")));
        }
        Ok(())
    })();

    if res.is_err() && staging.exists() {
        let _ = fs::remove_dir_all(&staging);
        let _ = &mut staging;
    }
    res?;

    if let Some(ref bak) = backup {
        if bak.exists() {
            let _ = fs::remove_dir_all(bak);
        }
    }
    if rel.starts_with("icons/") {
        let _ = refresh_icon_cache(target, trusted);
    }
    Ok(true)
}

pub fn install_file(
    root: &Path,
    rel: &str,
    target: &Path,
    trusted: &Path,
) -> Result<bool, AccentError> {
    let (src, _) = resolve_source(root, rel)?;
    if !src.is_file() {
        return Err(AccentError(format!("source not a file: {}", src.display())));
    }
    safe_under_trusted(target, trusted)?;
    check_target_kind(target, false)?;
    let mp = marker_path(target, false);
    if fs::symlink_metadata(&mp).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(AccentError(format!("marker is symlink: {}", mp.display())));
    }
    let expected = marker_json(root, rel)?;
    let expected_src = expected_marker_source(root, rel)?;

    if target.is_file() {
        match read_marker(&mp)? {
            Some(existing) if existing.source == expected_src => return Ok(false),
            Some(_) => {}
            None => {
                return Err(AccentError(format!(
                    "unowned target file, refusing overwrite: {}",
                    target.display()
                )));
            }
        }
    }

    let parent = target
        .parent()
        .ok_or_else(|| AccentError("target missing parent".to_string()))?;
    fs::create_dir_all(parent).map_err(|e| AccentError(e.to_string()))?;

    let (mut tmp_f, tmp_p) =
        create_temp_file_in(parent, ".accent-tmp-").map_err(|e| AccentError(e.to_string()))?;
    let (mut mk_f, mk_p) =
        create_temp_file_in(parent, ".accent-mk-").map_err(|e| AccentError(e.to_string()))?;

    let is_upgrade = target.is_file();
    let backup_p: Option<PathBuf> = if is_upgrade {
        let (f, p) = create_temp_file_in(parent, ".accent-bak-")
            .map_err(|e| AccentError(e.to_string()))?;
        drop(f);
        fs::copy(target, &p).map_err(|e| AccentError(e.to_string()))?;
        Some(p)
    } else {
        None
    };

    let mut data_committed = false;
    let mut marker_committed = false;

    let step = (|| -> Result<(), AccentError> {
        let data = fs::read(&src).map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        tmp_f.write_all(&data).map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        tmp_f.flush().map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        tmp_f.sync_all().map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        drop(tmp_f);
        fs::set_permissions(&tmp_p, fs::Permissions::from_mode(0o644))
            .map_err(|e| AccentError(format!("install_file failed: {e}")))?;

        mk_f.write_all(expected.as_bytes())
            .map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        mk_f.flush().map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        drop(mk_f);
        fs::set_permissions(&mk_p, fs::Permissions::from_mode(0o644))
            .map_err(|e| AccentError(format!("install_file failed: {e}")))?;

        fs::rename(&tmp_p, target).map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        data_committed = true;
        fs::rename(&mk_p, &mp).map_err(|e| AccentError(format!("install_file failed: {e}")))?;
        marker_committed = true;
        Ok(())
    })();

    let _ = fs::remove_file(&tmp_p);
    let _ = fs::remove_file(&mk_p);

    if let Err(err) = step {
        if !is_upgrade {
            if data_committed {
                let _ = fs::remove_file(target);
            }
            if marker_committed {
                let _ = fs::remove_file(&mp);
            }
        } else if let Some(ref bak) = backup_p {
            if bak.exists() {
                if let Err(_) = fs::rename(bak, target) {
                    return Err(AccentError(format!(
                        "install_file rollback failed; durable backup retained at: {}: {err}",
                        bak.display()
                    )));
                }
                return Err(err);
            }
        }
        if let Some(ref bak) = backup_p {
            let _ = fs::remove_file(bak);
        }
        return Err(err);
    }

    if let Some(ref bak) = backup_p {
        let _ = fs::remove_file(bak);
    }
    Ok(true)
}

pub fn atomic_text(target: &Path, text: &str, trusted: &Path) -> Result<bool, AccentError> {
    safe_under_trusted(target, trusted)?;
    if fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(AccentError(format!(
            "state file is symlink: {}",
            target.display()
        )));
    }
    let data = text.as_bytes();
    if target.is_file() {
        if let Ok(existing) = fs::read(target) {
            if existing == data {
                return Ok(false);
            }
        }
    }
    let parent = target
        .parent()
        .ok_or_else(|| AccentError("target missing parent".to_string()))?;
    fs::create_dir_all(parent).map_err(|e| AccentError(format!("atomic_text failed: {e}")))?;
    let (mut f, tmp_p) = create_temp_file_in(parent, ".accent-state-")
        .map_err(|e| AccentError(format!("atomic_text failed: {e}")))?;
    let write_res = (|| -> Result<(), String> {
        f.write_all(data).map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        fs::set_permissions(&tmp_p, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
        fs::rename(&tmp_p, target).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_p);
        return Err(AccentError(format!("atomic_text failed: {e}")));
    }
    Ok(true)
}
