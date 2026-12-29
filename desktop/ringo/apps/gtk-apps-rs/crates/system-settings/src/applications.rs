//! Default applications, removable media handling, live background execution control,
//! and real-time synchronized notification/device permissions (`applications`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use ringo_common::notifications as notif_common;

use crate::{helpers, notifications};

const SYSTEMD_BUS: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
const SYSTEMD_UNIT: &str = "org.freedesktop.systemd1.Unit";
const DBUS_PROPS: &str = "org.freedesktop.DBus.Properties";

const BG_MONITOR_BUS: &str = "org.freedesktop.background.Monitor";
const BG_MONITOR_PATH: &str = "/org/freedesktop/background/monitor";
const BG_MONITOR_IFACE: &str = "org.freedesktop.background.Monitor";

const INTROSPECT_BUS: &str = "org.gnome.Shell";
const INTROSPECT_PATH: &str = "/org/gnome/Shell/Introspect";
const INTROSPECT_IFACE: &str = "org.gnome.Shell.Introspect";

struct DefaultAppCategory {
    label: &'static str,
    probe: &'static str,
    mimes: &'static [&'static str],
}

const DEFAULT_APPS: &[DefaultAppCategory] = &[
    DefaultAppCategory {
        label: "Web ブラウザ",
        probe: "x-scheme-handler/http",
        mimes: &[
            "x-scheme-handler/http",
            "x-scheme-handler/https",
            "text/html",
        ],
    },
    DefaultAppCategory {
        label: "メール",
        probe: "x-scheme-handler/mailto",
        mimes: &["x-scheme-handler/mailto"],
    },
    DefaultAppCategory {
        label: "カレンダー",
        probe: "text/calendar",
        mimes: &["text/calendar"],
    },
    DefaultAppCategory {
        label: "音楽",
        probe: "audio/mpeg",
        mimes: &["audio/mpeg", "audio/flac", "audio/x-vorbis+ogg"],
    },
    DefaultAppCategory {
        label: "動画",
        probe: "video/mp4",
        mimes: &["video/mp4", "video/x-matroska", "video/webm"],
    },
    DefaultAppCategory {
        label: "写真",
        probe: "image/jpeg",
        mimes: &["image/jpeg", "image/png", "image/gif", "image/webp"],
    },
    DefaultAppCategory {
        label: "テキスト",
        probe: "text/plain",
        mimes: &["text/plain"],
    },
    DefaultAppCategory {
        label: "PDF",
        probe: "application/pdf",
        mimes: &["application/pdf"],
    },
];

/// Non-background/non-notification Portal PermissionStore tables kept live-synced below.
const EXTRA_PERMISSION_TABLES: &[(&str, &str, &str, &str)] = &[
    ("devices", "camera", "カメラ", "カメラを使ってよいか"),
    ("devices", "microphone", "マイク", "マイクを使ってよいか"),
    ("location", "location", "位置情報", "現在地を使ってよいか"),
];

/// Ringo desktop-app systemd user services tracked as real-time background entries.
struct TrackedSystemdBgApp {
    unit: &'static str,
    app_id: &'static str,
    fallback_name: &'static str,
    fallback_icon: &'static str,
}

const TRACKED_SYSTEMD_BG_APPS: &[TrackedSystemdBgApp] = &[
    TrackedSystemdBgApp {
        unit: "dropbox-flatpak.service",
        app_id: "com.dropbox.Client",
        fallback_name: "Dropbox",
        fallback_icon: "dropbox",
    },
    TrackedSystemdBgApp {
        unit: "airdrop.service",
        app_id: "org.nixos.AirDrop",
        fallback_name: "ファイル共有",
        fallback_icon: "org.nixos.AirDrop",
    },
    TrackedSystemdBgApp {
        unit: "sunshine.service",
        app_id: "dev.lizardbyte.app.Sunshine",
        fallback_name: "Sunshine",
        fallback_icon: "preferences-desktop-remote-desktop-symbolic",
    },
    TrackedSystemdBgApp {
        unit: "app-org.kde.kdeconnect.daemon@autostart.service",
        app_id: "org.kde.kdeconnect.daemon",
        fallback_name: "KDE Connect",
        fallback_icon: "kdeconnect",
    },
];

fn lookup_permissions(table: &str, key: &str) -> HashMap<String, Vec<String>> {
    let Some(bus) = notifications::session_bus() else {
        return HashMap::new();
    };
    if !notifications::permission_store_available(&bus) {
        return HashMap::new();
    }
    let Ok(res) = bus.call_sync(
        Some(notif_common::PERMISSION_STORE_BUS),
        notif_common::PERMISSION_STORE_PATH,
        notif_common::PERMISSION_STORE_IFACE,
        "Lookup",
        Some(&(table, key).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1500,
        gio::Cancellable::NONE,
    ) else {
        return HashMap::new();
    };
    let Some(perms) = res.child_value(0).get::<HashMap<String, Vec<String>>>() else {
        return HashMap::new();
    };
    perms.into_iter().filter(|(app, _)| !app.is_empty()).collect()
}

fn set_permission(table: &str, key: &str, app_id: &str, allow: bool) -> Option<String> {
    let Some(bus) = notifications::session_bus() else {
        return Some("セッションバスに接続できない".to_string());
    };
    if !notifications::permission_store_available(&bus) {
        return Some("PermissionStore に接続できない".to_string());
    }
    let val = vec![if allow { "yes" } else { "no" }];
    if let Err(err) = bus.call_sync(
        Some(notif_common::PERMISSION_STORE_BUS),
        notif_common::PERMISSION_STORE_PATH,
        notif_common::PERMISSION_STORE_IFACE,
        "SetPermission",
        Some(&(table, true, key, app_id, val).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    ) {
        Some(helpers::dbus_short_error(&err))
    } else {
        None
    }
}

fn app_name_and_icon(app_id: &str, fallback_name: Option<&str>, fallback_icon: Option<&str>) -> (String, Option<gio::Icon>) {
    if let Some(info) = notifications::resolve_installed_desktop_info(app_id) {
        let icon = info
            .icon()
            .or_else(|| fallback_icon.map(|n| gio::ThemedIcon::new(n).upcast::<gio::Icon>()));
        return (info.display_name().to_string(), icon);
    }
    let name = fallback_name.unwrap_or(app_id).to_string();
    let icon = fallback_icon.map(|n| gio::ThemedIcon::new(n).upcast::<gio::Icon>());
    (name, icon)
}

/// Queries open compositor window app IDs via `org.gnome.Shell.Introspect`.
fn query_open_window_app_ids() -> HashSet<String> {
    let Some(bus) = notifications::session_bus() else {
        return HashSet::new();
    };
    if !notifications::bus_name_has_owner(&bus, INTROSPECT_BUS) {
        return HashSet::new();
    }
    let Ok(res) = bus.call_sync(
        Some(INTROSPECT_BUS),
        INTROSPECT_PATH,
        INTROSPECT_IFACE,
        "GetRunningApplications",
        None,
        None,
        gio::DBusCallFlags::NONE,
        500,
        gio::Cancellable::NONE,
    ) else {
        return HashSet::new();
    };
    let Some(map) = res
        .child_value(0)
        .get::<HashMap<String, HashMap<String, glib::Variant>>>()
    else {
        return HashSet::new();
    };
    map.into_keys()
        .map(|k| notif_common::normalize_app_id(&k))
        .filter(|k| !k.is_empty())
        .collect()
}

/// Queries `org.freedesktop.background.Monitor` `BackgroundApps` (`aa{sv}`), returning
/// `app_id -> optional status message`.
fn query_portal_background_monitor() -> HashMap<String, Option<String>> {
    let Some(bus) = notifications::session_bus() else {
        return HashMap::new();
    };
    if !notifications::bus_name_has_owner(&bus, BG_MONITOR_BUS) {
        return HashMap::new();
    }
    let Ok(res) = bus.call_sync(
        Some(BG_MONITOR_BUS),
        BG_MONITOR_PATH,
        DBUS_PROPS,
        "Get",
        Some(&(BG_MONITOR_IFACE, "BackgroundApps").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        500,
        gio::Cancellable::NONE,
    ) else {
        return HashMap::new();
    };
    let Some(inner) = res.child_value(0).get::<glib::Variant>() else {
        return HashMap::new();
    };
    let Some(entries) = inner.get::<Vec<HashMap<String, glib::Variant>>>() else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for entry in entries {
        let Some(app_id) = entry
            .get("app_id")
            .and_then(|v| v.str().map(str::to_string))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let msg = entry
            .get("message")
            .and_then(|v| v.str().map(str::trim))
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        out.insert(app_id, msg);
    }
    out
}

fn flatpak_runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join(".flatpak"))
}

fn parse_flatpak_instance_app_id(info_content: &str) -> Option<String> {
    let mut in_application = false;
    for line in info_content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_application = trimmed == "[Application]";
            continue;
        }
        if in_application {
            if let Some(val) = trimmed.strip_prefix("name=") {
                let app_id = val.trim();
                if !app_id.is_empty() {
                    return Some(app_id.to_string());
                }
            }
        }
    }
    None
}

/// Scans `$XDG_RUNTIME_DIR/.flatpak/*/info` for currently running Flatpak app IDs.
fn query_running_flatpak_app_ids() -> HashSet<String> {
    let Some(dir) = flatpak_runtime_dir() else {
        return HashSet::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for entry in entries.flatten() {
        let info_path = entry.path().join("info");
        if let Ok(raw) = std::fs::read_to_string(&info_path) {
            if let Some(app_id) = parse_flatpak_instance_app_id(&raw) {
                out.insert(app_id);
            }
        }
    }
    out
}

/// Queries `(load_state, active_state)` for a systemd user unit via D-Bus.
fn query_systemd_user_unit_state(unit: &str) -> Option<(String, String)> {
    let bus = notifications::session_bus()?;
    if !notifications::bus_name_has_owner(&bus, SYSTEMD_BUS) {
        return None;
    }
    let unit_path = bus
        .call_sync(
            Some(SYSTEMD_BUS),
            SYSTEMD_PATH,
            SYSTEMD_MANAGER,
            "LoadUnit",
            Some(&(unit,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            500,
            gio::Cancellable::NONE,
        )
        .ok()?
        .child_value(0)
        .get::<glib::variant::ObjectPath>()?;

    let load_state = bus
        .call_sync(
            Some(SYSTEMD_BUS),
            unit_path.as_str(),
            DBUS_PROPS,
            "Get",
            Some(&(SYSTEMD_UNIT, "LoadState").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            500,
            gio::Cancellable::NONE,
        )
        .ok()
        .and_then(|v| v.child_value(0).get::<glib::Variant>())
        .and_then(|v| v.str().map(str::to_string))?;

    if load_state != "loaded" {
        return None;
    }

    let active_state = bus
        .call_sync(
            Some(SYSTEMD_BUS),
            unit_path.as_str(),
            DBUS_PROPS,
            "Get",
            Some(&(SYSTEMD_UNIT, "ActiveState").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            500,
            gio::Cancellable::NONE,
        )
        .ok()
        .and_then(|v| v.child_value(0).get::<glib::Variant>())
        .and_then(|v| v.str().map(str::to_string))
        .unwrap_or_else(|| "inactive".to_string());

    Some((load_state, active_state))
}

fn control_systemd_user_unit(unit: &str, start: bool) -> Option<String> {
    let Some(bus) = notifications::session_bus() else {
        return Some("セッションバスに接続できない".to_string());
    };
    if !notifications::bus_name_has_owner(&bus, SYSTEMD_BUS) {
        return Some("systemd ユーザーマネージャーに接続できない".to_string());
    }
    let method = if start { "StartUnit" } else { "StopUnit" };
    if let Err(err) = bus.call_sync(
        Some(SYSTEMD_BUS),
        SYSTEMD_PATH,
        SYSTEMD_MANAGER,
        method,
        Some(&(unit, "replace").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        gio::Cancellable::NONE,
    ) {
        Some(helpers::dbus_short_error(&err))
    } else {
        None
    }
}

fn user_autostart_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("autostart"))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/autostart")))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutostartEntry {
    app_id: String,
    name: String,
    icon: Option<String>,
    exec: String,
    enabled: bool,
    path: PathBuf,
}

fn parse_autostart_desktop(path: &Path, content: &str) -> Option<AutostartEntry> {
    let mut in_entry = false;
    let mut name: Option<String> = None;
    let mut name_ja: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut x_flatpak: Option<String> = None;
    let mut hidden = false;
    let mut enabled = true;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Name" => name = Some(val.to_string()),
            "Name[ja]" => name_ja = Some(val.to_string()),
            "Icon" => icon = Some(val.to_string()),
            "Exec" => exec = Some(val.to_string()),
            "X-Flatpak" => x_flatpak = Some(val.to_string()),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "X-GNOME-Autostart-enabled" => enabled = !val.eq_ignore_ascii_case("false"),
            _ => {}
        }
    }
    if hidden {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let app_id = x_flatpak
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| stem.clone());
    let display = name_ja.or(name).unwrap_or_else(|| app_id.clone());
    Some(AutostartEntry {
        app_id,
        name: display,
        icon,
        exec: exec.unwrap_or_default(),
        enabled,
        path: path.to_path_buf(),
    })
}

fn command_in_path(bin: &str) -> bool {
    if bin.is_empty() {
        return false;
    }
    let p = Path::new(bin);
    if p.is_absolute() {
        if p.exists() {
            return true;
        }
        // Handle Nix store wrapper paths like `/nix/store/.../.foo-wrapped` after GC
        // by checking the unwrapped basename on PATH.
        if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
            let clean = fname
                .strip_prefix('.')
                .unwrap_or(fname)
                .strip_suffix("-wrapped")
                .unwrap_or(fname);
            return command_in_path(clean);
        }
        return false;
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

fn autostart_entry_is_installed(entry: &AutostartEntry) -> bool {
    if notifications::is_app_installed(&entry.app_id) {
        return true;
    }
    let first_tok = entry
        .exec
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches('"');
    command_in_path(first_tok)
}

fn scan_user_autostart() -> Vec<AutostartEntry> {
    let Some(dir) = user_autostart_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(parsed) = parse_autostart_desktop(&path, &raw) {
            if autostart_entry_is_installed(&parsed) {
                out.push(parsed);
            }
        }
    }
    out
}

fn rewrite_autostart_enabled(content: &str, enabled: bool) -> String {
    let new_line = format!(
        "X-GNOME-Autostart-enabled={}",
        if enabled { "true" } else { "false" }
    );
    let mut found = false;
    let mut lines: Vec<String> = content
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("X-GNOME-Autostart-enabled=") {
                found = true;
                new_line.clone()
            } else {
                line.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(new_line);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn set_autostart_enabled(path: &Path, enabled: bool) -> Option<String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) => return Some(format!("自動起動設定を読めなかった: {e}")),
    };
    let updated = rewrite_autostart_enabled(&raw, enabled);
    if let Err(e) = std::fs::write(path, updated) {
        Some(format!("自動起動設定を保存できなかった: {e}"))
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BackgroundRowModel {
    app_id: String,
    name: String,
    fallback_icon: Option<String>,
    allowed: bool,
    running_background: bool,
    running_foreground: bool,
    portal_managed: bool,
    systemd_unit: Option<String>,
    systemd_active: bool,
    autostart_path: Option<PathBuf>,
    status_message: Option<String>,
}

impl BackgroundRowModel {
    fn subtitle(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.running_background {
            parts.push("バックグラウンド実行中".to_string());
        } else if self.running_foreground {
            parts.push("実行中".to_string());
        } else if self.systemd_unit.is_some() && !self.portal_managed {
            parts.push(if self.systemd_active {
                "バックグラウンド実行中".to_string()
            } else {
                "停止中".to_string()
            });
        } else if self.autostart_path.is_some() && !self.portal_managed {
            parts.push(if self.allowed {
                "ログイン時に自動起動".to_string()
            } else {
                "自動起動オフ".to_string()
            });
        } else if self.systemd_unit.is_some() && !self.systemd_active && self.allowed {
            parts.push("停止中 (許可)".to_string());
        } else if self.allowed {
            parts.push("許可".to_string());
        } else {
            parts.push("不許可".to_string());
        }
        if let Some(msg) = self.status_message.as_deref() {
            parts.push(msg.to_string());
        }
        if self.name != self.app_id {
            parts.push(self.app_id.clone());
        }
        parts.join(" · ")
    }
}

fn collect_background_models() -> Vec<BackgroundRowModel> {
    let portal_perms = lookup_permissions(
        notif_common::BACKGROUND_TABLE,
        notif_common::BACKGROUND_ID,
    );
    let open_windows = query_open_window_app_ids();
    let monitor_bg = query_portal_background_monitor();
    let running_flatpaks = query_running_flatpak_app_ids();
    let autostart_entries = scan_user_autostart();

    let mut by_id: BTreeMap<String, BackgroundRowModel> = BTreeMap::new();

    // 1. Installed apps stored in PermissionStore ("background", "background").
    for (app_id, vals) in portal_perms {
        if !notifications::is_app_installed(&app_id) {
            continue;
        }
        let (name, _) = app_name_and_icon(&app_id, None, None);
        let allowed = vals.iter().any(|v| v == "yes");
        let is_open = open_windows.contains(&app_id);
        let is_running_fp = running_flatpaks.contains(&app_id);
        let mon_msg = monitor_bg.get(&app_id).cloned().flatten();
        let running_bg = monitor_bg.contains_key(&app_id) || (is_running_fp && !is_open);
        by_id.insert(
            app_id.clone(),
            BackgroundRowModel {
                app_id,
                name,
                fallback_icon: None,
                allowed,
                running_background: running_bg,
                running_foreground: is_open,
                portal_managed: true,
                systemd_unit: None,
                systemd_active: false,
                autostart_path: None,
                status_message: mon_msg,
            },
        );
    }

    // 2. Currently running background Flatpaks (from BackgroundMonitor or .flatpak runtime dir)
    //    even if not yet persisted in PermissionStore.
    let mut live_bg_ids: HashSet<String> = monitor_bg.keys().cloned().collect();
    for fp_id in &running_flatpaks {
        if !open_windows.contains(fp_id) {
            live_bg_ids.insert(fp_id.clone());
        }
    }
    for app_id in live_bg_ids {
        if let Some(existing) = by_id.get_mut(&app_id) {
            existing.running_background = true;
            if existing.status_message.is_none() {
                existing.status_message = monitor_bg.get(&app_id).cloned().flatten();
            }
            continue;
        }
        if !notifications::is_app_installed(&app_id) {
            continue;
        }
        let (name, _) = app_name_and_icon(&app_id, None, None);
        by_id.insert(
            app_id.clone(),
            BackgroundRowModel {
                app_id: app_id.clone(),
                name,
                fallback_icon: None,
                allowed: true,
                running_background: true,
                running_foreground: open_windows.contains(&app_id),
                portal_managed: true,
                systemd_unit: None,
                systemd_active: false,
                autostart_path: None,
                status_message: monitor_bg.get(&app_id).cloned().flatten(),
            },
        );
    }

    // 3. Tracked Ringo desktop-app systemd user services (merged by app_id, e.g. Dropbox).
    for svc in TRACKED_SYSTEMD_BG_APPS {
        let Some((_, active_state)) = query_systemd_user_unit_state(svc.unit) else {
            continue;
        };
        let is_active = active_state == "active" || active_state == "activating";
        if let Some(existing) = by_id.get_mut(svc.app_id) {
            existing.systemd_unit = Some(svc.unit.to_string());
            existing.systemd_active = is_active;
            if is_active {
                existing.running_background = true;
            }
            if existing.fallback_icon.is_none() {
                existing.fallback_icon = Some(svc.fallback_icon.to_string());
            }
            continue;
        }
        let (name, _) = app_name_and_icon(svc.app_id, Some(svc.fallback_name), Some(svc.fallback_icon));
        by_id.insert(
            svc.app_id.to_string(),
            BackgroundRowModel {
                app_id: svc.app_id.to_string(),
                name,
                fallback_icon: Some(svc.fallback_icon.to_string()),
                allowed: is_active,
                running_background: is_active,
                running_foreground: open_windows.contains(svc.app_id),
                portal_managed: notifications::is_flatpak_app(svc.app_id),
                systemd_unit: Some(svc.unit.to_string()),
                systemd_active: is_active,
                autostart_path: None,
                status_message: None,
            },
        );
    }

    // 4. Installed user XDG autostart entries (~/.config/autostart/*.desktop).
    for auto in autostart_entries {
        if let Some(existing) = by_id.get_mut(&auto.app_id) {
            existing.autostart_path = Some(auto.path);
            continue;
        }
        let (name, _) = app_name_and_icon(&auto.app_id, Some(&auto.name), auto.icon.as_deref());
        by_id.insert(
            auto.app_id.clone(),
            BackgroundRowModel {
                app_id: auto.app_id.clone(),
                name,
                fallback_icon: auto.icon,
                allowed: auto.enabled,
                running_background: false,
                running_foreground: open_windows.contains(&auto.app_id),
                portal_managed: false,
                systemd_unit: None,
                systemd_active: false,
                autostart_path: Some(auto.path),
                status_message: None,
            },
        );
    }

    sort_background_models(by_id.into_values().collect())
}

fn sort_background_models(mut models: Vec<BackgroundRowModel>) -> Vec<BackgroundRowModel> {
    models.sort_by(|a, b| {
        b.running_background
            .cmp(&a.running_background)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.to_lowercase().cmp(&b.app_id.to_lowercase()))
    });
    models
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DefaultAppRowSnapshot {
    label: &'static str,
    candidate_ids: Vec<String>,
    selected_id: Option<String>,
}

fn default_app_candidates(probe: &str) -> Vec<gio::AppInfo> {
    // Use `recommended_for_type` so MIME superclass fallbacks (e.g. `text/plain`
    // text editors appearing for `text/calendar`) never pollute unrelated categories.
    gio::AppInfo::recommended_for_type(probe)
}

fn snapshot_default_apps() -> Vec<DefaultAppRowSnapshot> {
    let mut out = Vec::new();
    for cat in DEFAULT_APPS {
        let candidates = default_app_candidates(cat.probe);
        if candidates.is_empty() {
            continue;
        }
        let candidate_ids: Vec<String> = candidates
            .iter()
            .map(|a| {
                a.id()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| a.display_name().to_string())
            })
            .collect();
        let selected_id = gio::AppInfo::default_for_type(cat.probe, false)
            .and_then(|a| a.id().map(|s| s.to_string()));
        out.push(DefaultAppRowSnapshot {
            label: cat.label,
            candidate_ids,
            selected_id,
        });
    }
    out
}

fn populate_defaults_group(
    root: &gtk::Box,
    group: &adw::PreferencesGroup,
    rows: &RefCell<Vec<gtk::Widget>>,
) {
    for old in rows.borrow_mut().drain(..) {
        group.remove(&old);
    }
    for cat in DEFAULT_APPS {
        let candidates = default_app_candidates(cat.probe);
        if candidates.is_empty() {
            continue;
        }
        let current = gio::AppInfo::default_for_type(cat.probe, false);
        let names: Vec<String> = candidates
            .iter()
            .map(|a| a.display_name().to_string())
            .collect();
        let name_refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let row = adw::ComboRow::builder().title(cat.label).build();
        row.set_model(Some(&gtk::StringList::new(&name_refs)));

        let mut selected = 0u32;
        if let Some(cur) = &current {
            if let Some(cur_id) = cur.id() {
                if let Some(pos) = candidates.iter().position(|a| a.id() == Some(cur_id.clone())) {
                    selected = pos as u32;
                }
            }
        }
        row.set_selected(selected);

        let root_err = root.clone();
        let mimes = cat.mimes;
        row.connect_selected_notify(move |combo| {
            let Some(app) = candidates.get(combo.selected() as usize) else {
                return;
            };
            let mut failed = Vec::new();
            for &mime in mimes {
                if app.set_as_default_for_type(mime).is_err() {
                    failed.push(mime);
                }
            }
            if !failed.is_empty() {
                helpers::show_error_for(
                    &root_err,
                    "既定のアプリを変えられなかった",
                    &format!("次の種類で失敗した: {}", failed.join(", ")),
                );
            }
        });
        group.add(&row);
        rows.borrow_mut().push(row.upcast());
    }
}

fn media_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings("org.gnome.desktop.media-handling")?;
    let group = adw::PreferencesGroup::builder()
        .title("リムーバブルメディア")
        .description("USB メモリやディスクを挿したときの動き")
        .build();

    for (key, title, subtitle) in [
        ("automount", "挿したら自動でマウントする", None),
        ("automount-open", "マウントしたらファイル一覧を開く", None),
        (
            "autorun-never",
            "自動再生を使わない",
            Some("入れると、挿したときに何をするか訊かれなくなる"),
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
        group.add(&row);
    }
    Some(group)
}

fn populate_background_group(
    root: &gtk::Box,
    group: &adw::PreferencesGroup,
    rows: &RefCell<Vec<gtk::Widget>>,
    models: &[BackgroundRowModel],
    on_mutated: &Rc<dyn Fn()>,
) {
    for old in rows.borrow_mut().drain(..) {
        group.remove(&old);
    }

    let running_count = models.iter().filter(|m| m.running_background).count();
    let desc = if running_count > 0 {
        format!(
            "ウィンドウを閉じても動き続けてよいか（{} 件がバックグラウンド実行中・リアルタイム同期）",
            running_count
        )
    } else {
        "ウィンドウを閉じても動き続けてよいか（現在のシステム状態とリアルタイム同期）".to_string()
    };
    group.set_description(Some(&desc));

    if models.is_empty() {
        let empty = adw::ActionRow::builder()
            .title("対象のバックグラウンドアプリがありません")
            .subtitle("バックグラウンド実行または自動起動のアプリが検出されるとここに並びます")
            .build();
        group.add(&empty);
        rows.borrow_mut().push(empty.upcast());
        return;
    }

    for model in models {
        let (_, icon) = app_name_and_icon(
            &model.app_id,
            Some(&model.name),
            model.fallback_icon.as_deref(),
        );
        let row = adw::SwitchRow::builder()
            .title(&model.name)
            .subtitle(model.subtitle())
            .build();
        if let Some(ic) = icon {
            let img = gtk::Image::from_gicon(&ic);
            img.set_pixel_size(24);
            row.add_prefix(&img);
        }
        let syncing = Rc::new(Cell::new(true));
        row.set_active(model.allowed);
        syncing.set(false);

        let root_err = root.clone();
        let app_id = model.app_id.clone();
        let portal_managed = model.portal_managed;
        let systemd_unit = model.systemd_unit.clone();
        let autostart_path = model.autostart_path.clone();
        let on_mutated_cb = Rc::clone(on_mutated);
        let syncing_cb = Rc::clone(&syncing);
        row.connect_active_notify(move |sw| {
            if syncing_cb.get() {
                return;
            }
            let allow = sw.is_active();
            let mut errors: Vec<String> = Vec::new();
            if portal_managed {
                if let Some(err) = set_permission(
                    notif_common::BACKGROUND_TABLE,
                    notif_common::BACKGROUND_ID,
                    &app_id,
                    allow,
                ) {
                    errors.push(err);
                }
            }
            if let Some(unit) = systemd_unit.as_deref() {
                if let Some(err) = control_systemd_user_unit(unit, allow) {
                    errors.push(err);
                }
            }
            if let Some(path) = autostart_path.as_deref() {
                if let Some(err) = set_autostart_enabled(path, allow) {
                    errors.push(err);
                }
            }
            if !errors.is_empty() {
                syncing_cb.set(true);
                sw.set_active(!allow);
                syncing_cb.set(false);
                helpers::show_error_for(
                    &root_err,
                    "バックグラウンド実行を変えられなかった",
                    &errors.join("\n"),
                );
            } else {
                on_mutated_cb();
            }
        });

        group.add(&row);
        rows.borrow_mut().push(row.upcast());
    }
}

fn notification_row_subtitle(app: &notifications::UnifiedNotificationApp) -> String {
    let state = if !app.enabled {
        "通知しない"
    } else if app.show_banners {
        "バナーを出す"
    } else {
        "通知のみ (バナーなし)"
    };
    if app.name != app.app_id {
        format!("{state} · {}", app.app_id)
    } else {
        state.to_string()
    }
}

fn populate_notifications_group(
    root: &gtk::Box,
    group: &adw::PreferencesGroup,
    rows: &RefCell<Vec<gtk::Widget>>,
    apps: &[notifications::UnifiedNotificationApp],
    global_banners: bool,
    on_mutated: &Rc<dyn Fn()>,
) {
    for old in rows.borrow_mut().drain(..) {
        group.remove(&old);
    }

    let desc = if !global_banners {
        format!(
            "通知を出してよいか（{} 件・おやすみモード中: バナー非表示・「アプリごとの通知」とリアルタイム同期）",
            apps.len()
        )
    } else if !apps.is_empty() {
        format!(
            "通知を出してよいか（{} 件・「アプリごとの通知」および通知デーモンとリアルタイム同期）",
            apps.len()
        )
    } else {
        "通知を出してよいか（「アプリごとの通知」および通知デーモンとリアルタイム同期）"
            .to_string()
    };
    group.set_description(Some(&desc));

    if apps.is_empty() {
        let empty = adw::ActionRow::builder()
            .title("通知を出したアプリがまだありません")
            .subtitle("アプリが通知を出すと自動的にここへ追加されます")
            .build();
        group.add(&empty);
        rows.borrow_mut().push(empty.upcast());
        return;
    }

    for app in apps {
        let row = adw::SwitchRow::builder()
            .title(&app.name)
            .subtitle(notification_row_subtitle(app))
            .build();
        if let Some(ic) = notifications::app_icon_for(&app.app_id) {
            let img = gtk::Image::from_gicon(&ic);
            img.set_pixel_size(24);
            row.add_prefix(&img);
        }
        let syncing = Rc::new(Cell::new(true));
        row.set_active(app.enabled);
        syncing.set(false);

        let root_err = root.clone();
        let app_id = app.app_id.clone();
        let on_mutated_cb = Rc::clone(on_mutated);
        let syncing_cb = Rc::clone(&syncing);
        row.connect_active_notify(move |sw| {
            if syncing_cb.get() {
                return;
            }
            let allow = sw.is_active();
            if let Some(err) = notifications::set_unified_notification_enabled(&app_id, allow) {
                syncing_cb.set(true);
                sw.set_active(!allow);
                syncing_cb.set(false);
                helpers::show_error_for(&root_err, "通知の権限を変えられなかった", &err);
            } else {
                on_mutated_cb();
            }
        });

        group.add(&row);
        rows.borrow_mut().push(row.upcast());
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SimplePermRowModel {
    app_id: String,
    name: String,
    allowed: bool,
}

fn collect_extra_permission_models(table: &str, key: &str) -> Vec<SimplePermRowModel> {
    let perms = lookup_permissions(table, key);
    let mut out = Vec::new();
    for (app_id, vals) in perms {
        if !notifications::is_app_installed(&app_id) {
            continue;
        }
        let (name, _) = app_name_and_icon(&app_id, None, None);
        out.push(SimplePermRowModel {
            app_id,
            name,
            allowed: vals.iter().any(|v| v == "yes"),
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.app_id.to_lowercase().cmp(&b.app_id.to_lowercase()))
    });
    out
}

fn populate_extra_permission_group(
    root: &gtk::Box,
    table: &'static str,
    key: &'static str,
    group: &adw::PreferencesGroup,
    rows: &RefCell<Vec<gtk::Widget>>,
    models: &[SimplePermRowModel],
) {
    for old in rows.borrow_mut().drain(..) {
        group.remove(&old);
    }
    group.set_visible(!models.is_empty());
    for model in models {
        let (_, icon) = app_name_and_icon(&model.app_id, Some(&model.name), None);
        let row = adw::SwitchRow::builder().title(&model.name).build();
        if model.name != model.app_id {
            row.set_subtitle(&model.app_id);
        }
        if let Some(ic) = icon {
            let img = gtk::Image::from_gicon(&ic);
            img.set_pixel_size(24);
            row.add_prefix(&img);
        }
        let syncing = Rc::new(Cell::new(true));
        row.set_active(model.allowed);
        syncing.set(false);

        let root_err = root.clone();
        let app_id = model.app_id.clone();
        let syncing_cb = Rc::clone(&syncing);
        row.connect_active_notify(move |sw| {
            if syncing_cb.get() {
                return;
            }
            let allow = sw.is_active();
            if let Some(err) = set_permission(table, key, &app_id, allow) {
                syncing_cb.set(true);
                sw.set_active(!allow);
                syncing_cb.set(false);
                helpers::show_error_for(&root_err, "権限を変えられなかった", &err);
            }
        });
        group.add(&row);
        rows.borrow_mut().push(row.upcast());
    }
}

pub fn build_applications_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page = adw::PreferencesPage::new();
    page.set_vexpand(true);

    let screen_time_grp = crate::screen_time::build_screen_time_section(&root);
    page.add(&screen_time_grp);

    let defaults_grp = adw::PreferencesGroup::builder()
        .title("既定のアプリ")
        .description("その種類のファイルやリンクを開くアプリ")
        .build();
    let defaults_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    let last_defaults: Rc<RefCell<Option<Vec<DefaultAppRowSnapshot>>>> =
        Rc::new(RefCell::new(None));
    page.add(&defaults_grp);

    if let Some(media) = media_group() {
        page.add(&media);
    }

    let bg_grp = adw::PreferencesGroup::builder()
        .title("バックグラウンド実行")
        .description("ウィンドウを閉じても動き続けてよいか（現在のシステム状態とリアルタイム同期）")
        .build();
    let bg_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    let last_bg: Rc<RefCell<Option<Vec<BackgroundRowModel>>>> = Rc::new(RefCell::new(None));
    page.add(&bg_grp);

    let notif_grp = adw::PreferencesGroup::builder()
        .title("通知")
        .description("通知を出してよいか（「アプリごとの通知」および通知デーモンとリアルタイム同期）")
        .build();
    let notif_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    let last_notif: Rc<RefCell<Option<(bool, Vec<notifications::UnifiedNotificationApp>)>>> =
        Rc::new(RefCell::new(None));
    page.add(&notif_grp);

    let mut extra_groups = Vec::new();
    for &(table, key, title, subtitle) in EXTRA_PERMISSION_TABLES {
        let g = adw::PreferencesGroup::builder()
            .title(title)
            .description(subtitle)
            .visible(false)
            .build();
        page.add(&g);
        extra_groups.push((
            table,
            key,
            g,
            Rc::new(RefCell::new(Vec::<gtk::Widget>::new())),
            Rc::new(RefCell::new(None::<Vec<SimplePermRowModel>>)),
        ));
    }

    root.append(&page);

    // Keep live per-child GSettings watchers so toggling inside 「アプリごとの通知」
    // (or via gsettings/dconf) updates the 「通知」 section instantaneously.
    let child_notif_watchers: Rc<RefCell<HashMap<String, gio::Settings>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let refresh_queued = Rc::new(Cell::new(false));
    let refresh_fn_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));

    let schedule_refresh: Rc<dyn Fn()> = {
        let queued = Rc::clone(&refresh_queued);
        let slot = Rc::clone(&refresh_fn_slot);
        Rc::new(move || {
            if queued.replace(true) {
                return;
            }
            let q = Rc::clone(&queued);
            let s = Rc::clone(&slot);
            glib::idle_add_local_once(move || {
                q.set(false);
                if let Some(f) = s.borrow().as_ref() {
                    f();
                }
            });
        })
    };

    let sync_child_watchers = {
        let watchers = Rc::clone(&child_notif_watchers);
        let sched = Rc::clone(&schedule_refresh);
        Rc::new(move |apps: &[notifications::UnifiedNotificationApp]| {
            let wanted: HashSet<String> = apps
                .iter()
                .filter(|a| !a.child.is_empty())
                .map(|a| a.child.clone())
                .collect();
            let mut map = watchers.borrow_mut();
            map.retain(|k, _| wanted.contains(k));
            for child in wanted {
                if map.contains_key(&child) {
                    continue;
                }
                if let Some(settings) = notifications::app_settings(&child) {
                    let s1 = Rc::clone(&sched);
                    settings.connect_changed(Some("enable"), move |_, _| s1());
                    let s2 = Rc::clone(&sched);
                    settings.connect_changed(Some("show-banners"), move |_, _| s2());
                    map.insert(child, settings);
                }
            }
        })
    };

    let refresh_all: Rc<dyn Fn()> = {
        let root_w = root.downgrade();
        let defaults_grp = defaults_grp.clone();
        let defaults_rows = Rc::clone(&defaults_rows);
        let last_defaults = Rc::clone(&last_defaults);
        let bg_grp = bg_grp.clone();
        let bg_rows = Rc::clone(&bg_rows);
        let last_bg = Rc::clone(&last_bg);
        let notif_grp = notif_grp.clone();
        let notif_rows = Rc::clone(&notif_rows);
        let last_notif = Rc::clone(&last_notif);
        let sync_watchers = Rc::clone(&sync_child_watchers);
        let sched = Rc::clone(&schedule_refresh);
        let extra_groups = extra_groups.clone();
        Rc::new(move || {
            let Some(root_live) = root_w.upgrade() else {
                return;
            };

            let def_snap = snapshot_default_apps();
            if last_defaults.borrow().as_ref() != Some(&def_snap) {
                populate_defaults_group(&root_live, &defaults_grp, &defaults_rows);
                *last_defaults.borrow_mut() = Some(def_snap);
            }

            let bg_models = collect_background_models();
            if last_bg.borrow().as_ref() != Some(&bg_models) {
                populate_background_group(&root_live, &bg_grp, &bg_rows, &bg_models, &sched);
                *last_bg.borrow_mut() = Some(bg_models);
            }

            let global_banners = helpers::try_settings(notif_common::BASE_SCHEMA)
                .map(|s| s.boolean("show-banners"))
                .unwrap_or(true);
            let notif_apps = notifications::list_unified_notification_apps();
            sync_watchers(&notif_apps);
            let notif_snap = (global_banners, notif_apps);
            if last_notif.borrow().as_ref() != Some(&notif_snap) {
                populate_notifications_group(
                    &root_live,
                    &notif_grp,
                    &notif_rows,
                    &notif_snap.1,
                    notif_snap.0,
                    &sched,
                );
                *last_notif.borrow_mut() = Some(notif_snap);
            }

            for (table, key, grp, rows, last_slot) in &extra_groups {
                let models = collect_extra_permission_models(table, key);
                if last_slot.borrow().as_ref() != Some(&models) {
                    populate_extra_permission_group(&root_live, table, key, grp, rows, &models);
                    *last_slot.borrow_mut() = Some(models);
                }
            }
        })
    };

    notifications::reconcile_stale_portal_disables();
    *refresh_fn_slot.borrow_mut() = Some(Rc::clone(&refresh_all));
    refresh_all();

    // --- Real-time system subscriptions ---
    let base_notif_settings: Rc<RefCell<Option<gio::Settings>>> = Rc::new(RefCell::new(None));
    if let Some(base) = helpers::try_settings(notif_common::BASE_SCHEMA) {
        let s1 = Rc::clone(&schedule_refresh);
        base.connect_changed(Some("application-children"), move |_, _| s1());
        let s2 = Rc::clone(&schedule_refresh);
        base.connect_changed(Some("show-banners"), move |_, _| s2());
        *base_notif_settings.borrow_mut() = Some(base);
    }

    let app_monitor = gio::AppInfoMonitor::get();
    let app_mon_sig = {
        let sched = Rc::clone(&schedule_refresh);
        app_monitor.connect_changed(move |_| sched())
    };

    let dbus_subs: Rc<RefCell<Vec<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(Vec::new()));
    if let Some(bus) = notifications::session_bus() {
        // 1. PermissionStore.Changed (background, notifications, devices, location).
        {
            let sched = Rc::clone(&schedule_refresh);
            let prev_notif_portal =
                Rc::new(RefCell::new(notifications::lookup_notification_permissions()));
            let id = bus.signal_subscribe(
                Some(notif_common::PERMISSION_STORE_BUS),
                Some(notif_common::PERMISSION_STORE_IFACE),
                Some("Changed"),
                Some(notif_common::PERMISSION_STORE_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                move |_conn, _sender, _path, _iface, _signal, params| {
                    let table = params.child_value(0).str().map(str::to_string);
                    let id = params.child_value(1).str().map(str::to_string);
                    if table.as_deref() == Some(notif_common::NOTIFICATIONS_TABLE)
                        && id.as_deref() == Some(notif_common::NOTIFICATIONS_ID)
                    {
                        if let Some(raw_map) =
                            params.child_value(4).get::<HashMap<String, Vec<String>>>()
                        {
                            let parsed: HashMap<String, bool> = raw_map
                                .into_iter()
                                .filter(|(app, _)| !app.is_empty())
                                .map(|(app, vals)| (app, vals.iter().any(|v| v == "yes")))
                                .collect();
                            let changed = notifications::diff_portal_permissions(
                                &prev_notif_portal.borrow(),
                                &parsed,
                            );
                            *prev_notif_portal.borrow_mut() = parsed;
                            if !changed.is_empty() {
                                notifications::sync_portal_notifications_to_gsettings(&changed);
                            }
                        }
                    }
                    sched();
                },
            );
            dbus_subs.borrow_mut().push((bus.clone(), id));
        }

        // 2. xdg-desktop-portal BackgroundMonitor PropertiesChanged (BackgroundApps).
        {
            let sched = Rc::clone(&schedule_refresh);
            let id = bus.signal_subscribe(
                Some(BG_MONITOR_BUS),
                Some(DBUS_PROPS),
                Some("PropertiesChanged"),
                Some(BG_MONITOR_PATH),
                Some(BG_MONITOR_IFACE),
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, _| sched(),
            );
            dbus_subs.borrow_mut().push((bus.clone(), id));
        }

        // 3. systemd user manager JobRemoved / UnitFilesChanged for background services.
        {
            let sched = Rc::clone(&schedule_refresh);
            let id = bus.signal_subscribe(
                Some(SYSTEMD_BUS),
                Some(SYSTEMD_MANAGER),
                Some("JobRemoved"),
                Some(SYSTEMD_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, params| {
                    let unit_val = params.child_value(2);
                    let unit = unit_val.str().unwrap_or("");
                    if TRACKED_SYSTEMD_BG_APPS.iter().any(|t| t.unit == unit) {
                        sched();
                    }
                },
            );
            dbus_subs.borrow_mut().push((bus.clone(), id));
        }
    }

    // 4. Directory file monitors on `$XDG_RUNTIME_DIR/.flatpak` and `~/.config/autostart`.
    let file_monitors: Rc<RefCell<Vec<gio::FileMonitor>>> = Rc::new(RefCell::new(Vec::new()));
    for maybe_dir in [flatpak_runtime_dir(), user_autostart_dir()] {
        if let Some(dir) = maybe_dir {
            if dir.is_dir() {
                let gfile = gio::File::for_path(&dir);
                if let Ok(mon) =
                    gfile.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
                {
                    let sched = Rc::clone(&schedule_refresh);
                    mon.connect_changed(move |_, _, _, _| sched());
                    file_monitors.borrow_mut().push(mon);
                }
            }
        }
    }

    // 5. Refresh immediately when the tab becomes visible (mapped) and periodically
    //    while visible to track window foreground/background transitions live.
    let root_map_sched = Rc::clone(&schedule_refresh);
    root.connect_map(move |_| root_map_sched());

    let poll_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    {
        let root_w = root.downgrade();
        let sched = Rc::clone(&schedule_refresh);
        let poll_slot = Rc::clone(&poll_source);
        let src = glib::timeout_add_local(Duration::from_secs(3), move || {
            let Some(live) = root_w.upgrade() else {
                *poll_slot.borrow_mut() = None;
                return glib::ControlFlow::Break;
            };
            if live.is_mapped() {
                sched();
            }
            glib::ControlFlow::Continue
        });
        *poll_source.borrow_mut() = Some(src);
    }

    // Cleanly release all subscriptions and timers on destroy.
    let app_mon_drop = app_monitor;
    let app_mon_sig_cell = RefCell::new(Some(app_mon_sig));
    root.connect_destroy(move |_| {
        *refresh_fn_slot.borrow_mut() = None;
        let _ = base_notif_settings.borrow_mut().take();
        child_notif_watchers.borrow_mut().clear();
        for (bus, id) in dbus_subs.borrow_mut().drain(..) {
            bus.signal_unsubscribe(id);
        }
        for mon in file_monitors.borrow_mut().drain(..) {
            mon.cancel();
        }
        if let Some(sig) = app_mon_sig_cell.borrow_mut().take() {
            app_mon_drop.disconnect(sig);
        }
        if let Some(src) = poll_source.borrow_mut().take() {
            if glib::MainContext::default().find_source_by_id(&src).is_some() {
                src.remove();
            }
        }
    });

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flatpak_instance_info_file() {
        let raw = r#"[Application]
name=com.dropbox.Client
runtime=runtime/org.gnome.Platform/x86_64/51

[Instance]
instance-id=1589394259
"#;
        assert_eq!(
            parse_flatpak_instance_app_id(raw).as_deref(),
            Some("com.dropbox.Client")
        );
        assert_eq!(parse_flatpak_instance_app_id("[Instance]\nname=ignored"), None);
    }

    #[test]
    fn parses_and_rewrites_autostart_desktop() {
        let raw = "[Desktop Entry]\nType=Application\nName=librepods\nExec=/usr/bin/librepods --hide\nIcon=librepods\nX-GNOME-Autostart-enabled=true\n";
        let path = Path::new("/tmp/librepods.desktop");
        let parsed = parse_autostart_desktop(path, raw).unwrap();
        assert_eq!(parsed.app_id, "librepods");
        assert_eq!(parsed.name, "librepods");
        assert!(parsed.enabled);

        let disabled = rewrite_autostart_enabled(raw, false);
        assert!(disabled.contains("X-GNOME-Autostart-enabled=false\n"));
        assert!(!disabled.contains("X-GNOME-Autostart-enabled=true"));
        assert!(!parse_autostart_desktop(path, &disabled).unwrap().enabled);

        let no_key = "[Desktop Entry]\nType=Application\nName=Test\nExec=test\n";
        let appended = rewrite_autostart_enabled(no_key, false);
        assert!(appended.contains("X-GNOME-Autostart-enabled=false\n"));

        let hidden = "[Desktop Entry]\nType=Application\nName=Gone\nHidden=true\n";
        assert!(parse_autostart_desktop(path, hidden).is_none());
    }

    #[test]
    fn sorts_running_background_apps_first_and_formats_subtitles() {
        let a = BackgroundRowModel {
            app_id: "org.blender.Blender".into(),
            name: "Blender".into(),
            fallback_icon: None,
            allowed: true,
            running_background: false,
            running_foreground: false,
            portal_managed: true,
            systemd_unit: None,
            systemd_active: false,
            autostart_path: None,
            status_message: None,
        };
        let b = BackgroundRowModel {
            app_id: "com.dropbox.Client".into(),
            name: "Dropbox".into(),
            fallback_icon: None,
            allowed: true,
            running_background: true,
            running_foreground: false,
            portal_managed: true,
            systemd_unit: Some("dropbox-flatpak.service".into()),
            systemd_active: true,
            autostart_path: None,
            status_message: None,
        };
        let sorted = sort_background_models(vec![a, b]);
        assert_eq!(sorted[0].app_id, "com.dropbox.Client");
        assert_eq!(sorted[0].subtitle(), "バックグラウンド実行中 · com.dropbox.Client");
        assert_eq!(sorted[1].app_id, "org.blender.Blender");
        assert_eq!(sorted[1].subtitle(), "許可 · org.blender.Blender");
    }
}
