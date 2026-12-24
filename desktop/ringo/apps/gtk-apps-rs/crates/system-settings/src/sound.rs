//! Sound settings page via WirePlumber (`wpctl`), PipeWire (`pw-dump` / `pw-play`),
//! `org.gnome.desktop.sound`, and `org.gnome.desktop.wm.preferences`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;

use adw::prelude::*;
use glib::clone;
use serde_json::Value;

use crate::helpers;

pub const ALERT_PREVIEW_APP_ID: &str = "org.nixos.SystemSettings.AlertPreview";

const BOX_CHARS: &[char] = &[
    '\u{2502}', '\u{251c}', '\u{2514}', '\u{2500}', '\u{2568}', '\u{2551}', ' ', '\t',
];

const SOUND_SCHEMA: &str = "org.gnome.desktop.sound";
const WM_PREFS_SCHEMA: &str = "org.gnome.desktop.wm.preferences";
const CUSTOM_THEME_ID: &str = "__custom";
const ALERT_STEMS: &[&str] = &["bell-terminal", "bell-window-system", "bell"];
const ALERT_EXTS: &[&str] = &["ogg", "oga", "wav", "flac"];

#[derive(Clone, Debug, PartialEq)]
pub struct AudioNode {
    pub id: i32,
    pub name: String,
    pub volume: f64,
    pub muted: bool,
    pub default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceProfile {
    pub index: i32,
    pub name: String,
    pub description: String,
    pub available: String,
    pub priority: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRoute {
    pub index: i32,
    pub direction: String,
    pub description: String,
    pub available: String,
    pub profiles: Vec<i32>,
    pub priority: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: i32,
    pub name: String,
    pub description: String,
    pub bus_hint: String,
    pub active_profile_index: Option<i32>,
    pub profiles: Vec<DeviceProfile>,
    pub active_routes: Vec<(String, i32)>,
    pub routes: Vec<DeviceRoute>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StreamKind {
    Playback,
    Capture,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppStream {
    pub id: i32,
    pub kind: StreamKind,
    pub app_name: String,
    pub media_name: String,
    pub icon_name: Option<String>,
    pub volume: f64,
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundThemeInfo {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertSoundChoice {
    pub id: String,
    pub label: String,
    pub path: Option<PathBuf>,
}

fn command_available(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

fn wpctl_available() -> bool {
    command_available("wpctl")
}

fn run_wpctl(args: &[&str]) -> Option<String> {
    let out = Command::new("wpctl").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Run `pw-dump` without forcing `LC_ALL=C` so profile/route descriptions stay localized.
fn run_pw_dump() -> Option<String> {
    if !command_available("pw-dump") {
        return None;
    }
    let out = Command::new("pw-dump").output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn section_lines<'a>(status: &'a str, header: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in status.lines() {
        let stripped = line.trim_matches(BOX_CHARS);
        if !inside {
            if stripped.starts_with(header) {
                inside = true;
            }
            continue;
        }
        if stripped.is_empty() {
            continue;
        }
        let first_is_digit = stripped.chars().next().is_some_and(|c| c.is_ascii_digit());
        if stripped.ends_with(':') && !first_is_digit {
            break;
        }
        out.push(stripped);
    }
    out
}

pub fn parse_node_line(line: &str) -> Option<AudioNode> {
    let mut s = line.trim_start();
    let default = if let Some(rest) = s.strip_prefix('*') {
        s = rest.trim_start();
        true
    } else {
        false
    };
    let dot_pos = s.find('.')?;
    let id_str = &s[..dot_pos];
    if id_str.is_empty() || !id_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let id: i32 = id_str.parse().ok()?;
    let after_dot = s[dot_pos + 1..].trim_start();
    let vol_idx = after_dot.rfind("[vol:")?;
    let name = after_dot[..vol_idx].trim().to_string();
    let vol_inner = after_dot[vol_idx + 5..].split(']').next()?.trim();
    let muted = vol_inner.split_whitespace().any(|tok| tok == "MUTED");
    let vol_str = vol_inner.split_whitespace().next()?;
    let volume: f64 = vol_str.parse().ok()?;
    Some(AudioNode {
        id,
        name,
        volume,
        muted,
        default,
    })
}

pub fn parse_nodes(status: &str, kind: &str) -> Vec<AudioNode> {
    let audio = status.split("Video").next().unwrap_or(status);
    let header = format!("{kind}:");
    section_lines(audio, &header)
        .into_iter()
        .filter_map(parse_node_line)
        .collect()
}

fn nodes(kind: &str) -> Vec<AudioNode> {
    run_wpctl(&["status"])
        .map(|s| parse_nodes(&s, kind))
        .unwrap_or_default()
}

fn device_bus_hint(device_name: &str) -> String {
    if let Some(pos) = device_name.find("pci-") {
        let rest = &device_name[pos + 4..];
        let trimmed = rest.strip_prefix("0000_").unwrap_or(rest);
        let addr = trimmed.replace('_', ":");
        if !addr.is_empty() {
            return format!("PCI {addr}");
        }
    }
    if device_name.contains("usb-") {
        return "USB".to_string();
    }
    if device_name.contains("bluez_card") {
        return "Bluetooth".to_string();
    }
    String::new()
}

fn non_empty_str<'a>(props: &'a Value, key: &str) -> Option<&'a str> {
    props
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn format_profile_label(profile: &DeviceProfile) -> String {
    if profile.available == "no" && profile.name != "off" {
        format!("{} (未接続)", profile.description)
    } else {
        profile.description.clone()
    }
}

pub fn format_route_label(route: &DeviceRoute) -> String {
    if route.available == "no" {
        format!("{} (未接続)", route.description)
    } else {
        route.description.clone()
    }
}

pub fn parse_audio_devices(pw_dump_json: &str) -> Vec<AudioDevice> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(pw_dump_json) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for obj in items {
        if obj.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Device") {
            continue;
        }
        let Some(id) = obj.get("id").and_then(|v| v.as_i64()).map(|n| n as i32) else {
            continue;
        };
        let Some(info) = obj.get("info") else {
            continue;
        };
        let Some(props) = info.get("props") else {
            continue;
        };
        if props.get("media.class").and_then(|v| v.as_str()) != Some("Audio/Device") {
            continue;
        }
        let name = non_empty_str(props, "device.name")
            .unwrap_or("")
            .to_string();
        let description = non_empty_str(props, "device.description")
            .or_else(|| non_empty_str(props, "device.nick"))
            .or_else(|| non_empty_str(props, "device.name"))
            .unwrap_or("不明なデバイス")
            .to_string();
        let bus_hint = device_bus_hint(&name);

        let params = info.get("params");
        let active_profile_index = params
            .and_then(|p| p.get("Profile"))
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|p| p.get("index"))
            .and_then(|v| v.as_i64())
            .map(|n| n as i32);

        let mut profiles: Vec<DeviceProfile> = params
            .and_then(|p| p.get("EnumProfile"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|ep| {
                        let index = ep.get("index")?.as_i64()? as i32;
                        let pname = ep.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let pdesc = ep
                            .get("description")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(&pname)
                            .to_string();
                        let available = ep
                            .get("available")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let priority = ep.get("priority").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                        Some(DeviceProfile {
                            index,
                            name: pname,
                            description: pdesc,
                            available,
                            priority,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        profiles.sort_by(|a, b| {
            let a_off = a.name == "off";
            let b_off = b.name == "off";
            a_off
                .cmp(&b_off)
                .then_with(|| (a.available == "no").cmp(&(b.available == "no")))
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.index.cmp(&b.index))
        });

        let active_routes: Vec<(String, i32)> = params
            .and_then(|p| p.get("Route"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| {
                        let dir = r.get("direction")?.as_str()?.to_string();
                        let ridx = r.get("index")?.as_i64()? as i32;
                        Some((dir, ridx))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut routes: Vec<DeviceRoute> = params
            .and_then(|p| p.get("EnumRoute"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| {
                        let index = r.get("index")?.as_i64()? as i32;
                        let direction = r.get("direction")?.as_str()?.to_string();
                        let rname = r.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let rdesc = r
                            .get("description")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(rname)
                            .to_string();
                        let available = r
                            .get("available")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let priority = r.get("priority").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                        let rprofiles = r
                            .get("profiles")
                            .and_then(|v| v.as_array())
                            .map(|ps| {
                                ps.iter()
                                    .filter_map(|p| p.as_i64().map(|n| n as i32))
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(DeviceRoute {
                            index,
                            direction,
                            description: rdesc,
                            available,
                            profiles: rprofiles,
                            priority,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        routes.sort_by(|a, b| {
            (a.available == "no")
                .cmp(&(b.available == "no"))
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.index.cmp(&b.index))
        });

        devices.push(AudioDevice {
            id,
            name,
            description,
            bus_hint,
            active_profile_index,
            profiles,
            active_routes,
            routes,
        });
    }

    devices.sort_by(|a, b| {
        a.description
            .to_lowercase()
            .cmp(&b.description.to_lowercase())
            .then_with(|| a.bus_hint.cmp(&b.bus_hint))
            .then_with(|| a.id.cmp(&b.id))
    });
    devices
}

pub fn parse_app_streams(pw_dump_json: &str) -> Vec<AppStream> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(pw_dump_json) else {
        return Vec::new();
    };
    let mut streams = Vec::new();
    for obj in items {
        if obj.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(id) = obj.get("id").and_then(|v| v.as_i64()).map(|n| n as i32) else {
            continue;
        };
        let Some(info) = obj.get("info") else {
            continue;
        };
        let Some(props) = info.get("props") else {
            continue;
        };
        let kind = match props.get("media.class").and_then(|v| v.as_str()) {
            Some("Stream/Output/Audio") => StreamKind::Playback,
            Some("Stream/Input/Audio") => StreamKind::Capture,
            _ => continue,
        };
        if props.get("node.link-group").is_some() {
            continue;
        }
        if props.get("stream.monitor").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        if props.get("application.id").and_then(|v| v.as_str()) == Some(ALERT_PREVIEW_APP_ID) {
            continue;
        }
        let app_prop = non_empty_str(props, "application.name");
        if props.get("node.virtual").and_then(|v| v.as_bool()) == Some(true) && app_prop.is_none()
        {
            continue;
        }

        let app_name = app_prop
            .or_else(|| non_empty_str(props, "node.description"))
            .or_else(|| non_empty_str(props, "node.name"))
            .unwrap_or("不明なアプリ")
            .to_string();
        let media_name = non_empty_str(props, "media.name")
            .filter(|m| *m != app_name)
            .unwrap_or("")
            .to_string();
        let icon_name = non_empty_str(props, "application.icon-name").map(str::to_string);

        let mut volume = 1.0_f64;
        let mut muted = false;
        if let Some(params_props) = info
            .get("params")
            .and_then(|p| p.get("Props"))
            .and_then(|v| v.as_array())
        {
            if let Some(vol_obj) = params_props.iter().find(|p| {
                p.get("channelVolumes").is_some()
                    || p.get("volume").is_some()
                    || p.get("mute").is_some()
            }) {
                let base = vol_obj
                    .get("volume")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(1.0);
                let ch_avg = vol_obj
                    .get("channelVolumes")
                    .and_then(|v| v.as_array())
                    .and_then(|arr| {
                        let vals: Vec<f64> = arr.iter().filter_map(|x| x.as_f64()).collect();
                        if vals.is_empty() {
                            None
                        } else {
                            Some(vals.iter().sum::<f64>() / vals.len() as f64)
                        }
                    })
                    .unwrap_or(1.0);
                volume = (base * ch_avg).max(0.0).cbrt().clamp(0.0, 2.0);
                muted = vol_obj
                    .get("mute")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
            }
        }

        streams.push(AppStream {
            id,
            kind,
            app_name,
            media_name,
            icon_name,
            volume,
            muted,
        });
    }

    streams.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.app_name.to_lowercase().cmp(&b.app_name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    streams
}

fn system_sound_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        push_unique(PathBuf::from(data_home));
    } else if let Some(home) = std::env::var_os("HOME") {
        push_unique(PathBuf::from(home).join(".local/share"));
    }

    let xdg_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    for entry in xdg_dirs.split(':') {
        if !entry.is_empty() {
            push_unique(PathBuf::from(entry));
        }
    }

    push_unique(PathBuf::from("/run/current-system/sw/share"));
    dirs
}

fn custom_sounds_dir() -> Option<PathBuf> {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        if !data_home.is_empty() {
            return Some(PathBuf::from(data_home).join("sounds").join(CUSTOM_THEME_ID));
        }
    }
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".local/share/sounds")
            .join(CUSTOM_THEME_ID)
    })
}

fn parse_index_theme_field(index_path: &Path, field: &str) -> Option<String> {
    let text = fs::read_to_string(index_path).ok()?;
    let prefix = format!("{field}=");
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix(&prefix) {
            let val = val.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn sound_theme_label(id: &str, index_path: &Path) -> String {
    match id {
        "ringo" => "Ringo (macOS 風)".to_string(),
        "freedesktop" => "Freedesktop (標準)".to_string(),
        _ => parse_index_theme_field(index_path, "Name").unwrap_or_else(|| id.to_string()),
    }
}

pub fn discover_sound_themes(data_dirs: &[PathBuf]) -> Vec<SoundThemeInfo> {
    let mut seen = HashSet::new();
    let mut themes = Vec::new();
    for base in data_dirs {
        let sounds_dir = base.join("sounds");
        let Ok(entries) = fs::read_dir(sounds_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let index = path.join("index.theme");
            if !index.is_file() {
                continue;
            }
            let Some(id) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if id == CUSTOM_THEME_ID || !seen.insert(id.clone()) {
                continue;
            }
            let label = sound_theme_label(&id, &index);
            themes.push(SoundThemeInfo { id, label });
        }
    }

    themes.sort_by(|a, b| {
        let rank = |id: &str| match id {
            "ringo" => 0,
            "freedesktop" => 1,
            _ => 2,
        };
        rank(&a.id)
            .cmp(&rank(&b.id))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    themes
}

pub fn resolve_theme_bell_path(data_dirs: &[PathBuf], theme_id: &str) -> Option<PathBuf> {
    let candidates = [
        "bell-window-system.oga",
        "bell-window-system.ogg",
        "bell.oga",
        "bell.ogg",
        "bell-terminal.oga",
        "bell-terminal.ogg",
        "bell.wav",
    ];
    for theme in [theme_id, "freedesktop"] {
        for base in data_dirs {
            let stereo = base.join("sounds").join(theme).join("stereo");
            for name in candidates {
                let candidate = stereo.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn find_first_existing(data_dirs: &[PathBuf], rel: &str) -> Option<PathBuf> {
    for base in data_dirs {
        let path = base.join(rel);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

pub fn discover_alert_sounds(data_dirs: &[PathBuf], base_theme: &str) -> Vec<AlertSoundChoice> {
    let mut choices = vec![AlertSoundChoice {
        id: "default".to_string(),
        label: "テーマ既定".to_string(),
        path: resolve_theme_bell_path(data_dirs, base_theme),
    }];

    let known: &[(&str, &str, &str)] = &[
        ("gnome-click", "クリック", "sounds/gnome/default/alerts/click.ogg"),
        ("gnome-hum", "ハム", "sounds/gnome/default/alerts/hum.ogg"),
        ("gnome-string", "ストリング", "sounds/gnome/default/alerts/string.ogg"),
        ("gnome-swing", "スウィング", "sounds/gnome/default/alerts/swing.ogg"),
        ("ringo-bell", "Ringo ベル", "sounds/ringo/stereo/bell-window-system.oga"),
        ("ringo-warning", "Ringo 警告", "sounds/ringo/stereo/dialog-warning.oga"),
        ("ringo-error", "Ringo エラー", "sounds/ringo/stereo/dialog-error.oga"),
        ("ringo-info", "Ringo お知らせ", "sounds/ringo/stereo/dialog-information.oga"),
        ("ringo-message", "Ringo メッセージ", "sounds/ringo/stereo/message-new-instant.oga"),
        ("ringo-complete", "Ringo 完了", "sounds/ringo/stereo/completion-success.oga"),
        ("ringo-alarm", "Ringo アラーム", "sounds/ringo/stereo/alarm-clock-elapsed.oga"),
        ("freedesktop-bell", "Freedesktop ベル", "sounds/freedesktop/stereo/bell.oga"),
    ];

    for (id, label, rel) in known {
        if let Some(path) = find_first_existing(data_dirs, rel) {
            choices.push(AlertSoundChoice {
                id: (*id).to_string(),
                label: (*label).to_string(),
                path: Some(path),
            });
        }
    }
    choices
}

pub fn read_custom_alert_state(custom_dir: &Path) -> (Option<String>, Option<PathBuf>) {
    let inherits = parse_index_theme_field(&custom_dir.join("index.theme"), "Inherits");
    let mut sound = None;
    'outer: for stem in ALERT_STEMS {
        for ext in ALERT_EXTS {
            let candidate = custom_dir.join(format!("{stem}.{ext}"));
            if candidate.exists() || candidate.symlink_metadata().is_ok() {
                let resolved = fs::read_link(&candidate)
                    .map(|target| {
                        if target.is_absolute() {
                            target
                        } else {
                            custom_dir.join(target)
                        }
                    })
                    .unwrap_or(candidate);
                if resolved.exists() {
                    sound = Some(resolved);
                    break 'outer;
                }
            }
        }
    }
    (inherits, sound)
}

pub fn write_custom_alert(
    custom_dir: &Path,
    base_theme: &str,
    sound_path: Option<&Path>,
) -> std::io::Result<()> {
    for stem in ALERT_STEMS {
        for ext in ALERT_EXTS {
            let candidate = custom_dir.join(format!("{stem}.{ext}"));
            if candidate.symlink_metadata().is_ok() {
                fs::remove_file(&candidate)?;
            }
        }
    }

    match sound_path {
        Some(target) => {
            fs::create_dir_all(custom_dir)?;
            let index_content = format!(
                "[Sound Theme]\nName=Custom\nInherits={base_theme}\nDirectories=.\n"
            );
            fs::write(custom_dir.join("index.theme"), index_content)?;
            let ext = target
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| !e.is_empty())
                .unwrap_or("ogg");
            for stem in ALERT_STEMS {
                let link_path = custom_dir.join(format!("{stem}.{ext}"));
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, &link_path)?;
                #[cfg(not(unix))]
                fs::copy(target, &link_path)?;
            }
        }
        None => {
            let index_path = custom_dir.join("index.theme");
            if index_path.exists() {
                fs::remove_file(&index_path)?;
            }
        }
    }
    Ok(())
}

fn set_default(id: i32) -> bool {
    run_wpctl(&["set-default", &id.to_string()]).is_some()
}

fn set_volume(id: i32, value: f64) -> bool {
    run_wpctl(&["set-volume", &id.to_string(), &format!("{value:.2}")]).is_some()
}

fn set_muted(id: i32, muted: bool) -> bool {
    run_wpctl(&["set-mute", &id.to_string(), if muted { "1" } else { "0" }]).is_some()
}

fn set_profile(device_id: i32, profile_index: i32) -> bool {
    run_wpctl(&[
        "set-profile",
        &device_id.to_string(),
        &profile_index.to_string(),
    ])
    .is_some()
}

fn set_route(device_id: i32, route_index: i32) -> bool {
    run_wpctl(&[
        "set-route",
        &device_id.to_string(),
        &route_index.to_string(),
    ])
    .is_some()
}

fn max_volume_setting() -> f64 {
    let allow = helpers::try_settings(SOUND_SCHEMA)
        .map(|s| s.boolean("allow-volume-above-100-percent"))
        .unwrap_or(false);
    if allow {
        1.5
    } else {
        1.0
    }
}

fn mute_icon_name(kind: StreamKind, muted: bool) -> &'static str {
    match (kind, muted) {
        (StreamKind::Playback, true) => "audio-volume-muted-symbolic",
        (StreamKind::Playback, false) => "audio-volume-high-symbolic",
        (StreamKind::Capture, true) => "microphone-sensitivity-muted-symbolic",
        (StreamKind::Capture, false) => "audio-input-microphone-symbolic",
    }
}

fn icon_exists(name: &str) -> bool {
    let Some(display) = gtk::gdk::Display::default() else {
        return false;
    };
    gtk::IconTheme::for_display(&display).has_icon(name)
}

struct AppStreamControl {
    id: i32,
    kind: StreamKind,
    app_name: String,
    media_name: String,
    scale: gtk::Scale,
    pct_label: gtk::Label,
    mute_btn: gtk::ToggleButton,
}

impl AppStreamControl {
    fn signature(&self) -> (i32, StreamKind, &str, &str) {
        (self.id, self.kind, &self.app_name, &self.media_name)
    }
}

struct SoundState {
    root: gtk::Box,
    stack: gtk::Stack,
    main_slot: gtk::Box,
    adv_slot: gtk::Box,
    main_page: RefCell<Option<adw::PreferencesPage>>,
    adv_page_box: RefCell<Option<gtk::Box>>,
    apps_group: RefCell<Option<adw::PreferencesGroup>>,
    app_rows_widgets: RefCell<Vec<gtk::Widget>>,
    app_stream_controls: RefCell<Vec<AppStreamControl>>,
    updating: Cell<bool>,
    main_dirty: Cell<bool>,
    scale_sinks: RefCell<Option<(gtk::Scale, gtk::Label, i32)>>,
    scale_sources: RefCell<Option<(gtk::Scale, gtk::Label, i32)>>,
    preview_child: RefCell<Option<Child>>,
}

impl SoundState {
    fn stop_preview(&self) {
        if let Some(mut child) = self.preview_child.borrow_mut().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn play_sound_preview(&self, path: &Path) {
        if !command_available("pw-play") || !path.is_file() {
            return;
        }
        self.stop_preview();
        let props = format!("{{ \"application.id\": \"{ALERT_PREVIEW_APP_ID}\" }}");
        if let Ok(child) = Command::new("pw-play")
            .arg("--media-role=Notification")
            .arg("-P")
            .arg(props)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            *self.preview_child.borrow_mut() = Some(child);
        }
    }

    fn build_main(self: &Rc<Self>) {
        if let Some(old) = self.main_page.borrow_mut().take() {
            self.main_slot.remove(&old);
        }
        *self.scale_sinks.borrow_mut() = None;
        *self.scale_sources.borrow_mut() = None;
        self.main_dirty.set(false);

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        if !wpctl_available() {
            page.add(&helpers::status_group(
                "音の設定を読めない",
                Some("wpctl が見つからない"),
            ));
        } else {
            page.add(&self.io_group("出力", "Sinks"));
            page.add(&self.io_group("入力", "Sources"));
            if let Some(eff) = self.effects_group() {
                page.add(&eff);
            }
        }

        let adv_group = adw::PreferencesGroup::new();
        let adv_row = adw::ActionRow::builder()
            .title("サウンドの詳細設定")
            .subtitle("デバイスごとの構成、アプリごとの音量、警告音")
            .activatable(true)
            .build();
        let chevron = gtk::Image::from_icon_name("go-next-symbolic");
        chevron.set_pixel_size(14);
        chevron.add_css_class("settings-chevron");
        adv_row.add_suffix(&chevron);
        let st_open = Rc::clone(self);
        adv_row.connect_activated(move |_| {
            st_open.open_advanced();
        });
        adv_group.add(&adv_row);
        page.add(&adv_group);

        self.main_slot.append(&page);
        *self.main_page.borrow_mut() = Some(page);
    }

    fn open_advanced(self: &Rc<Self>) {
        self.build_advanced();
        self.stack.set_visible_child_name("advanced");
    }

    fn close_advanced(self: &Rc<Self>) {
        self.stack.set_visible_child_name("main");
        if self.main_dirty.get() {
            self.build_main();
        }
    }

    fn build_advanced(self: &Rc<Self>) {
        if let Some(old) = self.adv_page_box.borrow_mut().take() {
            self.adv_slot.remove(&old);
        }
        *self.apps_group.borrow_mut() = None;
        self.app_rows_widgets.borrow_mut().clear();
        self.app_stream_controls.borrow_mut().clear();

        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.set_vexpand(true);

        let header = app_common::make_box(false, 10, "settings-subpage-header");
        header.set_valign(gtk::Align::Center);

        let back_btn = gtk::Button::new();
        back_btn.add_css_class("settings-subpage-back");
        let back_inner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let back_icon = gtk::Image::from_icon_name("go-previous-symbolic");
        back_icon.set_pixel_size(14);
        let back_lbl = gtk::Label::new(Some("サウンド"));
        back_inner.append(&back_icon);
        back_inner.append(&back_lbl);
        back_btn.set_child(Some(&back_inner));
        let st_back = Rc::clone(self);
        back_btn.connect_clicked(move |_| {
            st_back.close_advanced();
        });
        header.append(&back_btn);

        let title = app_common::make_label(
            "サウンドの詳細設定",
            "settings-subpage-title",
            false,
            false,
            true,
        );
        title.set_xalign(0.0);
        title.set_hexpand(true);
        header.append(&title);

        let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh_btn.add_css_class("settings-sound-icon-btn");
        refresh_btn.set_tooltip_text(Some("デバイスとアプリ一覧を再読み込み"));
        refresh_btn.set_valign(gtk::Align::Center);
        let st_ref = Rc::clone(self);
        refresh_btn.connect_clicked(move |_| {
            st_ref.build_advanced();
        });
        header.append(&refresh_btn);

        container.append(&header);

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let dump = run_pw_dump();
        let devices = dump
            .as_deref()
            .map(parse_audio_devices)
            .unwrap_or_default();
        let streams = dump
            .as_deref()
            .map(parse_app_streams)
            .unwrap_or_default();

        page.add(&self.devices_group(dump.is_some(), &devices));

        let apps_group = adw::PreferencesGroup::builder()
            .title("アプリごとの音量")
            .description("再生・録音中のアプリの音量と消音を個別に調整")
            .build();
        *self.apps_group.borrow_mut() = Some(apps_group.clone());
        self.populate_app_rows(&streams);
        page.add(&apps_group);

        page.add(&self.alerts_group());

        container.append(&page);
        self.adv_slot.append(&container);
        *self.adv_page_box.borrow_mut() = Some(container);
    }

    fn devices_group(
        self: &Rc<Self>,
        dump_ok: bool,
        devices: &[AudioDevice],
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("デバイスごとの構成")
            .description("プロファイルと入出力ポートの切り替え")
            .build();

        if !dump_ok || !wpctl_available() {
            group.add(
                &adw::ActionRow::builder()
                    .title("オーディオデバイスを読めない")
                    .subtitle("pw-dump または wpctl が見つからない")
                    .build(),
            );
            return group;
        }
        if devices.is_empty() {
            group.add(
                &adw::ActionRow::builder()
                    .title("オーディオデバイスが見つからない")
                    .build(),
            );
            return group;
        }

        let mut desc_counts: HashMap<&str, usize> = HashMap::new();
        for dev in devices {
            *desc_counts.entry(dev.description.as_str()).or_insert(0) += 1;
        }

        for dev in devices {
            let is_dup = desc_counts.get(dev.description.as_str()).copied().unwrap_or(0) > 1;
            let row = adw::ComboRow::builder().title(&dev.description).build();
            if is_dup && !dev.bus_hint.is_empty() {
                row.set_subtitle(&dev.bus_hint);
            }

            if dev.profiles.is_empty() {
                row.set_subtitle("変更できるプロファイルがない");
                row.set_sensitive(false);
                group.add(&row);
                continue;
            }

            let labels: Vec<String> = dev.profiles.iter().map(format_profile_label).collect();
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            row.set_model(Some(&gtk::StringList::new(&label_refs)));

            let active_pos = dev
                .active_profile_index
                .and_then(|idx| dev.profiles.iter().position(|p| p.index == idx));
            self.updating.set(true);
            if let Some(pos) = active_pos {
                row.set_selected(pos as u32);
            }
            self.updating.set(false);

            let st_prof = Rc::clone(self);
            let dev_id = dev.id;
            let prof_indices: Vec<i32> = dev.profiles.iter().map(|p| p.index).collect();
            row.connect_selected_notify(move |combo| {
                if st_prof.updating.get() {
                    return;
                }
                if let Some(&pidx) = prof_indices.get(combo.selected() as usize) {
                    if set_profile(dev_id, pidx) {
                        st_prof.main_dirty.set(true);
                    } else {
                        helpers::show_error_for(
                            &st_prof.root,
                            "デバイス構成",
                            "プロファイルを切り替えられなかった",
                        );
                    }
                }
                let st_rebuild = Rc::clone(&st_prof);
                glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                    if st_rebuild.stack.visible_child_name().as_deref() == Some("advanced") {
                        st_rebuild.build_advanced();
                    }
                });
            });
            group.add(&row);

            if let Some(active_pidx) = dev.active_profile_index {
                for (dir, dir_label) in [("Output", "出力ポート"), ("Input", "入力ポート")] {
                    let matching: Vec<&DeviceRoute> = dev
                        .routes
                        .iter()
                        .filter(|r| r.direction == dir && r.profiles.contains(&active_pidx))
                        .collect();
                    if matching.len() < 2 {
                        continue;
                    }
                    let route_row = adw::ComboRow::builder()
                        .title(format!("{} — {}", dev.description, dir_label))
                        .build();
                    let rlabels: Vec<String> = matching.iter().map(|r| format_route_label(r)).collect();
                    let rlabel_refs: Vec<&str> = rlabels.iter().map(String::as_str).collect();
                    route_row.set_model(Some(&gtk::StringList::new(&rlabel_refs)));

                    let active_ridx = dev
                        .active_routes
                        .iter()
                        .find(|(d, _)| d == dir)
                        .map(|(_, idx)| *idx);
                    self.updating.set(true);
                    if let Some(pos) = active_ridx
                        .and_then(|idx| matching.iter().position(|r| r.index == idx))
                    {
                        route_row.set_selected(pos as u32);
                    }
                    self.updating.set(false);

                    let st_route = Rc::clone(self);
                    let dev_id = dev.id;
                    let rindices: Vec<i32> = matching.iter().map(|r| r.index).collect();
                    route_row.connect_selected_notify(move |combo| {
                        if st_route.updating.get() {
                            return;
                        }
                        if let Some(&ridx) = rindices.get(combo.selected() as usize) {
                            if set_route(dev_id, ridx) {
                                st_route.main_dirty.set(true);
                            } else {
                                helpers::show_error_for(
                                    &st_route.root,
                                    "デバイス構成",
                                    "ポートを切り替えられなかった",
                                );
                            }
                        }
                        let st_rebuild = Rc::clone(&st_route);
                        glib::timeout_add_local_once(
                            std::time::Duration::from_millis(200),
                            move || {
                                if st_rebuild.stack.visible_child_name().as_deref()
                                    == Some("advanced")
                                {
                                    st_rebuild.build_advanced();
                                }
                            },
                        );
                    });
                    group.add(&route_row);
                }
            }
        }

        group
    }

    fn populate_app_rows(self: &Rc<Self>, streams: &[AppStream]) {
        let Some(group) = self.apps_group.borrow().clone() else {
            return;
        };
        for w in self.app_rows_widgets.borrow_mut().drain(..) {
            group.remove(&w);
        }
        self.app_stream_controls.borrow_mut().clear();

        if !wpctl_available() || !command_available("pw-dump") {
            let row = adw::ActionRow::builder()
                .title("アプリの音量を読めない")
                .subtitle("pw-dump または wpctl が見つからない")
                .build();
            group.add(&row);
            self.app_rows_widgets.borrow_mut().push(row.upcast());
            return;
        }

        if streams.is_empty() {
            let row = adw::ActionRow::builder()
                .title("現在、音声を使用しているアプリはありません")
                .subtitle("音楽や動画などを再生中のアプリがここに表示されます")
                .build();
            group.add(&row);
            self.app_rows_widgets.borrow_mut().push(row.upcast());
            return;
        }

        let max_vol = max_volume_setting();
        for stream in streams {
            let subtitle = match (stream.kind, stream.media_name.is_empty()) {
                (StreamKind::Playback, true) => "再生".to_string(),
                (StreamKind::Playback, false) => format!("再生 · {}", stream.media_name),
                (StreamKind::Capture, true) => "録音".to_string(),
                (StreamKind::Capture, false) => format!("録音 · {}", stream.media_name),
            };
            let row = adw::ActionRow::builder()
                .title(&stream.app_name)
                .subtitle(&subtitle)
                .build();

            let fallback_icon = match stream.kind {
                StreamKind::Playback => "audio-speakers-symbolic",
                StreamKind::Capture => "audio-input-microphone-symbolic",
            };
            let icon_name = stream
                .icon_name
                .as_deref()
                .filter(|n| icon_exists(n))
                .unwrap_or(fallback_icon);
            let ic = gtk::Image::from_icon_name(icon_name);
            ic.set_pixel_size(18);
            row.add_prefix(&ic);

            let mute_btn = gtk::ToggleButton::new();
            mute_btn.add_css_class("settings-sound-icon-btn");
            mute_btn.set_icon_name(mute_icon_name(stream.kind, stream.muted));
            mute_btn.set_tooltip_text(Some("消音"));
            mute_btn.set_valign(gtk::Align::Center);
            mute_btn.set_active(stream.muted);

            let upper = max_vol.max(stream.volume);
            let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, upper, 0.01);
            helpers::disable_scale_scroll(&scale);
            scale.set_value(stream.volume);
            scale.set_draw_value(false);
            scale.set_digits(2);
            scale.set_hexpand(true);
            scale.set_size_request(150, -1);
            scale.set_valign(gtk::Align::Center);
            scale.set_opacity(if stream.muted { 0.45 } else { 1.0 });
            scale.add_css_class("settings-range-scale");

            let pct_label = app_common::make_label(
                &format!("{}%", (stream.volume * 100.0).round() as i32),
                "settings-volume-pct",
                false,
                false,
                false,
            );
            pct_label.set_xalign(1.0);
            pct_label.set_valign(gtk::Align::Center);

            let st_mute = Rc::clone(self);
            let stream_id = stream.id;
            let stream_kind = stream.kind;
            let scale_for_mute = scale.clone();
            mute_btn.connect_toggled(move |btn| {
                let muted = btn.is_active();
                btn.set_icon_name(mute_icon_name(stream_kind, muted));
                scale_for_mute.set_opacity(if muted { 0.45 } else { 1.0 });
                if st_mute.updating.get() {
                    return;
                }
                set_muted(stream_id, muted);
            });

            let st_vol = Rc::clone(self);
            let pct_cb = pct_label.clone();
            scale.connect_value_changed(move |s| {
                let val = s.value();
                pct_cb.set_text(&format!("{}%", (val * 100.0).round() as i32));
                if st_vol.updating.get() {
                    return;
                }
                set_volume(stream_id, val);
            });

            let controls = app_common::make_box(false, 8, "settings-volume-controls");
            controls.set_valign(gtk::Align::Center);
            controls.append(&mute_btn);
            controls.append(&scale);
            controls.append(&pct_label);
            row.add_suffix(&controls);

            group.add(&row);
            self.app_rows_widgets.borrow_mut().push(row.upcast());
            self.app_stream_controls
                .borrow_mut()
                .push(AppStreamControl {
                    id: stream.id,
                    kind: stream.kind,
                    app_name: stream.app_name.clone(),
                    media_name: stream.media_name.clone(),
                    scale,
                    pct_label,
                    mute_btn,
                });
        }
    }

    fn refresh_app_streams(self: &Rc<Self>) {
        let Some(dump) = run_pw_dump() else {
            return;
        };
        let streams = parse_app_streams(&dump);
        let unchanged = {
            let controls = self.app_stream_controls.borrow();
            controls.len() == streams.len()
                && controls.iter().zip(streams.iter()).all(|(c, s)| {
                    c.signature() == (s.id, s.kind, s.app_name.as_str(), s.media_name.as_str())
                })
        };
        if !unchanged {
            self.populate_app_rows(&streams);
            return;
        }
        let max_vol = max_volume_setting();
        let controls = self.app_stream_controls.borrow();
        self.updating.set(true);
        for (ctrl, stream) in controls.iter().zip(streams.iter()) {
            let upper = max_vol.max(stream.volume);
            if (ctrl.scale.adjustment().upper() - upper).abs() > 0.005 {
                ctrl.scale.adjustment().set_upper(upper);
            }
            if (ctrl.scale.value() - stream.volume).abs() > 0.005 {
                ctrl.scale.set_value(stream.volume);
                ctrl.pct_label
                    .set_text(&format!("{}%", (stream.volume * 100.0).round() as i32));
            }
            if ctrl.mute_btn.is_active() != stream.muted {
                ctrl.mute_btn.set_active(stream.muted);
                ctrl.mute_btn
                    .set_icon_name(mute_icon_name(stream.kind, stream.muted));
                ctrl.scale.set_opacity(if stream.muted { 0.45 } else { 1.0 });
            }
        }
        self.updating.set(false);
    }

    fn alerts_group(self: &Rc<Self>) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("警告音")
            .description("通知音やシステムの警告音をカスタマイズ")
            .build();

        let sound_settings = helpers::try_settings(SOUND_SCHEMA);
        let wm_settings = helpers::try_settings(WM_PREFS_SCHEMA);

        if let Some(ref wm) = wm_settings {
            let audible_row = adw::SwitchRow::builder().title("警告音を鳴らす").build();
            wm.bind("audible-bell", &audible_row, "active")
                .flags(gio::SettingsBindFlags::DEFAULT)
                .build();
            group.add(&audible_row);
        }

        let data_dirs = system_sound_data_dirs();
        let themes = discover_sound_themes(&data_dirs);
        let custom_dir = custom_sounds_dir();
        let (custom_inherits, custom_sound_path) = custom_dir
            .as_deref()
            .map(read_custom_alert_state)
            .unwrap_or((None, None));

        let configured_theme = sound_settings
            .as_ref()
            .map(|s| s.string("theme-name").to_string())
            .unwrap_or_else(|| "ringo".to_string());
        let is_custom_active = configured_theme == CUSTOM_THEME_ID && custom_sound_path.is_some();
        let initial_base = if is_custom_active {
            custom_inherits
                .filter(|t| themes.iter().any(|info| info.id == *t))
                .unwrap_or_else(|| "ringo".to_string())
        } else if themes.iter().any(|info| info.id == configured_theme) {
            configured_theme
        } else {
            themes
                .first()
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "ringo".to_string())
        };

        let active_base = Rc::new(RefCell::new(initial_base.clone()));
        let mut alert_choices = discover_alert_sounds(&data_dirs, &initial_base);
        let selected_alert_idx = if let Some(ref cpath) = custom_sound_path.filter(|_| is_custom_active)
        {
            if let Some(pos) = alert_choices
                .iter()
                .position(|c| c.id != "default" && c.path.as_deref() == Some(cpath.as_path()))
            {
                pos
            } else {
                let fname = cpath
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("custom");
                alert_choices.push(AlertSoundChoice {
                    id: "custom-file".to_string(),
                    label: format!("カスタム ({fname})"),
                    path: Some(cpath.clone()),
                });
                alert_choices.len() - 1
            }
        } else {
            0
        };
        let alert_choices_cell = Rc::new(RefCell::new(alert_choices));

        if !themes.is_empty() {
            let theme_row = adw::ComboRow::builder().title("サウンドテーマ").build();
            let tlabels: Vec<&str> = themes.iter().map(|t| t.label.as_str()).collect();
            theme_row.set_model(Some(&gtk::StringList::new(&tlabels)));
            if let Some(pos) = themes.iter().position(|t| t.id == initial_base) {
                theme_row.set_selected(pos as u32);
            }

            let st_theme = Rc::clone(self);
            let snd_theme = sound_settings.clone();
            let active_base_t = Rc::clone(&active_base);
            let choices_t = Rc::clone(&alert_choices_cell);
            let data_dirs_t = data_dirs.clone();
            let custom_dir_t = custom_dir.clone();
            let theme_ids: Vec<String> = themes.iter().map(|t| t.id.clone()).collect();
            theme_row.connect_selected_notify(move |combo| {
                if st_theme.updating.get() {
                    return;
                }
                let Some(new_base) = theme_ids.get(combo.selected() as usize).cloned() else {
                    return;
                };
                *active_base_t.borrow_mut() = new_base.clone();
                if let Some(first) = choices_t.borrow_mut().first_mut() {
                    if first.id == "default" {
                        first.path = resolve_theme_bell_path(&data_dirs_t, &new_base);
                    }
                }
                let current_is_custom = snd_theme
                    .as_ref()
                    .map(|s| s.string("theme-name").as_str() == CUSTOM_THEME_ID)
                    .unwrap_or(false);
                if current_is_custom {
                    if let Some(ref cdir) = custom_dir_t {
                        let (_, existing_path) = read_custom_alert_state(cdir);
                        if let Some(epath) = existing_path {
                            let _ = write_custom_alert(cdir, &new_base, Some(&epath));
                        }
                    }
                } else if let Some(ref s) = snd_theme {
                    let _ = s.set_string("theme-name", &new_base);
                }
            });
            group.add(&theme_row);
        }

        let alert_row = adw::ComboRow::builder().title("警告音の種類").build();
        {
            let choices_ref = alert_choices_cell.borrow();
            let alabels: Vec<&str> = choices_ref.iter().map(|c| c.label.as_str()).collect();
            alert_row.set_model(Some(&gtk::StringList::new(&alabels)));
            alert_row.set_selected(selected_alert_idx as u32);
        }

        let preview_btn = gtk::Button::from_icon_name("media-playback-start-symbolic");
        preview_btn.add_css_class("settings-sound-icon-btn");
        preview_btn.set_tooltip_text(Some("警告音を再生して確認"));
        preview_btn.set_valign(gtk::Align::Center);
        preview_btn.set_sensitive(command_available("pw-play"));
        let st_prev = Rc::clone(self);
        let choices_prev = Rc::clone(&alert_choices_cell);
        let alert_row_prev = alert_row.clone();
        preview_btn.connect_clicked(move |_| {
            let idx = alert_row_prev.selected() as usize;
            let path = choices_prev
                .borrow()
                .get(idx)
                .and_then(|c| c.path.clone());
            if let Some(p) = path {
                st_prev.play_sound_preview(&p);
            }
        });
        alert_row.add_suffix(&preview_btn);

        let st_alert = Rc::clone(self);
        let snd_alert = sound_settings.clone();
        let active_base_a = Rc::clone(&active_base);
        let choices_a = Rc::clone(&alert_choices_cell);
        let custom_dir_a = custom_dir.clone();
        alert_row.connect_selected_notify(move |combo| {
            if st_alert.updating.get() {
                return;
            }
            let idx = combo.selected() as usize;
            let choice = choices_a.borrow().get(idx).cloned();
            let Some(choice) = choice else {
                return;
            };
            let base = active_base_a.borrow().clone();
            if choice.id == "default" {
                if let Some(ref cdir) = custom_dir_a {
                    if let Err(err) = write_custom_alert(cdir, &base, None) {
                        helpers::show_error_for(
                            &st_alert.root,
                            "警告音",
                            &format!("カスタム警告音を解除できなかった: {err}"),
                        );
                        return;
                    }
                }
                if let Some(ref s) = snd_alert {
                    let _ = s.set_string("theme-name", &base);
                }
            } else if let Some(ref target) = choice.path {
                if let Some(ref cdir) = custom_dir_a {
                    if let Err(err) = write_custom_alert(cdir, &base, Some(target)) {
                        helpers::show_error_for(
                            &st_alert.root,
                            "警告音",
                            &format!("警告音を設定できなかった: {err}"),
                        );
                        return;
                    }
                }
                if let Some(ref s) = snd_alert {
                    let _ = s.set_string("theme-name", CUSTOM_THEME_ID);
                }
            }
            if let Some(ref p) = choice.path {
                st_alert.play_sound_preview(p);
            }
        });
        group.add(&alert_row);

        if let Some(ref s) = sound_settings {
            let feedback_row = adw::SwitchRow::builder()
                .title("入力フィードバック音")
                .subtitle("操作や入力時に効果音を鳴らす")
                .build();
            s.bind("input-feedback-sounds", &feedback_row, "active")
                .flags(gio::SettingsBindFlags::DEFAULT)
                .build();
            group.add(&feedback_row);
        }

        if let Some(ref wm) = wm_settings {
            let visual_row = adw::SwitchRow::builder()
                .title("視覚的な警告")
                .subtitle("警告時に画面を点滅させる（Ringo シェルでは未適用の互換設定）")
                .build();
            wm.bind("visual-bell", &visual_row, "active")
                .flags(gio::SettingsBindFlags::DEFAULT)
                .build();
            group.add(&visual_row);
        }

        group
    }

    fn io_group(self: &Rc<Self>, title: &str, kind: &'static str) -> adw::PreferencesGroup {
        let items = nodes(kind);
        let group = adw::PreferencesGroup::builder().title(title).build();
        if items.is_empty() {
            group.add(
                &adw::ActionRow::builder()
                    .title("デバイスが見つからない")
                    .build(),
            );
            return group;
        }

        let combo = adw::ComboRow::builder().title("デバイス").build();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        combo.set_model(Some(&gtk::StringList::new(&names)));
        let default_index = items.iter().position(|i| i.default);
        if let Some(idx) = default_index {
            combo.set_selected(idx as u32);
        } else {
            combo.set_subtitle("ここに出ていないデバイスが使われている");
        }
        let current = default_index.unwrap_or(0);

        let st_sel = Rc::clone(self);
        let items_sel = items.clone();
        combo.connect_selected_notify(move |row| {
            if st_sel.updating.get() {
                return;
            }
            if let Some(item) = items_sel.get(row.selected() as usize) {
                if !set_default(item.id) {
                    helpers::show_error_for(
                        &st_sel.root,
                        "音の設定",
                        "既定のデバイスを変えられなかった",
                    );
                }
            }
            let st_rebuild = Rc::clone(&st_sel);
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                st_rebuild.build_main();
            });
        });
        group.add(&combo);

        let active = &items[current];
        let volume_row = adw::ActionRow::builder().title("音量").build();
        volume_row.set_sensitive(default_index.is_some());
        let max_vol = max_volume_setting().max(active.volume);
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, max_vol, 0.01);
        helpers::disable_scale_scroll(&scale);
        scale.set_value(active.volume);
        scale.set_draw_value(false);
        scale.set_digits(2);
        scale.set_hexpand(true);
        scale.set_size_request(180, -1);
        scale.set_valign(gtk::Align::Center);
        scale.add_css_class("settings-range-scale");

        let pct_label = app_common::make_label(
            &format!("{}%", (active.volume * 100.0).round() as i32),
            "settings-volume-pct",
            false,
            false,
            false,
        );
        pct_label.set_xalign(1.0);
        pct_label.set_valign(gtk::Align::Center);

        let st_vol = Rc::clone(self);
        let vol_id = active.id;
        let pct_cb = pct_label.clone();
        scale.connect_value_changed(move |s| {
            let val = s.value();
            pct_cb.set_text(&format!("{}%", (val * 100.0).round() as i32));
            if st_vol.updating.get() {
                return;
            }
            set_volume(vol_id, val);
        });

        let vol_controls = app_common::make_box(false, 8, "settings-volume-controls");
        vol_controls.set_valign(gtk::Align::Center);
        if kind == "Sinks" {
            let low_ic = gtk::Image::from_icon_name("audio-volume-low-symbolic");
            low_ic.set_pixel_size(14);
            low_ic.add_css_class("settings-volume-icon");
            vol_controls.append(&low_ic);
            vol_controls.append(&scale);
            let high_ic = gtk::Image::from_icon_name("audio-volume-high-symbolic");
            high_ic.set_pixel_size(14);
            high_ic.add_css_class("settings-volume-icon");
            vol_controls.append(&high_ic);
        } else {
            let mic_ic = gtk::Image::from_icon_name("audio-input-microphone-symbolic");
            mic_ic.set_pixel_size(14);
            mic_ic.add_css_class("settings-volume-icon");
            vol_controls.append(&mic_ic);
            vol_controls.append(&scale);
        }
        vol_controls.append(&pct_label);
        volume_row.add_suffix(&vol_controls);
        group.add(&volume_row);

        let slot = if kind == "Sinks" {
            &self.scale_sinks
        } else {
            &self.scale_sources
        };
        *slot.borrow_mut() = Some((scale, pct_label, active.id));

        let mute_row = adw::SwitchRow::builder().title("消音").build();
        mute_row.set_active(active.muted);
        mute_row.set_sensitive(default_index.is_some());
        let st_mute = Rc::clone(self);
        let mute_id = active.id;
        mute_row.connect_active_notify(move |r| {
            if st_mute.updating.get() {
                return;
            }
            set_muted(mute_id, r.is_active());
        });
        group.add(&mute_row);

        group
    }

    fn effects_group(self: &Rc<Self>) -> Option<adw::PreferencesGroup> {
        let settings = helpers::try_settings(SOUND_SCHEMA)?;
        let group = adw::PreferencesGroup::builder().title("効果音").build();
        for (key, title, subtitle) in [
            ("event-sounds", "操作音を鳴らす", None),
            (
                "allow-volume-above-100-percent",
                "音量を 100% 以上にできるようにする",
                Some("音は割れやすくなる"),
            ),
        ] {
            let row = adw::SwitchRow::builder().title(title).build();
            if let Some(sub) = subtitle {
                row.set_subtitle(sub);
            }
            settings
                .bind(key, &row, "active")
                .flags(gio::SettingsBindFlags::DEFAULT)
                .build();
            if key == "allow-volume-above-100-percent" {
                let st_weak = Rc::downgrade(self);
                row.connect_active_notify(move |r| {
                    let Some(st) = st_weak.upgrade() else {
                        return;
                    };
                    let new_max: f64 = if r.is_active() { 1.5 } else { 1.0 };
                    for slot in [&st.scale_sinks, &st.scale_sources] {
                        if let Some((scale, _, _)) = slot.borrow().as_ref() {
                            scale.adjustment().set_upper(new_max.max(scale.value()));
                        }
                    }
                });
            }
            group.add(&row);
        }
        Some(group)
    }

    fn refresh(self: &Rc<Self>) {
        if !self.root.is_mapped() {
            return;
        }
        if self.stack.visible_child_name().as_deref() == Some("advanced") {
            self.refresh_app_streams();
            return;
        }
        let max_vol = max_volume_setting();
        for (kind, slot) in [("Sinks", &self.scale_sinks), ("Sources", &self.scale_sources)] {
            let Some((scale, pct_label, node_id)) = slot.borrow().as_ref().cloned() else {
                continue;
            };
            for item in nodes(kind) {
                if item.id == node_id {
                    let upper = max_vol.max(item.volume);
                    if (scale.adjustment().upper() - upper).abs() > 0.005 {
                        scale.adjustment().set_upper(upper);
                    }
                    if (scale.value() - item.volume).abs() > 0.005 {
                        self.updating.set(true);
                        scale.set_value(item.volume);
                        pct_label.set_text(&format!("{}%", (item.volume * 100.0).round() as i32));
                        self.updating.set(false);
                    }
                    break;
                }
            }
        }
    }
}

pub fn build_sound_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_transition_duration(180);

    let main_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_slot.set_vexpand(true);
    let adv_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    adv_slot.set_vexpand(true);

    stack.add_named(&main_slot, Some("main"));
    stack.add_named(&adv_slot, Some("advanced"));
    stack.set_visible_child_name("main");
    root.append(&stack);

    let state = Rc::new(SoundState {
        root: root.clone(),
        stack,
        main_slot,
        adv_slot,
        main_page: RefCell::new(None),
        adv_page_box: RefCell::new(None),
        apps_group: RefCell::new(None),
        app_rows_widgets: RefCell::new(Vec::new()),
        app_stream_controls: RefCell::new(Vec::new()),
        updating: Cell::new(false),
        main_dirty: Cell::new(false),
        scale_sinks: RefCell::new(None),
        scale_sources: RefCell::new(None),
        preview_child: RefCell::new(None),
    });
    state.build_main();

    let state_weak = Rc::downgrade(&state);
    let timer_id = glib::timeout_add_seconds_local(3, move || match state_weak.upgrade() {
        Some(st) => {
            st.refresh();
            glib::ControlFlow::Continue
        }
        None => glib::ControlFlow::Break,
    });
    let timer_cell = Rc::new(RefCell::new(Some(timer_id)));
    let state_clean = Rc::downgrade(&state);
    root.connect_unrealize(clone!(
        #[strong]
        timer_cell,
        move |_| {
            if let Some(id) = timer_cell.borrow_mut().take() {
                id.remove();
            }
            if let Some(st) = state_clean.upgrade() {
                st.stop_preview();
            }
        }
    ));

    root
}
