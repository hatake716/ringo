//! Global and per-application notification settings (`org.gnome.desktop.notifications`)
//! with real-time bidirectional synchronization to `org.freedesktop.impl.portal.PermissionStore`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use ringo_common::notifications as notif_common;

use crate::helpers;

const APP_KEYS: &[(&str, &str, Option<&str>)] = &[
    ("enable", "通知を許可", None),
    (
        "show-banners",
        "バナーを出す",
        Some("画面の隅に一時的に表示する"),
    ),
    ("show-in-lock-screen", "ロック画面に出す", None),
    (
        "details-in-lock-screen",
        "ロック画面で内容も出す",
        Some("切ると件名だけになる"),
    ),
    ("enable-sound-alerts", "音を鳴らす", None),
];

pub fn session_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()
}

pub fn bus_name_has_owner(bus: &gio::DBusConnection, name: &str) -> bool {
    bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&(name,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        500,
        gio::Cancellable::NONE,
    )
    .ok()
    .and_then(|v| v.child_value(0).get::<bool>())
    .unwrap_or(false)
}

pub fn permission_store_available(bus: &gio::DBusConnection) -> bool {
    if bus_name_has_owner(bus, notif_common::PERMISSION_STORE_BUS) {
        return true;
    }
    bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "ListActivatableNames",
        None,
        None,
        gio::DBusCallFlags::NONE,
        500,
        gio::Cancellable::NONE,
    )
    .ok()
    .and_then(|v| v.child_value(0).get::<Vec<String>>())
    .is_some_and(|names| names.iter().any(|n| n == notif_common::PERMISSION_STORE_BUS))
}

pub fn flatpak_app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let user_data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(d) = user_data {
        dirs.push(d.join("flatpak/app"));
    }
    dirs.push(PathBuf::from("/var/lib/flatpak/app"));
    dirs
}

pub fn is_flatpak_app(app_id: &str) -> bool {
    let norm = notif_common::normalize_app_id(app_id);
    if norm.is_empty() || norm.contains('/') || norm.contains("..") {
        return false;
    }
    flatpak_app_dirs()
        .into_iter()
        .any(|root| root.join(&norm).join("current").exists())
}

pub fn resolve_installed_desktop_info(app_id: &str) -> Option<gio::DesktopAppInfo> {
    let desktop_id = notif_common::desktop_id_for_app_id(app_id);
    if desktop_id.is_empty() {
        return None;
    }
    let info = gio::DesktopAppInfo::new(&desktop_id)?;
    if info.is_hidden() {
        return None;
    }
    Some(info)
}

pub fn is_app_installed(app_id: &str) -> bool {
    resolve_installed_desktop_info(app_id).is_some() || is_flatpak_app(app_id)
}

pub fn app_settings(child: &str) -> Option<gio::Settings> {
    helpers::try_settings_with_path(
        notif_common::APP_SCHEMA,
        &notif_common::app_settings_path(child),
    )
}

pub fn lookup_notification_permissions() -> HashMap<String, bool> {
    let Some(bus) = session_bus() else {
        return HashMap::new();
    };
    if !permission_store_available(&bus) {
        return HashMap::new();
    }
    let Ok(res) = bus.call_sync(
        Some(notif_common::PERMISSION_STORE_BUS),
        notif_common::PERMISSION_STORE_PATH,
        notif_common::PERMISSION_STORE_IFACE,
        "Lookup",
        Some(&(notif_common::NOTIFICATIONS_TABLE, notif_common::NOTIFICATIONS_ID).to_variant()),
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
    perms
        .into_iter()
        .filter(|(app, _)| !app.is_empty())
        .map(|(app, vals)| (app, vals.iter().any(|v| v == "yes")))
        .collect()
}

pub fn set_notification_permission(app_id: &str, allow: bool) -> Option<String> {
    let Some(bus) = session_bus() else {
        return Some("セッションバスに接続できない".to_string());
    };
    if !permission_store_available(&bus) {
        return None;
    }
    let val = vec![if allow { "yes" } else { "no" }];
    if let Err(err) = bus.call_sync(
        Some(notif_common::PERMISSION_STORE_BUS),
        notif_common::PERMISSION_STORE_PATH,
        notif_common::PERMISSION_STORE_IFACE,
        "SetPermission",
        Some(
            &(
                notif_common::NOTIFICATIONS_TABLE,
                true,
                notif_common::NOTIFICATIONS_ID,
                app_id,
                val,
            )
                .to_variant(),
        ),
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

/// Reconciles per-app GSettings `(enable, is_explicitly_set)` and PermissionStore `Option<bool>`.
///
/// - When GSettings explicitly disables notifications (`Some((false, true))`), that wins even
///   over a stale PermissionStore `"yes"`.
/// - When PermissionStore explicitly denies notifications (`Some(false)`), that disables
///   notifications unless GSettings was explicitly re-enabled (which always mirrors back to
///   PermissionStore).
pub fn reconcile_notification_enabled(
    gsettings_enable: Option<(bool, bool)>,
    portal_enable: Option<bool>,
) -> bool {
    match (gsettings_enable, portal_enable) {
        (Some((false, _)), _) => false,
        (Some((true, true)), Some(false)) => false,
        (Some((true, true)), _) => true,
        (Some((true, false)), Some(p)) => p,
        (Some((true, false)), None) => true,
        (None, Some(p)) => p,
        (None, None) => true,
    }
}

/// Ensures `desktop_id` is registered under `org.gnome.desktop.notifications::application-children`
/// and returns its canonical child ID.
pub fn ensure_gsettings_notification_child(desktop_id: &str) -> Option<String> {
    let base = helpers::try_settings(notif_common::BASE_SCHEMA)?;
    let canonical_desktop = notif_common::desktop_id_for_app_id(desktop_id);
    let child = notif_common::child_id_for_desktop_id(&canonical_desktop);
    if child.is_empty() {
        return None;
    }
    if let Some(settings) = app_settings(&child) {
        if settings.string("application-id").as_str() != canonical_desktop {
            let _ = settings.set_string("application-id", &canonical_desktop);
        }
    }
    let current: Vec<String> = base
        .strv("application-children")
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if !current.iter().any(|c| c == &child) {
        let mut next: Vec<&str> = current.iter().map(|s| s.as_str()).collect();
        next.push(&child);
        let _ = base.set_strv("application-children", next);
    }
    Some(child)
}

/// Mirrors a GSettings `enable` toggle to PermissionStore when applicable (Flatpak apps or
/// apps already recorded in PermissionStore), skipping no-op writes to avoid signal loops.
pub fn mirror_gsettings_enable_to_portal(desktop_id: &str, allow: bool) -> Option<String> {
    let app_id = notif_common::normalize_app_id(desktop_id);
    if app_id.is_empty() {
        return None;
    }
    let portal = lookup_notification_permissions();
    let present = portal.get(&app_id).copied();
    if present.is_none() && !is_flatpak_app(&app_id) {
        return None;
    }
    if present == Some(allow) {
        return None;
    }
    set_notification_permission(&app_id, allow)
}

/// Computes only the entries whose boolean value actually changed between `prev` and `next`
/// (ignoring unchanged stale entries carried along in `PermissionStore.Changed`).
pub fn diff_portal_permissions(
    prev: &HashMap<String, bool>,
    next: &HashMap<String, bool>,
) -> HashMap<String, bool> {
    next.iter()
        .filter(|(k, &v)| prev.get(*k) != Some(&v))
        .map(|(k, &v)| (k.clone(), v))
        .collect()
}

/// Applies only changed `PermissionStore.Changed` notification entries into GSettings so both
/// panels stay synchronized in real time without overwriting unrelated apps.
pub fn sync_portal_notifications_to_gsettings(changed_portal_perms: &HashMap<String, bool>) {
    for (app_id, &allow) in changed_portal_perms {
        if !is_app_installed(app_id) {
            continue;
        }
        let desktop_id = notif_common::desktop_id_for_app_id(app_id);
        let child = notif_common::child_id_for_desktop_id(&desktop_id);
        if child.is_empty() {
            continue;
        }
        if let Some(settings) = app_settings(&child) {
            if settings.boolean("enable") != allow {
                let _ = ensure_gsettings_notification_child(&desktop_id);
                let _ = settings.set_boolean("enable", allow);
            }
        }
    }
}

/// Reconciles any explicit GSettings `enable = false` that still has a stale `"yes"` in
/// `PermissionStore`, so `xdg-desktop-portal` and Ringo Shell enforce the same policy.
pub fn reconcile_stale_portal_disables() {
    let portal = lookup_notification_permissions();
    if portal.is_empty() {
        return;
    }
    let Some(base) = helpers::try_settings(notif_common::BASE_SCHEMA) else {
        return;
    };
    for child in base.strv("application-children") {
        let Some(settings) = app_settings(child.as_str()) else {
            continue;
        };
        let desktop_id = settings.string("application-id").to_string();
        let app_id = notif_common::normalize_app_id(&desktop_id);
        if app_id.is_empty() || !is_app_installed(&app_id) {
            continue;
        }
        if settings.user_value("enable").is_some()
            && !settings.boolean("enable")
            && portal.get(&app_id) == Some(&true)
        {
            let _ = set_notification_permission(&app_id, false);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnifiedNotificationApp {
    pub app_id: String,
    pub desktop_id: String,
    pub child: String,
    pub name: String,
    pub enabled: bool,
    pub show_banners: bool,
}

/// Returns all currently installed apps that participate in notification settings, unifying
/// `org.gnome.desktop.notifications` and `PermissionStore ("notifications", "notification")`.
pub fn list_unified_notification_apps() -> Vec<UnifiedNotificationApp> {
    let portal_perms = lookup_notification_permissions();
    let mut by_app_id: BTreeMap<String, UnifiedNotificationApp> = BTreeMap::new();

    if let Some(base) = helpers::try_settings(notif_common::BASE_SCHEMA) {
        for child in base.strv("application-children") {
            let Some(settings) = app_settings(child.as_str()) else {
                continue;
            };
            let desktop_id = settings.string("application-id").to_string();
            let app_id = notif_common::normalize_app_id(&desktop_id);
            if app_id.is_empty() {
                continue;
            }
            let Some(info) = resolve_installed_desktop_info(&app_id) else {
                continue;
            };
            let gs_enable = (
                settings.boolean("enable"),
                settings.user_value("enable").is_some(),
            );
            let portal = portal_perms.get(&app_id).copied();
            let enabled = reconcile_notification_enabled(Some(gs_enable), portal);
            let show_banners = settings.boolean("show-banners");
            by_app_id.entry(app_id.clone()).or_insert_with(|| {
                UnifiedNotificationApp {
                    app_id,
                    desktop_id,
                    child: child.to_string(),
                    name: info.display_name().to_string(),
                    enabled,
                    show_banners,
                }
            });
        }
    }

    for (app_id, portal_allow) in portal_perms {
        if by_app_id.contains_key(&app_id) || !is_app_installed(&app_id) {
            continue;
        }
        let desktop_id = notif_common::desktop_id_for_app_id(&app_id);
        let child = notif_common::child_id_for_desktop_id(&desktop_id);
        let name = resolve_installed_desktop_info(&app_id)
            .map(|i| i.display_name().to_string())
            .unwrap_or_else(|| app_id.clone());
        let (gs_enable, show_banners) = app_settings(&child)
            .map(|s| {
                (
                    Some((s.boolean("enable"), s.user_value("enable").is_some())),
                    s.boolean("show-banners"),
                )
            })
            .unwrap_or((None, true));
        let enabled = reconcile_notification_enabled(gs_enable, Some(portal_allow));
        by_app_id.insert(
            app_id.clone(),
            UnifiedNotificationApp {
                app_id,
                desktop_id,
                child,
                name,
                enabled,
                show_banners,
            },
        );
    }

    let mut out: Vec<UnifiedNotificationApp> = by_app_id.into_values().collect();
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.app_id.to_lowercase().cmp(&b.app_id.to_lowercase()))
    });
    out
}

pub fn app_icon_for(app_id: &str) -> Option<gio::Icon> {
    resolve_installed_desktop_info(app_id).and_then(|i| i.icon())
}

fn build_app_row(entry: UnifiedNotificationApp) -> Option<adw::ExpanderRow> {
    let child = if entry.child.is_empty() {
        ensure_gsettings_notification_child(&entry.desktop_id)?
    } else {
        entry.child.clone()
    };
    let settings = app_settings(&child)?;
    if settings.string("application-id").as_str() != entry.desktop_id {
        let _ = settings.set_string("application-id", &entry.desktop_id);
    }
    // Reconcile stale PermissionStore disagreement into GSettings on first bind only if
    // PermissionStore explicitly denied it.
    if settings.boolean("enable") != entry.enabled {
        let _ = settings.set_boolean("enable", entry.enabled);
    }

    let row = adw::ExpanderRow::builder().title(&entry.name).build();
    if let Some(icon) = app_icon_for(&entry.app_id) {
        let img = gtk::Image::from_gicon(&icon);
        img.set_pixel_size(24);
        row.add_prefix(&img);
    }

    let update_subtitle = {
        let row = row.clone();
        let settings = settings.clone();
        move || {
            let sub = if !settings.boolean("enable") {
                "通知しない"
            } else if settings.boolean("show-banners") {
                "バナーを出す"
            } else {
                "通知のみ (バナーなし)"
            };
            row.set_subtitle(sub);
        }
    };
    update_subtitle();
    let u1 = update_subtitle.clone();
    let desktop_id_mirror = entry.desktop_id.clone();
    settings.connect_changed(Some("enable"), move |s, _| {
        u1();
        let _ = ensure_gsettings_notification_child(&desktop_id_mirror);
        let _ = mirror_gsettings_enable_to_portal(&desktop_id_mirror, s.boolean("enable"));
    });
    let desktop_id_banners = entry.desktop_id.clone();
    settings.connect_changed(Some("show-banners"), move |_, _| {
        update_subtitle();
        let _ = ensure_gsettings_notification_child(&desktop_id_banners);
    });

    for &(key, title, subtitle) in APP_KEYS {
        let sub = adw::SwitchRow::builder().title(title).build();
        if let Some(sub_txt) = subtitle {
            sub.set_subtitle(sub_txt);
        }
        settings
            .bind(key, &sub, "active")
            .flags(gio::SettingsBindFlags::DEFAULT)
            .build();
        if key != "enable" {
            settings
                .bind("enable", &sub, "sensitive")
                .flags(gio::SettingsBindFlags::GET)
                .build();
        }
        if key != "enable" && key != "show-banners" {
            let desktop_id_child = entry.desktop_id.clone();
            settings.connect_changed(Some(key), move |_, _| {
                let _ = ensure_gsettings_notification_child(&desktop_id_child);
            });
        }
        row.add_row(&sub);
    }
    Some(row)
}

fn format_apps_group_description(global_banners: bool, count: usize) -> String {
    if !global_banners {
        if count > 0 {
            format!("{count} 件・おやすみモード中: バナー非表示・通知デーモンとリアルタイム同期")
        } else {
            "おやすみモード中: バナー非表示・通知デーモンとリアルタイム同期".to_string()
        }
    } else if count > 0 {
        format!("{count} 件・通知デーモンとリアルタイム同期")
    } else {
        "アプリが通知を出すと自動的にここへ追加されます".to_string()
    }
}

pub fn build_notifications_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page = adw::PreferencesPage::new();
    page.set_vexpand(true);

    let base_settings = helpers::try_settings(notif_common::BASE_SCHEMA);
    if let Some(base) = &base_settings {
        let global_group = adw::PreferencesGroup::builder().title("通知").build();
        for (key, title) in [
            ("show-banners", "通知を画面に出す"),
            ("show-in-lock-screen", "ロック画面にも出す"),
        ] {
            let row = adw::SwitchRow::builder().title(title).build();
            base.bind(key, &row, "active")
                .flags(gio::SettingsBindFlags::DEFAULT)
                .build();
            global_group.add(&row);
        }
        page.add(&global_group);
    }

    let apps_group = adw::PreferencesGroup::builder()
        .title("アプリごとの通知")
        .build();
    page.add(&apps_group);
    root.append(&page);

    let apps_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    let last_app_ids: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let last_app_count: Rc<Cell<usize>> = Rc::new(Cell::new(0));
    let rebuild_queued = Rc::new(Cell::new(false));

    let update_apps_description = {
        let apps_group = apps_group.clone();
        let base_settings = base_settings.clone();
        let last_app_count = Rc::clone(&last_app_count);
        move || {
            let global_banners = base_settings
                .as_ref()
                .map(|s| s.boolean("show-banners"))
                .unwrap_or(true);
            let desc = format_apps_group_description(global_banners, last_app_count.get());
            apps_group.set_description(Some(&desc));
        }
    };

    let rebuild = {
        let apps_group = apps_group.clone();
        let apps_rows = Rc::clone(&apps_rows);
        let last_app_ids = Rc::clone(&last_app_ids);
        let last_app_count = Rc::clone(&last_app_count);
        let update_apps_description = update_apps_description.clone();
        move |force: bool| {
            let apps = list_unified_notification_apps();
            let ids: Vec<String> = apps.iter().map(|a| a.app_id.clone()).collect();
            last_app_count.set(apps.len());
            update_apps_description();
            if !force && *last_app_ids.borrow() == ids && !apps_rows.borrow().is_empty() {
                return;
            }
            for old in apps_rows.borrow_mut().drain(..) {
                apps_group.remove(&old);
            }
            *last_app_ids.borrow_mut() = ids;
            if apps.is_empty() {
                let empty = adw::ActionRow::builder()
                    .title("通知を出したアプリがまだありません")
                    .subtitle("アプリが通知を出すと自動的にここへ追加されます")
                    .build();
                apps_group.add(&empty);
                apps_rows.borrow_mut().push(empty.upcast());
            } else {
                for app in apps {
                    if let Some(r) = build_app_row(app) {
                        apps_group.add(&r);
                        apps_rows.borrow_mut().push(r.upcast());
                    }
                }
            }
        }
    };

    let schedule_rebuild = {
        let rebuild = rebuild.clone();
        let queued = Rc::clone(&rebuild_queued);
        move || {
            if queued.replace(true) {
                return;
            }
            let r = rebuild.clone();
            let q = Rc::clone(&queued);
            glib::idle_add_local_once(move || {
                q.set(false);
                r(false);
            });
        }
    };

    reconcile_stale_portal_disables();
    rebuild(true);

    let base_holder: Rc<RefCell<Option<gio::Settings>>> = Rc::new(RefCell::new(None));
    if let Some(base) = base_settings {
        let sched = schedule_rebuild.clone();
        base.connect_changed(Some("application-children"), move |_, _| {
            sched();
        });
        let upd_desc = update_apps_description.clone();
        base.connect_changed(Some("show-banners"), move |_, _| {
            upd_desc();
        });
        *base_holder.borrow_mut() = Some(base);
    }

    let app_monitor = gio::AppInfoMonitor::get();
    let app_mon_sig = {
        let sched = schedule_rebuild.clone();
        app_monitor.connect_changed(move |_| sched())
    };

    let bus_sub: Rc<RefCell<Option<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(None));
    if let Some(bus) = session_bus() {
        let sched = schedule_rebuild.clone();
        let prev_portal = Rc::new(RefCell::new(lookup_notification_permissions()));
        let sub_id = bus.signal_subscribe(
            Some(notif_common::PERMISSION_STORE_BUS),
            Some(notif_common::PERMISSION_STORE_IFACE),
            Some("Changed"),
            Some(notif_common::PERMISSION_STORE_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_conn, _sender, _path, _iface, _signal, params| {
                let table = params.child_value(0).str().map(str::to_string);
                let id = params.child_value(1).str().map(str::to_string);
                if table.as_deref() != Some(notif_common::NOTIFICATIONS_TABLE)
                    || id.as_deref() != Some(notif_common::NOTIFICATIONS_ID)
                {
                    return;
                }
                if let Some(raw_map) = params.child_value(4).get::<HashMap<String, Vec<String>>>() {
                    let parsed: HashMap<String, bool> = raw_map
                        .into_iter()
                        .filter(|(app, _)| !app.is_empty())
                        .map(|(app, vals)| (app, vals.iter().any(|v| v == "yes")))
                        .collect();
                    let changed = diff_portal_permissions(&prev_portal.borrow(), &parsed);
                    *prev_portal.borrow_mut() = parsed;
                    if !changed.is_empty() {
                        sync_portal_notifications_to_gsettings(&changed);
                    }
                }
                sched();
            },
        );
        *bus_sub.borrow_mut() = Some((bus, sub_id));
    }

    let root_map_sched = schedule_rebuild.clone();
    root.connect_map(move |_| root_map_sched());

    let app_monitor_drop = app_monitor;
    let app_mon_sig_cell = RefCell::new(Some(app_mon_sig));
    root.connect_destroy(move |_| {
        let _ = base_holder.borrow_mut().take();
        if let Some((bus, id)) = bus_sub.borrow_mut().take() {
            bus.signal_unsubscribe(id);
        }
        if let Some(sig) = app_mon_sig_cell.borrow_mut().take() {
            app_monitor_drop.disconnect(sig);
        }
    });

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_handles_stale_portal_and_explicit_gsettings() {
        // Explicit GSettings OFF beats stale PermissionStore YES (e.g. Spotify).
        assert!(!reconcile_notification_enabled(
            Some((false, true)),
            Some(true)
        ));
        // Explicit PermissionStore NO disables even when GSettings is default ON.
        assert!(!reconcile_notification_enabled(
            Some((true, false)),
            Some(false)
        ));
        // Both ON -> ON.
        assert!(reconcile_notification_enabled(
            Some((true, true)),
            Some(true)
        ));
        // GSettings-only app with default ON -> ON.
        assert!(reconcile_notification_enabled(Some((true, false)), None));
        // PermissionStore-only app -> portal state.
        assert!(!reconcile_notification_enabled(None, Some(false)));
        assert!(reconcile_notification_enabled(None, Some(true)));
        assert!(reconcile_notification_enabled(None, None));
    }

    #[test]
    fn diff_portal_permissions_only_returns_changed_entries() {
        let mut prev = HashMap::new();
        prev.insert("com.spotify.Client".to_string(), true);
        prev.insert("com.discordapp.Discord".to_string(), true);

        let mut next = HashMap::new();
        next.insert("com.spotify.Client".to_string(), true);
        next.insert("com.discordapp.Discord".to_string(), false);
        next.insert("org.mozilla.thunderbird".to_string(), true);

        let diff = diff_portal_permissions(&prev, &next);
        assert_eq!(diff.len(), 2);
        assert_eq!(diff.get("com.discordapp.Discord"), Some(&false));
        assert_eq!(diff.get("org.mozilla.thunderbird"), Some(&true));
        assert!(!diff.contains_key("com.spotify.Client"));
    }
}
