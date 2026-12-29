//! Shared launcher helpers, Chromium command builders, and extension preparation
//! utilities for Web App launchers (`google-calendar`, `google-maps`,
//! `google-photos`, `kindle`, `youtube-desktop`).

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub const RENDER_NODE_OVERRIDE: &str =
    "--render-node-override=/dev/dri/by-path/pci-0000:06:00.0-render";
pub const GPU_SMOOTH_SCROLL_FLAGS: &[&str] = &[
    "--enable-gpu-rasterization",
    "--enable-smooth-scrolling",
    "--ignore-gpu-blocklist",
];

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn data_root(xdg_data_home: Option<&str>, home: &Path) -> PathBuf {
    if let Some(xdg) = xdg_data_home {
        if !xdg.is_empty() {
            let p = Path::new(xdg);
            if p.is_absolute() {
                return p.to_path_buf();
            }
        }
    }
    home.join(".local").join("share")
}

fn ensure_private_dir(path: &Path, refuse_symlinks: bool) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if refuse_symlinks && meta.file_type().is_symlink() {
                return Err(format!("Path {} is a symlink. Refusing to follow.", path.display()));
            }
            if !meta.is_dir() && (!meta.file_type().is_symlink() || refuse_symlinks) {
                return Err(format!("Path {} is not a directory.", path.display()));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(|e| e.to_string())?;
        }
        Err(err) => return Err(err.to_string()),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn prepare_dirs(app_root: &Path, refuse_symlinks: bool) -> Result<PathBuf, String> {
    ensure_private_dir(app_root, refuse_symlinks)?;
    let profile = app_root.join("profile");
    ensure_private_dir(&profile, refuse_symlinks)?;
    Ok(profile)
}

pub fn retire_legacy_extension(app_root: &Path) {
    let old = app_root.join("extension");
    let target = app_root.join("extension.disabled");
    let Ok(old_meta) = fs::symlink_metadata(&old) else {
        return;
    };
    if !old_meta.is_dir() || old_meta.file_type().is_symlink() {
        return;
    }
    if fs::symlink_metadata(&target).is_ok() {
        return;
    }
    let _ = fs::rename(&old, &target);
}

/// Atomically installs a Chromium Native Messaging host manifest inside `<profile>/NativeMessagingHosts`.
pub fn install_native_messaging_host(
    profile: &Path,
    host_name: &str,
    description: &str,
    binary_path: &str,
    allowed_origin: &str,
    refuse_symlinks: bool,
) -> Result<(), String> {
    if host_name.is_empty()
        || host_name.contains('/')
        || host_name.contains('\\')
        || host_name.contains("..")
    {
        return Err("Invalid native messaging host name.".to_string());
    }
    if binary_path.is_empty() || !Path::new(binary_path).is_absolute() {
        return Err("Native messaging host binary path must be absolute.".to_string());
    }
    if allowed_origin.is_empty() {
        return Err("Allowed origin must not be empty.".to_string());
    }

    let hosts_dir = profile.join("NativeMessagingHosts");
    ensure_private_dir(&hosts_dir, refuse_symlinks)?;

    let target = hosts_dir.join(format!("{host_name}.json"));
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if refuse_symlinks && meta.file_type().is_symlink() {
            return Err(format!(
                "Path {} is a symlink. Refusing to overwrite.",
                target.display()
            ));
        }
        if meta.is_dir() {
            return Err(format!("Path {} is a directory.", target.display()));
        }
    }

    let manifest = serde_json::json!({
        "name": host_name,
        "description": description,
        "path": binary_path,
        "type": "stdio",
        "allowed_origins": [allowed_origin],
    });
    let encoded = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())? + "\n";

    let tmp = hosts_dir.join(format!(".{host_name}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    file.write_all(encoded.as_bytes())
        .map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn exec_command(command: &[String]) -> i32 {
    if command.is_empty() {
        return 1;
    }
    let err = Command::new(&command[0]).args(&command[1..]).exec();
    eprintln!("起動に失敗しました: {err}");
    1
}

pub struct StandardAppSpec {
    pub prog: &'static str,
    pub version: &'static str,
    pub app_name: &'static str,
    pub app_class: &'static str,
    pub app_url: &'static str,
    pub window_size: &'static str,
    pub chromium_env: &'static str,
    pub chromium_fallback: &'static str,
    pub extra_args: Vec<String>,
    pub retire_legacy_ext: bool,
    pub refuse_symlinks: bool,
}

pub fn build_standard_command(spec: &StandardAppSpec, chromium: &str, profile: &Path) -> Vec<String> {
    let mut cmd = vec![
        chromium.to_string(),
        format!("--user-data-dir={}", profile.display()),
        format!("--app={}", spec.app_url),
        format!("--class={}", spec.app_class),
        format!("--name={}", spec.app_class),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        format!("--window-size={}", spec.window_size),
        "--ozone-platform-hint=auto".to_string(),
        RENDER_NODE_OVERRIDE.to_string(),
    ];
    cmd.extend(GPU_SMOOTH_SCROLL_FLAGS.iter().map(|s| (*s).to_string()));
    cmd.extend(spec.extra_args.iter().cloned());
    cmd
}

pub fn run_standard_app(spec: StandardAppSpec, argv: &[OsString]) -> ExitCode {
    run_standard_app_with_prepare(spec, argv, |_| Ok(()))
}

pub fn run_standard_app_with_prepare<F>(
    spec: StandardAppSpec,
    argv: &[OsString],
    on_profile: F,
) -> ExitCode
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let mut show_version = false;
    let mut print_command = false;

    for raw in argv {
        let arg = raw.to_string_lossy();
        match arg.as_ref() {
            "-h" | "--help" => {
                println!(
                    "usage: {} [-h] [--version] [--print-command]",
                    spec.prog
                );
                return ExitCode::SUCCESS;
            }
            "--version" => show_version = true,
            "--print-command" => print_command = true,
            other => {
                eprintln!("{}: unrecognized arguments: {other}", spec.prog);
                return ExitCode::from(2);
            }
        }
    }

    if show_version {
        println!("{}", spec.version);
        return ExitCode::SUCCESS;
    }

    unsafe {
        libc::umask(0o077);
    }

    let xdg = std::env::var("XDG_DATA_HOME").ok();
    let app_root = data_root(xdg.as_deref(), &home_dir()).join(spec.app_name);
    let profile = match prepare_dirs(&app_root, spec.refuse_symlinks) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("起動に失敗しました: {err}");
            return ExitCode::from(1);
        }
    };
    if let Err(err) = on_profile(&profile) {
        eprintln!("起動準備に失敗しました: {err}");
        return ExitCode::from(1);
    }
    if spec.retire_legacy_ext {
        retire_legacy_extension(&app_root);
    }

    let chromium = std::env::var(spec.chromium_env)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| spec.chromium_fallback.to_string());
    let command = build_standard_command(&spec, &chromium, &profile);

    if print_command {
        match serde_json::to_string(&command) {
            Ok(json) => {
                println!("{json}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("コマンド出力に失敗しました: {err}");
                return ExitCode::from(1);
            }
        }
    }

    ExitCode::from(exec_command(&command) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn build_standard_command_includes_gpu_and_smooth_scroll_flags() {
        let spec = StandardAppSpec {
            prog: "demo",
            version: "1.0",
            app_name: "demo",
            app_class: "org.nixos.Demo",
            app_url: "https://example.com",
            window_size: "1200,800",
            chromium_env: "DEMO_CHROMIUM",
            chromium_fallback: "/bin/chromium",
            extra_args: vec!["--lang=ja-JP".to_string()],
            retire_legacy_ext: false,
            refuse_symlinks: true,
        };
        let cmd = build_standard_command(&spec, "/bin/chromium", Path::new("/tmp/profile"));
        for flag in GPU_SMOOTH_SCROLL_FLAGS {
            assert!(
                cmd.contains(&(*flag).to_string()),
                "missing GPU/smooth-scroll flag {flag} in {cmd:?}"
            );
        }
        assert!(!cmd.contains(&"--enable-zero-copy".to_string()));
        assert!(cmd.contains(&"--lang=ja-JP".to_string()));
    }

    #[test]
    fn data_root_handles_absolute_unicode_and_relative_fallback() {
        let home = Path::new("/home/テスト");
        assert_eq!(
            data_root(Some("/tmp/データ/テスト"), home),
            PathBuf::from("/tmp/データ/テスト")
        );
        assert_eq!(
            data_root(Some("relative/path"), Path::new("/home/user")),
            PathBuf::from("/home/user/.local/share")
        );
        assert_eq!(
            data_root(None, Path::new("/home/user")),
            PathBuf::from("/home/user/.local/share")
        );
    }

    #[test]
    fn prepare_dirs_creates_0700_and_refuses_symlinks_when_requested() {
        let td = tempfile::tempdir().expect("tempdir");
        let app_root = td.path().join("nixos-google-maps");
        let profile = prepare_dirs(&app_root, false).expect("prepare");
        assert!(app_root.is_dir());
        assert!(profile.is_dir());
        assert_eq!(fs::metadata(&app_root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&profile).unwrap().permissions().mode() & 0o777, 0o700);

        let target = td.path().join("target");
        fs::create_dir_all(&target).unwrap();
        let sym_root = td.path().join("sym-root");
        symlink(&target, &sym_root).unwrap();
        assert!(prepare_dirs(&sym_root, true).is_err());

        let app_root2 = td.path().join("app2");
        fs::create_dir_all(&app_root2).unwrap();
        symlink(&target, app_root2.join("profile")).unwrap();
        assert!(prepare_dirs(&app_root2, true).is_err());
    }

    #[test]
    fn retire_legacy_extension_behaves_safely() {
        let td = tempfile::tempdir().expect("tempdir");
        let app_root = td.path().join("photos");
        let ext = app_root.join("extension");
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("manifest.json"), "x").unwrap();
        retire_legacy_extension(&app_root);
        assert!(!ext.exists());
        assert_eq!(
            fs::read_to_string(app_root.join("extension.disabled/manifest.json")).unwrap(),
            "x"
        );

        // Symlink untouched
        let td2 = tempfile::tempdir().expect("tempdir");
        let app_root2 = td2.path().join("photos2");
        fs::create_dir_all(&app_root2).unwrap();
        let sym = app_root2.join("extension");
        symlink(td2.path().join("outside"), &sym).unwrap();
        retire_legacy_extension(&app_root2);
        assert!(fs::symlink_metadata(&sym).unwrap().file_type().is_symlink());
        assert!(!app_root2.join("extension.disabled").exists());
    }

    #[test]
    fn install_native_messaging_host_creates_manifest_and_refuses_symlinks() {
        let td = tempfile::tempdir().expect("tempdir");
        let profile = td.path().join("profile");
        fs::create_dir_all(&profile).unwrap();

        install_native_messaging_host(
            &profile,
            "org.ringo.youtube_theme",
            "Theme host",
            "/nix/store/demo/bin/youtube-theme-host",
            "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/",
            true,
        )
        .expect("install");

        let hosts_dir = profile.join("NativeMessagingHosts");
        let manifest_path = hosts_dir.join("org.ringo.youtube_theme.json");
        assert_eq!(
            fs::metadata(&hosts_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&manifest_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(parsed["name"], "org.ringo.youtube_theme");
        assert_eq!(parsed["path"], "/nix/store/demo/bin/youtube-theme-host");
        assert_eq!(parsed["type"], "stdio");
        assert_eq!(
            parsed["allowed_origins"][0],
            "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/"
        );

        // Idempotent update overwrites cleanly.
        install_native_messaging_host(
            &profile,
            "org.ringo.youtube_theme",
            "Theme host",
            "/nix/store/demo2/bin/youtube-theme-host",
            "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/",
            true,
        )
        .expect("update");
        let parsed2: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(parsed2["path"], "/nix/store/demo2/bin/youtube-theme-host");

        // Relative binary path rejected.
        assert!(install_native_messaging_host(
            &profile,
            "org.ringo.youtube_theme",
            "Theme host",
            "relative/bin",
            "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/",
            true,
        )
        .is_err());

        // Symlink target manifest rejected.
        fs::remove_file(&manifest_path).unwrap();
        let outside = td.path().join("outside.json");
        fs::write(&outside, "{}").unwrap();
        symlink(&outside, &manifest_path).unwrap();
        assert!(install_native_messaging_host(
            &profile,
            "org.ringo.youtube_theme",
            "Theme host",
            "/nix/store/demo/bin/youtube-theme-host",
            "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/",
            true,
        )
        .is_err());

        // Symlink NativeMessagingHosts directory rejected.
        let profile2 = td.path().join("profile2");
        fs::create_dir_all(&profile2).unwrap();
        let real_dir = td.path().join("real-hosts");
        fs::create_dir_all(&real_dir).unwrap();
        symlink(&real_dir, profile2.join("NativeMessagingHosts")).unwrap();
        assert!(install_native_messaging_host(
            &profile2,
            "org.ringo.youtube_theme",
            "Theme host",
            "/nix/store/demo/bin/youtube-theme-host",
            "chrome-extension://khlcddhgakjekeiknonhjibaipkikdjg/",
            true,
        )
        .is_err());
    }
}
