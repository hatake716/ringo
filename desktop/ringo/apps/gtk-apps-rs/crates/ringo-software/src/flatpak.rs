//! Flatpak, fwupd, and NixOS declarative app integration backend.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use regex::Regex;

use crate::model::{AppPrefs, FirmwareUpdate, InstallScope, InstalledApp, RemoteInfo, UpdateItem};

/// List installed Flatpak apps (and optionally runtimes) across both user and system scopes.
pub fn list_installed() -> HashMap<String, InstalledApp> {
    let mut map = HashMap::new();
    for scope in [InstallScope::System, InstallScope::User] {
        let Ok(out) = Command::new("flatpak")
            .args([
                "list",
                scope.flag(),
                "--app",
                "--columns=application,name,version,branch,origin,size",
            ])
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 5 {
                continue;
            }
            let id = cols[0].trim().to_string();
            if id.is_empty() {
                continue;
            }
            let entry = InstalledApp {
                id: id.clone(),
                name: cols[1].trim().to_string(),
                version: cols[2].trim().to_string(),
                branch: cols[3].trim().to_string(),
                origin: cols[4].trim().to_string(),
                scope,
                installed_size: cols.get(5).map(|s| s.trim().to_string()).unwrap_or_default(),
                is_runtime: false,
            };
            // User installation overrides system if both exist.
            map.insert(id, entry);
        }
    }
    map
}

/// Query pending Flatpak updates (apps and runtimes) for user & system installations.
pub fn list_updates() -> Vec<UpdateItem> {
    let mut out_items = Vec::new();
    let mut seen: HashSet<(String, InstallScope)> = HashSet::new();

    for scope in [InstallScope::User, InstallScope::System] {
        // Apps first
        for (is_runtime, kind_flag) in [(false, "--app"), (true, "--runtime")] {
            let Ok(out) = Command::new("flatpak")
                .args([
                    "remote-ls",
                    scope.flag(),
                    "--updates",
                    kind_flag,
                    "--columns=application,name,version,branch,origin,download-size",
                ])
                .output()
            else {
                continue;
            };
            if !out.status.success() {
                continue;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() < 4 {
                    continue;
                }
                let id = cols[0].trim().to_string();
                if id.is_empty() || !seen.insert((id.clone(), scope)) {
                    continue;
                }
                out_items.push(UpdateItem {
                    id,
                    name: cols[1].trim().to_string(),
                    new_version: cols[2].trim().to_string(),
                    branch: cols[3].trim().to_string(),
                    origin: cols.get(4).map(|s| s.trim().to_string()).unwrap_or_default(),
                    scope,
                    download_size: cols.get(5).map(|s| s.trim().to_string()).unwrap_or_default(),
                    is_runtime,
                });
            }
        }
    }
    out_items
}

/// List configured Flatpak remotes across user & system installations.
pub fn list_remotes() -> Vec<RemoteInfo> {
    let mut remotes = Vec::new();
    for scope in [InstallScope::User, InstallScope::System] {
        let Ok(out) = Command::new("flatpak")
            .args([
                "remotes",
                scope.flag(),
                "--show-disabled",
                "--columns=name,title,url,options",
            ])
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.is_empty() || cols[0].trim().is_empty() {
                continue;
            }
            let options = cols.get(3).copied().unwrap_or("");
            remotes.push(RemoteInfo {
                name: cols[0].trim().to_string(),
                title: cols
                    .get(1)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && s != "-")
                    .unwrap_or_else(|| cols[0].trim().to_string()),
                url: cols.get(2).map(|s| s.trim().to_string()).unwrap_or_default(),
                scope,
                disabled: options.contains("disabled"),
            });
        }
    }
    remotes
}

/// Optional firmware update check via `fwupdmgr get-updates --json`.
pub fn check_firmware_updates() -> Vec<FirmwareUpdate> {
    let Ok(out) = Command::new("fwupdmgr")
        .args(["get-updates", "--json"])
        .output()
    else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Vec::new();
    };
    let mut res = Vec::new();
    let Some(devices) = val.get("Devices").and_then(|v| v.as_array()) else {
        return res;
    };
    for dev in devices {
        let dev_name = dev
            .get("Name")
            .and_then(|v| v.as_str())
            .unwrap_or("ファームウェア")
            .to_string();
        let cur_ver = dev
            .get("Version")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let Some(releases) = dev.get("Releases").and_then(|v| v.as_array()) else {
            continue;
        };
        if let Some(rel) = releases.first() {
            let new_ver = rel
                .get("Version")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let summary = rel
                .get("Summary")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !new_ver.is_empty() && new_ver != cur_ver {
                res.push(FirmwareUpdate {
                    device_name: dev_name,
                    current_version: cur_ver,
                    new_version: new_ver,
                    summary,
                });
            }
        }
    }
    res
}

#[derive(Clone, Debug)]
pub struct PermissionBadge {
    pub icon: &'static str,
    pub title: String,
    pub detail: String,
    pub caution: bool,
}

/// Inspect Flatpak sandbox permissions for an installed app.
pub fn inspect_permissions(app_id: &str, scope: InstallScope) -> Vec<PermissionBadge> {
    let Ok(out) = Command::new("flatpak")
        .args(["info", scope.flag(), "--show-permissions", app_id])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_permissions_ini(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_permissions_ini(ini: &str) -> Vec<PermissionBadge> {
    let mut shared: Vec<&str> = Vec::new();
    let mut sockets: Vec<&str> = Vec::new();
    let mut devices: Vec<&str> = Vec::new();
    let mut filesystems: Vec<&str> = Vec::new();

    let mut in_context = false;
    for raw in ini.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_context = line == "[Context]";
            continue;
        }
        if !in_context {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let items: Vec<&str> = v
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('!'))
                .collect();
            match k.trim() {
                "shared" => shared.extend(items),
                "sockets" => sockets.extend(items),
                "devices" => devices.extend(items),
                "filesystems" => filesystems.extend(items),
                _ => {}
            }
        }
    }

    let mut badges = Vec::new();
    if shared.contains(&"network") {
        badges.push(PermissionBadge {
            icon: "network-wireless-symbolic",
            title: "ネットワークアクセス".to_string(),
            detail: "インターネットへ接続できます".to_string(),
            caution: false,
        });
    } else {
        badges.push(PermissionBadge {
            icon: "network-offline-symbolic",
            title: "オフライン動作".to_string(),
            detail: "ネットワーク権限なし（高プライバシー）".to_string(),
            caution: false,
        });
    }

    let full_fs = filesystems
        .iter()
        .any(|f| *f == "host" || *f == "home" || f.starts_with("host:"));
    if full_fs {
        badges.push(PermissionBadge {
            icon: "folder-symbolic",
            title: "広範なファイルシステムアクセス".to_string(),
            detail: format!("アクセス対象: {}", filesystems.join(", ")),
            caution: true,
        });
    } else if !filesystems.is_empty() {
        badges.push(PermissionBadge {
            icon: "folder-symbolic",
            title: "限定的なフォルダアクセス".to_string(),
            detail: filesystems.join(", "),
            caution: false,
        });
    } else {
        badges.push(PermissionBadge {
            icon: "security-high-symbolic",
            title: "サンドボックス隔離".to_string(),
            detail: "ユーザーファイルはポータル経由でのみアクセス".to_string(),
            caution: false,
        });
    }

    if devices.contains(&"all") {
        badges.push(PermissionBadge {
            icon: "drive-harddisk-symbolic",
            title: "デバイスアクセス".to_string(),
            detail: "カメラ・USB・GPU 等のデバイスへアクセス可能".to_string(),
            caution: true,
        });
    } else if devices.contains(&"dri") {
        badges.push(PermissionBadge {
            icon: "video-display-symbolic",
            title: "GPU ハードウェアアクセラレーション".to_string(),
            detail: "OpenGL / Vulkan 描画を使用".to_string(),
            caution: false,
        });
    }

    if sockets.contains(&"pulseaudio") || sockets.contains(&"pipewire") {
        badges.push(PermissionBadge {
            icon: "audio-speakers-symbolic",
            title: "オーディオ".to_string(),
            detail: "音声の再生・録音に対応".to_string(),
            caution: false,
        });
    }

    badges
}

/// Launch an installed Flatpak app detached from our process.
pub fn launch_app(app_id: &str, scope: InstallScope) -> Result<(), String> {
    Command::new("flatpak")
        .args(["run", scope.flag(), app_id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("アプリを起動できませんでした: {e}"))
}

/// Open a URL with `xdg-open`.
pub fn open_external_url(url: &str) {
    let _ = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Execute a Flatpak command with live percentage progress reporting and cancellation support.
pub fn run_flatpak_streamed<F>(
    args: &[String],
    cancel: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f64, String),
{
    let mut child = Command::new("flatpak")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("flatpak コマンドの実行に失敗しました: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let pct_re = Regex::new(r"(\d{1,3})%").ok();

    // Drain stderr on a helper thread so it never deadlocks.
    let stderr_handle = std::thread::spawn(move || {
        let mut collected = String::new();
        if let Some(err) = stderr {
            let reader = BufReader::new(err);
            for line in reader.lines().map_while(Result::ok) {
                if !collected.is_empty() {
                    collected.push('\n');
                }
                collected.push_str(&line);
            }
        }
        collected
    });

    if let Some(out) = stdout {
        let mut reader = BufReader::new(out);
        let mut buf = Vec::new();
        let mut last_frac = 0.02f64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("操作をキャンセルしました".to_string());
            }
            buf.clear();
            match read_until_cr_or_lf(&mut reader, &mut buf) {
                Ok(0) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf).trim().to_string();
                    if line.is_empty() {
                        continue;
                    }
                    if let Some(ref re) = pct_re {
                        if let Some(caps) = re.captures(&line) {
                            if let Ok(p) = caps[1].parse::<u32>() {
                                last_frac = (p.min(100) as f64) / 100.0;
                            }
                        }
                    }
                    let summary = format_progress_line(&line);
                    on_progress(last_frac, summary);
                }
                Err(_) => break,
            }
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("flatpak プロセス待機エラー: {e}"))?;
    let err_text = stderr_handle.join().unwrap_or_default();

    if cancel.load(Ordering::Relaxed) {
        return Err("操作をキャンセルしました".to_string());
    }

    if status.success() {
        on_progress(1.0, "完了".to_string());
        Ok(())
    } else {
        let msg = err_text
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("コマンドがエラーで終了しました");
        Err(msg.to_string())
    }
}

fn read_until_cr_or_lf<R: BufRead>(reader: &mut R, out: &mut Vec<u8>) -> std::io::Result<usize> {
    let mut total = 0;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n' || b == b'\r') {
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            total += pos + 1;
            return Ok(total);
        }
        let len = available.len();
        out.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}

fn format_progress_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("downloading") {
        "ダウンロード中…".to_string()
    } else if lower.contains("installing") {
        "インストール中…".to_string()
    } else if lower.contains("updating") {
        "アップデート中…".to_string()
    } else if lower.contains("uninstalling") {
        "アンインストール中…".to_string()
    } else if lower.contains("looking for matches") {
        "パッケージを検索中…".to_string()
    } else {
        let trimmed: String = line.chars().take(60).collect();
        trimmed
    }
}

pub fn build_update_args(app_id: &str, scope: InstallScope) -> Vec<String> {
    vec![
        "update".to_string(),
        scope.flag().to_string(),
        "-y".to_string(),
        "--noninteractive".to_string(),
        app_id.to_string(),
    ]
}

pub fn build_update_all_args(scope: InstallScope) -> Vec<String> {
    vec![
        "update".to_string(),
        scope.flag().to_string(),
        "-y".to_string(),
        "--noninteractive".to_string(),
    ]
}

pub fn build_refresh_appstream_args(scope: InstallScope) -> Vec<String> {
    vec![
        "update".to_string(),
        scope.flag().to_string(),
        "--appstream".to_string(),
    ]
}

pub fn set_remote_enabled(name: &str, scope: InstallScope, enabled: bool) -> Result<(), String> {
    let flag = if enabled { "--enable" } else { "--disable" };
    let out = Command::new("flatpak")
        .args(["remote-modify", scope.flag(), flag, name])
        .output()
        .map_err(|e| format!("リモート設定エラー: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn is_app_installed_in_scope(app_id: &str, scope: InstallScope) -> bool {
    Command::new("flatpak")
        .args(["info", scope.flag(), app_id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn has_remote_in_scope(name: &str, scope: InstallScope) -> bool {
    let Ok(out) = Command::new("flatpak")
        .args(["remotes", scope.flag(), "--columns=name"])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.trim() == name)
}

#[derive(Clone, Debug)]
pub struct FlatpakRefInfo {
    pub app_id: String,
    pub title: String,
    pub url: String,
    pub suggest_remote_name: Option<String>,
    pub runtime_repo: Option<String>,
}

/// Parse a `.flatpakref` text body for declarative installation preview.
pub fn parse_flatpakref_text(raw: &str) -> Option<FlatpakRefInfo> {
    let mut name = String::new();
    let mut title = String::new();
    let mut url = String::new();
    let mut suggest_remote_name: Option<String> = None;
    let mut runtime_repo: Option<String> = None;
    for line in raw.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim();
            match k.trim() {
                "Name" => name = val.to_string(),
                "Title" => title = val.to_string(),
                "Url" => url = val.to_string(),
                "SuggestRemoteName" if !val.is_empty() => {
                    suggest_remote_name = Some(val.to_string());
                }
                "RuntimeRepo" if !val.is_empty() => {
                    runtime_repo = Some(val.to_string());
                }
                _ => {}
            }
        }
    }
    if name.is_empty() {
        return None;
    }
    if title.is_empty() {
        title = name.clone();
    }
    Some(FlatpakRefInfo {
        app_id: name,
        title,
        url,
        suggest_remote_name,
        runtime_repo,
    })
}

/// Parse a local `.flatpakref` file for direct installation preview.
pub fn parse_flatpakref(path: &Path) -> Option<FlatpakRefInfo> {
    let raw = fs::read_to_string(path).ok()?;
    parse_flatpakref_text(&raw)
}

/// Fetch and parse a `flatpak+https://` or `https://` `.flatpakref` URI.
pub fn fetch_flatpakref_url(uri: &str) -> Option<FlatpakRefInfo> {
    let url = uri
        .strip_prefix("flatpak+")
        .unwrap_or(uri);
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "15", url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_flatpakref_text(&String::from_utf8_lossy(&out.stdout))
}

/// Load declaratively managed Flatpak IDs from `/etc/ringo/flatpak-declared.json`
/// and `/etc/nixos/flatpak-apps.json` (falling back to parsing `modules/flatpak.nix`).
#[allow(dead_code)]
pub fn detect_nixos_declared_apps() -> HashSet<String> {
    crate::declarative::load_declared_state(&crate::declarative::nixos_dir()).declared_ids
}

pub fn parse_nixos_flatpak_ids(text: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(re) = Regex::new(r#""([a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+){2,})""#) else {
        return ids;
    };
    for caps in re.captures_iter(text) {
        let cand = &caps[1];
        if !cand.ends_with(".conf") && !cand.ends_with(".desktop") && !cand.contains("flathub.org") {
            ids.insert(cand.to_string());
        }
    }
    ids
}

pub fn prefs_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| glib::home_dir().join(".config"));
    base.join("ringo-software").join("prefs.json")
}

pub fn load_prefs() -> AppPrefs {
    let p = prefs_path();
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_prefs(prefs: &AppPrefs) {
    let p = prefs_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(prefs) {
        let _ = fs::write(&p, json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_permissions_summary() {
        let ini = r#"
[Context]
shared=network;ipc;
sockets=x11;wayland;pulseaudio;
devices=dri;
filesystems=xdg-documents;
"#;
        let badges = parse_permissions_ini(ini);
        assert!(badges.iter().any(|b| b.title.contains("ネットワーク")));
        assert!(badges.iter().any(|b| b.title.contains("GPU")));
        assert!(badges.iter().any(|b| b.title.contains("オーディオ")));
        assert!(!badges.iter().any(|b| b.caution));
    }

    #[test]
    fn parses_nixos_declared_flatpak_ids() {
        let nix = r#"
  baseUserApps = [
    "com.google.Chrome"
    "org.blender.Blender"
    "md.obsidian.Obsidian"
  ];
  file = "discord-flags.conf";
"#;
        let ids = parse_nixos_flatpak_ids(nix);
        assert!(ids.contains("com.google.Chrome"));
        assert!(ids.contains("org.blender.Blender"));
        assert!(ids.contains("md.obsidian.Obsidian"));
        assert!(!ids.contains("discord-flags.conf"));
    }
}
