//! Per-application notification policy enforcement and auto-registration for `ringo-shell-ui`.
//!
//! Synchronizes live with both:
//! - `org.gnome.desktop.notifications` / `org.gnome.desktop.notifications.application` (GSettings/dconf)
//! - `org.freedesktop.impl.portal.PermissionStore` (`notifications` / `notification`)

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gio::prelude::*;
use ringo_common::notifications as notif_common;
use ringo_ipc::NotificationItem;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationDecision {
    pub allow: bool,
    pub show_banner: bool,
    pub hide_details: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppNotificationFlags {
    pub enable: bool,
    pub show_banners: bool,
    pub show_in_lock_screen: bool,
    pub details_in_lock_screen: bool,
}

impl Default for AppNotificationFlags {
    fn default() -> Self {
        Self {
            enable: true,
            show_banners: true,
            show_in_lock_screen: false,
            details_in_lock_screen: false,
        }
    }
}

/// Pure policy evaluation helper (unit-tested independently of GSettings/D-Bus).
pub fn evaluate_policy(
    global_show_banners: bool,
    global_lock_screen: bool,
    locked: bool,
    app_flags: Option<AppNotificationFlags>,
    portal_allowed: Option<bool>,
) -> NotificationDecision {
    if let Some(flags) = app_flags {
        let effective_enable = flags.enable && portal_allowed.unwrap_or(true);
        if !effective_enable {
            return NotificationDecision {
                allow: false,
                show_banner: false,
                hide_details: false,
            };
        }
        if locked {
            let show_lock = global_lock_screen && flags.show_in_lock_screen;
            return NotificationDecision {
                allow: true,
                show_banner: show_lock && global_show_banners && flags.show_banners,
                hide_details: !flags.details_in_lock_screen,
            };
        }
        NotificationDecision {
            allow: true,
            show_banner: global_show_banners && flags.show_banners,
            hide_details: false,
        }
    } else {
        if portal_allowed == Some(false) {
            return NotificationDecision {
                allow: false,
                show_banner: false,
                hide_details: false,
            };
        }
        NotificationDecision {
            allow: true,
            show_banner: global_show_banners && (!locked || global_lock_screen),
            hide_details: locked,
        }
    }
}

#[derive(Default)]
struct AppIndex {
    /// Lowercase app_id (without `.desktop`) -> canonical `<app_id>.desktop`.
    by_stem: HashMap<String, String>,
    /// Lowercase display name / Name -> canonical `<app_id>.desktop`.
    by_name: HashMap<String, String>,
    /// Lowercase StartupWMClass -> canonical `<app_id>.desktop`.
    by_wm_class: HashMap<String, String>,
}

impl AppIndex {
    fn scan() -> Self {
        let mut idx = Self::default();
        for info in gio::AppInfo::all() {
            let Some(desktop) = info.downcast_ref::<gio::DesktopAppInfo>() else {
                continue;
            };
            let Some(id) = desktop.id() else {
                continue;
            };
            let desktop_id = id.to_string();
            let stem = notif_common::normalize_app_id(&desktop_id).to_ascii_lowercase();
            if !stem.is_empty() {
                idx.by_stem.entry(stem).or_insert_with(|| desktop_id.clone());
            }
            let display = desktop.display_name().trim().to_ascii_lowercase();
            if !display.is_empty() {
                idx.by_name
                    .entry(display)
                    .or_insert_with(|| desktop_id.clone());
            }
            let name = desktop.name().trim().to_ascii_lowercase();
            if !name.is_empty() {
                idx.by_name.entry(name).or_insert_with(|| desktop_id.clone());
            }
            if let Some(wm) = desktop.startup_wm_class() {
                let wm_l = wm.trim().to_ascii_lowercase();
                if !wm_l.is_empty() {
                    idx.by_wm_class
                        .entry(wm_l)
                        .or_insert_with(|| desktop_id.clone());
                }
            }
        }
        idx
    }

    fn resolve(&self, item: &NotificationItem) -> Option<String> {
        if let Some(entry) = item.desktop_entry.as_deref() {
            if let Some(found) = self.match_token(entry) {
                return Some(found);
            }
        }
        if !item.app_icon.trim().is_empty() {
            if let Some(found) = self.match_token(&item.app_icon) {
                return Some(found);
            }
        }
        if !item.app_name.trim().is_empty() {
            if let Some(found) = self.match_token(&item.app_name) {
                return Some(found);
            }
        }
        None
    }

    fn match_token(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let candidate_desktop = notif_common::desktop_id_for_app_id(trimmed);
        if gio::DesktopAppInfo::new(&candidate_desktop).is_some() {
            return Some(candidate_desktop);
        }
        let stem = notif_common::normalize_app_id(trimmed).to_ascii_lowercase();
        if let Some(found) = self.by_stem.get(&stem) {
            return Some(found.clone());
        }
        if let Some(found) = self.by_wm_class.get(&stem) {
            return Some(found.clone());
        }
        if let Some(found) = self.by_name.get(&trimmed.to_ascii_lowercase()) {
            return Some(found.clone());
        }
        None
    }
}

fn lookup_schema(schema_id: &str) -> Option<gio::SettingsSchema> {
    gio::SettingsSchemaSource::default().and_then(|s| s.lookup(schema_id, true))
}

fn try_settings(schema_id: &str) -> Option<gio::Settings> {
    let schema = lookup_schema(schema_id)?;
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

fn try_settings_with_path(schema_id: &str, path: &str) -> Option<gio::Settings> {
    let schema = lookup_schema(schema_id)?;
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        Some(path),
    ))
}

fn query_portal_notification_perms(bus: &gio::DBusConnection) -> HashMap<String, bool> {
    let Ok(res) = bus.call_sync(
        Some(notif_common::PERMISSION_STORE_BUS),
        notif_common::PERMISSION_STORE_PATH,
        notif_common::PERMISSION_STORE_IFACE,
        "Lookup",
        Some(&(notif_common::NOTIFICATIONS_TABLE, notif_common::NOTIFICATIONS_ID).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1000,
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

pub struct NotificationPolicyEngine {
    app_index: Rc<RefCell<AppIndex>>,
    portal_perms: Rc<RefCell<HashMap<String, bool>>>,
    _app_monitor: gio::AppInfoMonitor,
    _bus: Option<gio::DBusConnection>,
    _sub_id: Option<gio::SignalSubscriptionId>,
}

impl NotificationPolicyEngine {
    pub fn new() -> Self {
        let app_index = Rc::new(RefCell::new(AppIndex::scan()));
        let app_monitor = gio::AppInfoMonitor::get();
        {
            let idx_cb = Rc::clone(&app_index);
            app_monitor.connect_changed(move |_| {
                *idx_cb.borrow_mut() = AppIndex::scan();
            });
        }

        let portal_perms = Rc::new(RefCell::new(HashMap::new()));
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok();
        let mut sub_id = None;
        if let Some(ref conn) = bus {
            *portal_perms.borrow_mut() = query_portal_notification_perms(conn);
            let perms_cb = Rc::clone(&portal_perms);
            sub_id = Some(conn.signal_subscribe(
                Some(notif_common::PERMISSION_STORE_BUS),
                Some(notif_common::PERMISSION_STORE_IFACE),
                Some("Changed"),
                Some(notif_common::PERMISSION_STORE_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                move |_conn, _sender, _path, _iface, _signal, params| {
                    let table = params.child_value(0).str().map(str::to_string);
                    let id = params.child_value(1).str().map(str::to_string);
                    let deleted = params.child_value(2).get::<bool>().unwrap_or(false);
                    if table.as_deref() != Some(notif_common::NOTIFICATIONS_TABLE)
                        || id.as_deref() != Some(notif_common::NOTIFICATIONS_ID)
                    {
                        return;
                    }
                    if deleted {
                        perms_cb.borrow_mut().clear();
                        return;
                    }
                    if let Some(map) = params.child_value(4).get::<HashMap<String, Vec<String>>>() {
                        let next: HashMap<String, bool> = map
                            .into_iter()
                            .filter(|(app, _)| !app.is_empty())
                            .map(|(app, vals)| (app, vals.iter().any(|v| v == "yes")))
                            .collect();
                        *perms_cb.borrow_mut() = next;
                    }
                },
            ));
        }

        Self {
            app_index,
            portal_perms,
            _app_monitor: app_monitor,
            _bus: bus,
            _sub_id: sub_id,
        }
    }

    fn ensure_app_registered(&self, base: &gio::Settings, desktop_id: &str) -> String {
        let child = notif_common::child_id_for_desktop_id(desktop_id);
        if child.is_empty() {
            return child;
        }
        let path = notif_common::app_settings_path(&child);
        if let Some(app_s) = try_settings_with_path(notif_common::APP_SCHEMA, &path) {
            if app_s.string("application-id").as_str() != desktop_id {
                let _ = app_s.set_string("application-id", desktop_id);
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
        child
    }

    pub fn evaluate_and_record(
        &self,
        item: &NotificationItem,
        locked: bool,
    ) -> NotificationDecision {
        let base = try_settings(notif_common::BASE_SCHEMA);
        let global_banners = base
            .as_ref()
            .map(|s| s.boolean("show-banners"))
            .unwrap_or(true);
        let global_lock = base
            .as_ref()
            .map(|s| s.boolean("show-in-lock-screen"))
            .unwrap_or(false);

        let desktop_id = self.app_index.borrow().resolve(item);
        let portal_key = desktop_id
            .as_deref()
            .map(notif_common::normalize_app_id)
            .or_else(|| {
                item.desktop_entry
                    .as_deref()
                    .map(notif_common::normalize_app_id)
                    .filter(|s| !s.is_empty())
            });
        let portal_allowed = portal_key
            .as_deref()
            .and_then(|k| self.portal_perms.borrow().get(k).copied());

        let app_flags = match (base.as_ref(), desktop_id.as_deref()) {
            (Some(base_s), Some(did)) => {
                let child = self.ensure_app_registered(base_s, did);
                if child.is_empty() {
                    None
                } else {
                    let path = notif_common::app_settings_path(&child);
                    try_settings_with_path(notif_common::APP_SCHEMA, &path).map(|s| {
                        AppNotificationFlags {
                            enable: s.boolean("enable"),
                            show_banners: s.boolean("show-banners"),
                            show_in_lock_screen: s.boolean("show-in-lock-screen"),
                            details_in_lock_screen: s.boolean("details-in-lock-screen"),
                        }
                    })
                }
            }
            _ => None,
        };

        evaluate_policy(global_banners, global_lock, locked, app_flags, portal_allowed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_policy_blocks_disabled_app_or_denied_portal() {
        let enabled = AppNotificationFlags::default();
        let disabled = AppNotificationFlags {
            enable: false,
            ..Default::default()
        };

        // Disabled via GSettings (even when PermissionStore still says yes) -> blocked.
        let d = evaluate_policy(true, false, false, Some(disabled), Some(true));
        assert!(!d.allow);
        assert!(!d.show_banner);

        // Disabled via PermissionStore -> blocked.
        let d = evaluate_policy(true, false, false, Some(enabled), Some(false));
        assert!(!d.allow);

        // Allowed, banner disabled for app -> history only, no banner.
        let no_banner = AppNotificationFlags {
            show_banners: false,
            ..Default::default()
        };
        let d = evaluate_policy(true, false, false, Some(no_banner), Some(true));
        assert!(d.allow);
        assert!(!d.show_banner);

        // Global DND suppresses banners while still storing history.
        let d = evaluate_policy(false, false, false, Some(enabled), Some(true));
        assert!(d.allow);
        assert!(!d.show_banner);

        // Lock screen respects show-in-lock-screen and details-in-lock-screen.
        let lock_allowed = AppNotificationFlags {
            show_in_lock_screen: true,
            details_in_lock_screen: false,
            ..Default::default()
        };
        let d = evaluate_policy(true, true, true, Some(lock_allowed), None);
        assert!(d.allow);
        assert!(d.show_banner);
        assert!(d.hide_details);
    }
}
