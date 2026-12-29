//! Chromium app-mode launcher for Web Kindle (`org.nixos.Kindle`).

use std::fs::{self, OpenOptions};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

#[cfg(test)]
use serde::{Deserialize, Serialize};
use web_launchers_rs::{GPU_SMOOTH_SCROLL_FLAGS, RENDER_NODE_OVERRIDE, home_dir};

const KINDLE_URL: &str = "https://read.amazon.co.jp";

#[cfg(test)]
#[derive(Default, Deserialize, Serialize)]
struct LauncherState {
    #[serde(rename = "chromePid", default)]
    chrome_pid: Option<u32>,
    #[serde(rename = "chromeFinishedAt", default)]
    chrome_finished_at: Option<f64>,
}

fn data_root(home: &Path) -> PathBuf {
    home.join(".local").join("share").join("kindle")
}

fn state_file(home: &Path) -> PathBuf {
    home.join(".local").join("state").join("kindle").join("launcher.json")
}

fn prepare_dirs(home: &Path) -> std::io::Result<()> {
    if let Some(parent) = state_file(home).parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(data_root(home).join("profile"))?;
    Ok(())
}

fn write_state(home: &Path, chrome_pid: u32) {
    let path = state_file(home);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let body = serde_json::json!({ "chromePid": chrome_pid }).to_string() + "\n";
    let _ = fs::write(path, body);
}

#[cfg(test)]
fn read_state(home: &Path) -> LauncherState {
    fs::read_to_string(state_file(home))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn migrate_legacy_data(home: &Path) -> bool {
    let old_profile = home.join(".config").join("kindle-chrome");
    let new_profile = data_root(home).join("profile");
    if !old_profile.is_dir() || new_profile.exists() {
        return false;
    }
    if let Some(parent) = new_profile.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::rename(&old_profile, &new_profile).is_ok()
}

fn retire_legacy_extension(home: &Path) -> bool {
    let mut changed = false;
    let legacy_ext_dir = data_root(home).join("extensions");
    if legacy_ext_dir.is_dir() && fs::remove_dir_all(&legacy_ext_dir).is_ok() {
        changed = true;
    }

    let prefs_path = data_root(home).join("profile").join("Default").join("Preferences");
    if prefs_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&prefs_path) {
            if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(obj) = value.as_object_mut() {
                    let mut modified = false;
                    for key in ["extensions", "extensions.settings"] {
                        if obj.remove(key).is_some() {
                            modified = true;
                        }
                    }
                    if modified {
                        let tmp = prefs_path.with_extension("json.tmp");
                        if let Ok(encoded) = serde_json::to_string(&value) {
                            if fs::write(&tmp, encoded).is_ok() && fs::rename(&tmp, &prefs_path).is_ok() {
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
    }
    changed
}

fn build_command(chromium: &str, app_url: &str, extension: &str, home: &Path) -> Vec<String> {
    let mut cmd = vec![
        chromium.to_string(),
        format!("--app={app_url}"),
        format!("--user-data-dir={}", data_root(home).display()),
        "--class=kindle".to_string(),
        format!("--load-extension={extension}"),
        "--no-default-browser-check".to_string(),
        "--no-first-run".to_string(),
        "--no-service-autofill-password-export-dialog".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-features=Translate".to_string(),
        "--password-store=basic".to_string(),
        "--lang=ja-JP".to_string(),
        "--accept-lang=ja-JP,ja,en-US,en".to_string(),
        "--ozone-platform-hint=auto".to_string(),
        RENDER_NODE_OVERRIDE.to_string(),
    ];
    cmd.extend(GPU_SMOOTH_SCROLL_FLAGS.iter().map(|s| (*s).to_string()));
    cmd
}

fn run_detached(command: &[String], home: &Path) -> std::io::Result<u32> {
    let log_path = state_file(home)
        .parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .join("chromium.log");
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let log_out = OpenOptions::new().create(true).append(true).open(&log_path)?;
    let log_err = log_out.try_clone()?;

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let full_path = format!("/usr/bin:/bin:{orig_path}");

    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .env("PATH", full_path);
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    Ok(child.id())
}

fn main() -> ExitCode {
    let mut app_url = KINDLE_URL.to_string();
    let mut print_command = false;

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "usage: kindle [-h] [--url URL] [--print-command]\n\nKindle をアプリケーションウィンドウで起動する。"
                );
                return ExitCode::SUCCESS;
            }
            "--print-command" => print_command = true,
            "--url" => {
                let Some(val) = iter.next() else {
                    eprintln!("kindle: --url requires a value");
                    return ExitCode::from(2);
                };
                app_url = val;
            }
            other if other.starts_with("--url=") => {
                app_url = other["--url=".len()..].to_string();
            }
            other => {
                eprintln!("kindle: unrecognized arguments: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let chromium = std::env::var("CHROMIUM_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "@chromium@".to_string());
    let extension = std::env::var("KINDLE_EXTENSION_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "@extension@".to_string());

    let home = home_dir();
    let command = build_command(&chromium, &app_url, &extension, &home);
    if print_command {
        println!("{}", serde_json::to_string(&command).unwrap_or_else(|_| "[]".to_string()));
        return ExitCode::SUCCESS;
    }

    if !Path::new(&chromium).is_file() {
        eprintln!("Chromium が見つかりません: {chromium}");
        return ExitCode::from(1);
    }

    if let Err(err) = prepare_dirs(&home) {
        eprintln!("起動ディレクトリの準備に失敗しました: {err}");
        return ExitCode::from(1);
    }
    if migrate_legacy_data(&home) || retire_legacy_extension(&home) {
        eprintln!("Kindle: 旧データの移行処理を実行しました");
    }

    match run_detached(&command, &home) {
        Ok(pid) => {
            write_state(&home, pid);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("起動に失敗しました: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirs_state_and_command_match_contract() {
        let td = tempfile::tempdir().unwrap();
        let home = td.path();
        prepare_dirs(home).unwrap();
        assert!(data_root(home).join("profile").is_dir());
        assert_eq!(read_state(home).chrome_pid, None);
        write_state(home, 4321);
        assert_eq!(read_state(home).chrome_pid, Some(4321));

        fs::write(state_file(home), "{broken").unwrap();
        assert_eq!(read_state(home).chrome_pid, None);

        let cmd = build_command("/bin/chromium", KINDLE_URL, "/nix/store/ext", home);
        assert!(cmd.contains(&"--app=https://read.amazon.co.jp".to_string()));
        assert!(cmd.contains(&"--load-extension=/nix/store/ext".to_string()));
        assert!(cmd.contains(&"--lang=ja-JP".to_string()));
        assert!(cmd.contains(&"--ozone-platform-hint=auto".to_string()));
        assert!(cmd.contains(&"--render-node-override=/dev/dri/by-path/pci-0000:06:00.0-render".to_string()));
        for flag in GPU_SMOOTH_SCROLL_FLAGS {
            assert!(
                cmd.contains(&(*flag).to_string()),
                "missing GPU/smooth-scroll flag {flag} in kindle cmd"
            );
        }
    }

    #[test]
    fn migration_and_legacy_extension_retirement() {
        let td = tempfile::tempdir().unwrap();
        let home = td.path();
        let old = home.join(".config/kindle-chrome/Default");
        fs::create_dir_all(&old).unwrap();
        fs::write(home.join(".config/kindle-chrome/Local State"), "old").unwrap();
        assert!(migrate_legacy_data(home));
        assert!(!home.join(".config/kindle-chrome").exists());
        assert_eq!(
            fs::read_to_string(data_root(home).join("profile/Local State")).unwrap(),
            "old"
        );

        let ext_dir = data_root(home).join("extensions/bridge");
        fs::create_dir_all(&ext_dir).unwrap();
        let def_dir = data_root(home).join("profile/Default");
        fs::create_dir_all(&def_dir).unwrap();
        let prefs = def_dir.join("Preferences");
        fs::write(&prefs, r#"{"extensions":{"a":1},"other":true}"#).unwrap();
        assert!(retire_legacy_extension(home));
        assert!(!data_root(home).join("extensions").exists());
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&prefs).unwrap()).unwrap();
        assert!(saved.get("extensions").is_none());
        assert_eq!(saved.get("other").and_then(|v| v.as_bool()), Some(true));
    }
}
