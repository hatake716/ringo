//! Discover `lsfg-vk.dll` (preferred) or `Lossless.dll` across Steam libraries
//! (`appmanifest_993090.acf` & `libraryfolders.vdf`).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use crate::vdf::{read_metadata, VdfValue};

pub const APP_ID: &str = "993090";
pub const DEFAULT_INSTALL_DIR: &str = "Lossless Scaling";
pub const DLL_CANDIDATES: [&str; 2] = ["lsfg-vk.dll", "Lossless.dll"];

const ELOOP_ERRNO: i32 = 40;

fn resolve_non_strict(path: &Path) -> io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    match fs::canonicalize(&abs) {
        Ok(canonical) => return Ok(canonical),
        Err(err) if err.raw_os_error() == Some(ELOOP_ERRNO) => return Err(err),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    // Walk ancestors until an existing prefix can be canonicalized, then normalize tail components.
    for ancestor in abs.ancestors().skip(1) {
        match fs::canonicalize(ancestor) {
            Ok(mut resolved) => {
                let Ok(tail) = abs.strip_prefix(ancestor) else {
                    break;
                };
                for comp in tail.components() {
                    match comp {
                        Component::Normal(part) => resolved.push(part),
                        Component::ParentDir => {
                            resolved.pop();
                        }
                        Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
                    }
                }
                if let Ok(canonical) = fs::canonicalize(&resolved) {
                    return Ok(canonical);
                }
                return Ok(resolved);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        }
    }

    Ok(abs)
}

pub fn unique_paths<I>(paths: I) -> Vec<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        let Ok(resolved) = resolve_non_strict(&path) else {
            continue;
        };
        if seen.insert(resolved.clone()) {
            out.push(resolved);
        }
    }
    out
}

pub fn steam_roots(home: &Path, xdg_data_home: Option<&OsStr>) -> Vec<PathBuf> {
    let data_home = xdg_data_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let mut roots = Vec::new();
    if data_home.is_absolute() {
        roots.push(data_home.join("Steam"));
    }
    roots.push(home.join(".local/share/Steam"));
    roots.push(home.join(".steam/steam"));
    roots.push(home.join(".steam/root"));
    unique_paths(roots)
}

pub fn registered_libraries(root: &Path) -> Vec<PathBuf> {
    let doc = read_metadata(&root.join("steamapps/libraryfolders.vdf"));
    let Some(folders) = doc.get_ci_map("libraryfolders") else {
        return Vec::new();
    };

    let mut entries: Vec<(u128, &VdfValue)> = folders
        .entries
        .iter()
        .filter_map(|(key, val)| {
            if !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()) {
                key.parse::<u128>().ok().map(|idx| (idx, val))
            } else {
                None
            }
        })
        .collect();
    entries.sort_by_key(|(idx, _)| *idx);

    let mut libraries = Vec::new();
    for (_, entry) in entries {
        let raw_path = match entry {
            VdfValue::Map(map) => map.get_ci_str("path"),
            VdfValue::Str(s) => Some(s.as_str()),
        };
        if let Some(value) = raw_path {
            if !value.is_empty() {
                let p = PathBuf::from(value);
                if p.is_absolute() {
                    libraries.push(p);
                }
            }
        }
    }
    libraries
}

pub fn install_dirs(library: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let doc = read_metadata(&library.join(format!("steamapps/appmanifest_{APP_ID}.acf")));
    if let Some(state) = doc.get_ci_map("AppState") {
        let installdir = state.get_ci_str("installdir");
        let app_id = state.get_ci_str("appid");
        if let Some(value) = installdir {
            if !value.is_empty() && matches!(app_id, None | Some(APP_ID)) {
                let candidate = Path::new(value);
                if !candidate.is_absolute()
                    && !candidate
                        .components()
                        .any(|c| matches!(c, Component::ParentDir))
                {
                    dirs.push(candidate.to_path_buf());
                }
            }
        }
    }
    dirs.push(PathBuf::from(DEFAULT_INSTALL_DIR));
    dirs
}

pub fn find_dll_with(home: &Path, xdg_data_home: Option<&OsStr>) -> Option<PathBuf> {
    let roots = steam_roots(home, xdg_data_home);
    // Prefer a live installation in a client root over stale copies in other libraries.
    let mut libraries = roots.clone();
    for root in &roots {
        libraries.extend(registered_libraries(root));
    }

    for library in unique_paths(libraries) {
        for install_dir in install_dirs(&library) {
            for dll_name in DLL_CANDIDATES {
                let candidate = library
                    .join("steamapps/common")
                    .join(&install_dir)
                    .join(dll_name);
                if !candidate.is_file() {
                    continue;
                }
                let Ok(mut file) = File::open(&candidate) else {
                    continue;
                };
                let mut byte = [0u8; 1];
                if file.read(&mut byte).ok() == Some(1) {
                    if let Ok(resolved) = fs::canonicalize(&candidate) {
                        return Some(resolved);
                    }
                }
            }
        }
    }
    None
}

pub fn find_dll_from_env() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
    find_dll_with(&home, xdg_data_home.as_deref())
}

pub fn run_find_dll_cli() -> i32 {
    match find_dll_from_env() {
        Some(path) => {
            println!("{}", path.display());
            0
        }
        None => {
            eprintln!(
                "エラー: Steam ライブラリ内に Lossless.dll が見つかりません。\
                 Lossless Scaling のインストールを確認するか、--dll PATH で指定してください。"
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdf::METADATA_LIMIT;
    use std::io::Write;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempTree {
        root: PathBuf,
        home: PathBuf,
        steam_root: PathBuf,
    }

    impl TempTree {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "steam-dual-gpu-dll-test-{name}-{}-{nanos}",
                std::process::id()
            ));
            let home = root.join("home");
            fs::create_dir_all(&home).unwrap();
            let steam_root = home.join(".local/share/Steam");
            Self {
                root,
                home,
                steam_root,
            }
        }

        fn write_vdf(&self, path: &Path, text: &str) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, text).unwrap();
        }

        fn write_library_folders(&self, body: &str) {
            self.write_vdf(
                &self.steam_root.join("steamapps/libraryfolders.vdf"),
                &format!("\"libraryfolders\"\n{{\n{body}\n}}\n"),
            );
        }

        fn write_dll(&self, library: &Path, install: &str, data: &[u8]) -> PathBuf {
            let path = library
                .join("steamapps/common")
                .join(install)
                .join("Lossless.dll");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, data).unwrap();
            path
        }

        fn find(&self, xdg_data_home: Option<&OsStr>) -> Option<PathBuf> {
            find_dll_with(&self.home, xdg_data_home)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn vdf_escape(s: &str) -> String {
        let mut out = String::new();
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                other => out.push(other),
            }
        }
        out
    }

    #[test]
    fn moved_from_external_library_to_client_root() {
        let t = TempTree::new("moved_root");
        let old = t.root.join("former external/SteamLibrary");
        t.write_library_folders(&format!(
            "\"0\" {{ \"path\" \"{}\" }}\n\"1\" {{ \"path\" \"{}\" }}",
            vdf_escape(&t.steam_root.to_string_lossy()),
            vdf_escape(&old.to_string_lossy())
        ));
        let expected = t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn root_copy_takes_precedence_over_registered_library_copy() {
        let t = TempTree::new("root_prec");
        let external = t.root.join("external");
        t.write_library_folders(&format!(
            "\"0\" {{ \"path\" \"{}\" }}",
            vdf_escape(&external.to_string_lossy())
        ));
        t.write_dll(&external, DEFAULT_INSTALL_DIR, b"MZ-test");
        let expected = t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn move_between_registered_libraries_is_detected_next_run() {
        let t = TempTree::new("move_lib");
        let first = t.root.join("old disk");
        let second = t.root.join("new disk");
        t.write_library_folders(&format!(
            "\"1\" {{ \"path\" \"{}\" }}\n\"2\" {{ \"path\" \"{}\" }}",
            vdf_escape(&first.to_string_lossy()),
            vdf_escape(&second.to_string_lossy())
        ));
        let previous = t.write_dll(&first, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(previous.clone()));
        fs::remove_file(&previous).unwrap();
        let expected = t.write_dll(&second, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn manifest_install_dir_and_escaped_unicode_library_path() {
        let t = TempTree::new("unicode");
        let external = t.root.join(r#"ゲーム \ disk "quoted""#);
        t.write_library_folders(&format!(
            "\"0\" {{ \"path\" \"{}\" }}\n\"1\" {{ \"path\" \"{}\" }}",
            vdf_escape(&t.steam_root.to_string_lossy()),
            vdf_escape(&external.to_string_lossy())
        ));
        let custom_dir = r#"別名 "Lossless""#;
        t.write_vdf(
            &external.join("steamapps/appmanifest_993090.acf"),
            &format!(
                "\"AppState\" {{ \"appid\" \"993090\" \"installdir\" \"{}\" }}",
                vdf_escape(custom_dir)
            ),
        );
        let expected = t.write_dll(&external, custom_dir, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn legacy_libraryfolders_layout() {
        let t = TempTree::new("legacy");
        let external = t.root.join("legacy library");
        t.write_vdf(
            &t.steam_root.join("steamapps/libraryfolders.vdf"),
            &format!(
                "\"LibraryFolders\" {{ \"TimeNextStatsReport\" \"0\" \"1\" \"{}\" }}",
                vdf_escape(&external.to_string_lossy())
            ),
        );
        let expected = t.write_dll(&external, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn stale_manifest_and_malformed_library_metadata_keep_known_root() {
        let t = TempTree::new("malformed");
        t.write_vdf(
            &t.steam_root.join("steamapps/appmanifest_993090.acf"),
            "\"AppState\" { \"appid\" \"993090\" \"installdir\" \"stale\" }",
        );
        t.write_vdf(
            &t.steam_root.join("steamapps/libraryfolders.vdf"),
            "\"libraryfolders\"\n{\n\"broken",
        );
        let expected = t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn xdg_root_and_symlink_aliases() {
        let t = TempTree::new("xdg");
        let data = t.home.join("custom data");
        let actual = data.join("Steam");
        let expected = t.write_dll(&actual, DEFAULT_INSTALL_DIR, b"MZ-test");
        fs::create_dir_all(t.home.join(".steam")).unwrap();
        symlink(&actual, t.home.join(".steam/steam")).unwrap();
        symlink(&actual, t.home.join(".steam/root")).unwrap();
        let roots = steam_roots(&t.home, Some(data.as_os_str()));
        assert_eq!(roots.iter().filter(|p| *p == &actual).count(), 1);
        assert_eq!(t.find(Some(data.as_os_str())), Some(expected));
    }

    #[test]
    fn empty_or_missing_dll_is_not_selected() {
        let t = TempTree::new("empty");
        let external = t.root.join("installed");
        t.write_library_folders(&format!(
            "\"1\" {{ \"path\" \"{}\" }}",
            vdf_escape(&external.to_string_lossy())
        ));
        t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"");
        assert_eq!(t.find(None), None);
        let expected = t.write_dll(&external, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn unreadable_root_dll_does_not_hide_accessible_library() {
        let t = TempTree::new("unreadable");
        let external = t.root.join("accessible library");
        t.write_library_folders(&format!(
            "\"1\" {{ \"path\" \"{}\" }}",
            vdf_escape(&external.to_string_lossy())
        ));
        let root_dll = t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"MZ-test");
        let mut perms = fs::metadata(&root_dll).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&root_dll, perms).unwrap();
        let expected = t.write_dll(&external, DEFAULT_INSTALL_DIR, b"MZ-test");
        let found = t.find(None);
        // Restore permissions so Drop cleans up cleanly
        let mut restore = fs::metadata(&root_dll).unwrap().permissions();
        restore.set_mode(0o644);
        let _ = fs::set_permissions(&root_dll, restore);
        assert_eq!(found, Some(expected));
    }

    #[test]
    fn oversized_metadata_is_ignored_without_losing_known_root() {
        let t = TempTree::new("oversized");
        let metadata = t.steam_root.join("steamapps/libraryfolders.vdf");
        fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        let mut file = File::create(&metadata).unwrap();
        file.write_all(&vec![b' '; METADATA_LIMIT + 1]).unwrap();
        let expected = t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }

    #[test]
    fn prefers_lsfg_vk_dll_over_lossless_dll() {
        let t = TempTree::new("prefer_lsfg");
        let _legacy = t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"MZ-legacy");
        let modern = t
            .steam_root
            .join("steamapps/common")
            .join(DEFAULT_INSTALL_DIR)
            .join("lsfg-vk.dll");
        fs::write(&modern, b"MZ-modern").unwrap();
        assert_eq!(t.find(None), Some(modern));
    }

    #[test]
    fn relative_library_and_parent_traversal_are_not_followed() {
        let t = TempTree::new("traversal");
        t.write_library_folders("\"1\" { \"path\" \"relative library\" }");
        t.write_vdf(
            &t.steam_root.join("steamapps/appmanifest_993090.acf"),
            "\"AppState\" { \"appid\" \"993090\" \"installdir\" \"../../elsewhere\" }",
        );
        let expected = t.write_dll(&t.steam_root, DEFAULT_INSTALL_DIR, b"MZ-test");
        assert_eq!(t.find(None), Some(expected));
    }
}
