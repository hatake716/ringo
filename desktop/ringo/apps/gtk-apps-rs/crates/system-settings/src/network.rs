//! Network and Wi-Fi pages via NetworkManager D-Bus (`org.freedesktop.NetworkManager`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::process::Command;
use std::rc::Rc;

use adw::prelude::*;

use crate::helpers;

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const WIRED: &str = "org.freedesktop.NetworkManager.Device.Wired";
const AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const IP4: &str = "org.freedesktop.NetworkManager.IP4Config";
const NM_SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const NM_SETTINGS_IFACE: &str = "org.freedesktop.NetworkManager.Settings";
const NM_CONN_IFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const NM_ACTIVE_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const PROPS: &str = "org.freedesktop.DBus.Properties";

const TYPE_ETHERNET: u32 = 1;
const TYPE_WIFI: u32 = 2;

fn state_name(state: u32) -> &'static str {
    match state {
        10 => "管理外",
        20 => "利用不可",
        30 => "切断",
        40 => "準備中",
        50 => "設定中",
        60 => "認証待ち",
        70 => "IP 設定中",
        80 => "IP 確認中",
        90 => "副次処理",
        100 => "接続済み",
        110 => "切断処理中",
        120 => "失敗",
        _ => "不明",
    }
}

fn system_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok()
}

fn get_prop(path: &str, iface: &str, name: &str) -> Option<glib::Variant> {
    let bus = system_bus()?;
    let res = bus
        .call_sync(
            Some(NM),
            path,
            PROPS,
            "Get",
            Some(&(iface, name).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    res.get::<(glib::Variant,)>().map(|(v,)| v)
}

fn set_prop(path: &str, iface: &str, name: &str, value: glib::Variant) -> Option<String> {
    let Some(bus) = system_bus() else {
        return Some("システムバスに接続できない".to_string());
    };
    if let Err(err) = bus.call_sync(
        Some(NM),
        path,
        PROPS,
        "Set",
        Some(&(iface, name, value).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) {
        let msg = err.message();
        if msg.to_lowercase().contains("not authorized") || msg.contains("AuthorizationRequired") {
            Some("変更するには管理者の許可が要る".to_string())
        } else {
            Some(helpers::dbus_short_error(&err))
        }
    } else {
        None
    }
}

fn devices() -> Vec<String> {
    let Some(bus) = system_bus() else {
        return Vec::new();
    };
    let Ok(res) = bus.call_sync(
        Some(NM),
        NM_PATH,
        NM,
        "GetDevices",
        None,
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) else {
        return Vec::new();
    };
    res.get::<(Vec<glib::variant::ObjectPath>,)>()
        .map(|(v,)| v.into_iter().map(|p| p.to_string()).collect())
        .unwrap_or_default()
}

fn devices_of_type(kind: u32) -> Vec<String> {
    devices()
        .into_iter()
        .filter(|p| {
            get_prop(p, DEVICE, "DeviceType")
                .and_then(|v| v.get::<u32>())
                == Some(kind)
        })
        .collect()
}

fn ip4_of(path: &str) -> (Option<String>, Option<String>) {
    let Some(cfg) = get_prop(path, DEVICE, "Ip4Config")
        .and_then(|v| v.get::<glib::variant::ObjectPath>())
    else {
        return (None, None);
    };
    let cfg_str = cfg.as_str();
    if cfg_str.is_empty() || cfg_str == "/" {
        return (None, None);
    }
    let gateway = get_prop(cfg_str, IP4, "Gateway")
        .and_then(|v| v.get::<String>())
        .filter(|s| !s.is_empty());
    let addr_data = get_prop(cfg_str, IP4, "AddressData")
        .and_then(|v| v.get::<Vec<HashMap<String, glib::Variant>>>())
        .unwrap_or_default();
    let Some(first) = addr_data.first() else {
        return (None, gateway);
    };
    let addr = first
        .get("address")
        .and_then(|v| v.get::<String>())
        .unwrap_or_default();
    let prefix = first
        .get("prefix")
        .and_then(|v| v.get::<u32>())
        .unwrap_or(0);
    if addr.is_empty() {
        (None, gateway)
    } else {
        (Some(format!("{addr}/{prefix}")), gateway)
    }
}

fn build_network_base<F>(make_page: F) -> gtk::Box
where
    F: Fn(&gtk::Box, &Rc<dyn Fn()>) -> adw::PreferencesPage + 'static,
{
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page_holder: Rc<RefCell<Option<adw::PreferencesPage>>> = Rc::new(RefCell::new(None));
    let rebuild_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let make_fn = Rc::new(make_page);
    let rebuild_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));

    let rebuild: Rc<dyn Fn()> = {
        let root = root.clone();
        let page_holder = Rc::clone(&page_holder);
        let rebuild_id = Rc::clone(&rebuild_id);
        let make_fn = Rc::clone(&make_fn);
        let rebuild_slot = Rc::clone(&rebuild_slot);
        Rc::new(move || {
            *rebuild_id.borrow_mut() = None;
            if let Some(old) = page_holder.borrow_mut().take() {
                root.remove(&old);
            }
            let trigger: Rc<dyn Fn()> = {
                let slot = Rc::clone(&rebuild_slot);
                Rc::new(move || {
                    if let Some(cb) = slot.borrow().as_ref().cloned() {
                        cb();
                    }
                })
            };
            let new_page = make_fn(&root, &trigger);
            root.append(&new_page);
            *page_holder.borrow_mut() = Some(new_page);
        })
    };
    *rebuild_slot.borrow_mut() = Some(Rc::clone(&rebuild));

    rebuild();

    let sub_id: Rc<RefCell<Option<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(None));
    if let Some(bus) = system_bus() {
        let rebuild_cb = Rc::clone(&rebuild);
        let rebuild_id_cb = Rc::clone(&rebuild_id);
        let id = bus.signal_subscribe(
            Some(NM),
            Some(PROPS),
            Some("PropertiesChanged"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| {
                if rebuild_id_cb.borrow().is_some() {
                    return;
                }
                let r = Rc::clone(&rebuild_cb);
                let src = glib::timeout_add_local_once(
                    std::time::Duration::from_millis(400),
                    move || r(),
                );
                *rebuild_id_cb.borrow_mut() = Some(src);
            },
        );
        *sub_id.borrow_mut() = Some((bus, id));
    }

    root.connect_unrealize(move |_| {
        if let Some((bus, id)) = sub_id.borrow_mut().take() {
            bus.signal_unsubscribe(id);
        }
    });

    root
}

fn wired_group(path: &str) -> adw::PreferencesGroup {
    let name = get_prop(path, DEVICE, "Interface")
        .and_then(|v| v.get::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "有線".to_string());
    let state = get_prop(path, DEVICE, "State")
        .and_then(|v| v.get::<u32>())
        .unwrap_or(0);

    let group = adw::PreferencesGroup::builder()
        .title("有線接続")
        .description(&name)
        .build();

    let status_row = adw::ActionRow::builder().title("状態").build();
    status_row.add_suffix(&helpers::dim_value_label(state_name(state), false, false, None));
    group.add(&status_row);

    let (address, gateway) = ip4_of(path);
    for (title, val) in [("IP アドレス", address), ("ルーター", gateway)] {
        if let Some(v) = val {
            let row = adw::ActionRow::builder().title(title).build();
            row.add_suffix(&helpers::dim_value_label(&v, true, false, None));
            group.add(&row);
        }
    }

    if let Some(speed) = get_prop(path, WIRED, "Speed")
        .and_then(|v| v.get::<u32>())
        .filter(|&s| s > 0)
    {
        let row = adw::ActionRow::builder().title("リンク速度").build();
        row.add_suffix(&helpers::dim_value_label(
            &format!("{speed} Mbps"),
            false,
            false,
            None,
        ));
        group.add(&row);
    }
    group
}

fn active_connections_by_uuid() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(paths) =
        get_prop(NM_PATH, NM, "ActiveConnections").and_then(|v| v.get::<Vec<glib::variant::ObjectPath>>())
    else {
        return map;
    };
    for p in paths {
        let p_str = p.to_string();
        if let Some(uuid) = get_prop(&p_str, NM_ACTIVE_IFACE, "Uuid").and_then(|v| v.get::<String>())
        {
            map.insert(uuid, p_str);
        }
    }
    map
}

fn saved_connections_group(root: &gtk::Box) -> Option<adw::PreferencesGroup> {
    let bus = system_bus()?;
    let res = bus
        .call_sync(
            Some(NM),
            NM_SETTINGS_PATH,
            NM_SETTINGS_IFACE,
            "ListConnections",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let (conn_paths,) = res.get::<(Vec<glib::variant::ObjectPath>,)>()?;
    let active_map = active_connections_by_uuid();

    let mut rows: Vec<(String, String, String, String, Option<String>)> = Vec::new();
    for conn_obj in conn_paths {
        let conn_path = conn_obj.to_string();
        let Ok(settings_res) = bus.call_sync(
            Some(NM),
            &conn_path,
            NM_CONN_IFACE,
            "GetSettings",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        ) else {
            continue;
        };
        let Some((settings,)) =
            settings_res.get::<(HashMap<String, HashMap<String, glib::Variant>>,)>()
        else {
            continue;
        };
        let Some(conn_sec) = settings.get("connection") else {
            continue;
        };
        let ctype = conn_sec
            .get("type")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        if !matches!(ctype.as_str(), "vpn" | "wireguard" | "802-3-ethernet") {
            continue;
        }
        let id = conn_sec
            .get("id")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        let uuid = conn_sec
            .get("uuid")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        if id.is_empty() || uuid.is_empty() {
            continue;
        }
        let active_path = active_map.get(&uuid).cloned();
        rows.push((id, ctype, conn_path, uuid, active_path));
    }
    if rows.is_empty() {
        return None;
    }
    rows.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.to_lowercase().cmp(&b.0.to_lowercase())));

    let group = adw::PreferencesGroup::builder()
        .title("保存済み接続・VPN")
        .description("VPN や有線プロファイルの接続を切り替える")
        .build();
    for (id, ctype, conn_path, _uuid, active_path) in rows {
        let subtitle = match ctype.as_str() {
            "vpn" => "VPN",
            "wireguard" => "WireGuard",
            _ => "有線",
        };
        let row = adw::SwitchRow::builder()
            .title(&id)
            .subtitle(subtitle)
            .build();
        row.set_active(active_path.is_some());
        let root_err = root.clone();
        let act_path = active_path.clone();
        row.connect_active_notify(move |sw| {
            let Some(bus) = system_bus() else {
                helpers::show_error_for(&root_err, "切り替えられなかった", "システムバスに接続できない");
                return;
            };
            if sw.is_active() {
                let (Ok(c_obj), Ok(root_obj)) = (
                    glib::variant::ObjectPath::try_from(conn_path.as_str()),
                    glib::variant::ObjectPath::try_from("/"),
                ) else {
                    return;
                };
                if let Err(err) = bus.call_sync(
                    Some(NM),
                    NM_PATH,
                    NM,
                    "ActivateConnection",
                    Some(&(c_obj, root_obj.clone(), root_obj).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    8000,
                    gio::Cancellable::NONE,
                ) {
                    helpers::show_error_for(
                        &root_err,
                        "接続できなかった",
                        &helpers::dbus_short_error(&err),
                    );
                }
            } else if let Some(ref a_path) = act_path {
                if let Ok(a_obj) = glib::variant::ObjectPath::try_from(a_path.as_str()) {
                    if let Err(err) = bus.call_sync(
                        Some(NM),
                        NM_PATH,
                        NM,
                        "DeactivateConnection",
                        Some(&(a_obj,).to_variant()),
                        None,
                        gio::DBusCallFlags::NONE,
                        8000,
                        gio::Cancellable::NONE,
                    ) {
                        helpers::show_error_for(
                            &root_err,
                            "切断できなかった",
                            &helpers::dbus_short_error(&err),
                        );
                    }
                }
            }
        });
        group.add(&row);
    }
    Some(group)
}

fn proxy_host_port_rows(
    group: &adw::PreferencesGroup,
    schema_id: &str,
    label: &str,
) -> Option<(adw::EntryRow, adw::SpinRow)> {
    let settings = helpers::try_settings(schema_id)?;
    let host_row = adw::EntryRow::builder()
        .title(&format!("{label} ホスト"))
        .build();
    host_row.set_text(&settings.string("host"));
    let s_h = settings.clone();
    host_row.connect_changed(move |r| {
        let _ = s_h.set_string("host", &r.text());
    });
    group.add(&host_row);

    let adj = gtk::Adjustment::new(settings.int("port") as f64, 0.0, 65535.0, 1.0, 100.0, 0.0);
    let port_row = adw::SpinRow::builder()
        .title(&format!("{label} ポート"))
        .adjustment(&adj)
        .digits(0)
        .build();
    let s_p = settings;
    port_row.connect_value_notify(move |r| {
        let _ = s_p.set_int("port", r.value().round() as i32);
    });
    group.add(&port_row);
    Some((host_row, port_row))
}

fn proxy_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings("org.gnome.system.proxy")?;
    let group = adw::PreferencesGroup::builder()
        .title("プロキシ")
        .description("システム全体のプロキシ設定")
        .build();

    const MODES: &[(&str, &str)] = &[
        ("none", "オフ"),
        ("manual", "手動"),
        ("auto", "自動 (PAC)"),
    ];
    let mode_labels: Vec<&str> = MODES.iter().map(|(_, l)| *l).collect();
    let mode_row = adw::ComboRow::builder().title("モード").build();
    mode_row.set_model(Some(&gtk::StringList::new(&mode_labels)));
    let cur_mode = settings.string("mode");
    let cur_idx = MODES
        .iter()
        .position(|(k, _)| *k == cur_mode.as_str())
        .unwrap_or(0);
    mode_row.set_selected(cur_idx as u32);
    group.add(&mode_row);

    let pac_row = adw::EntryRow::builder().title("自動設定 URL (PAC)").build();
    pac_row.set_text(&settings.string("autoconfig-url"));
    let s_pac = settings.clone();
    pac_row.connect_changed(move |r| {
        let _ = s_pac.set_string("autoconfig-url", &r.text());
    });
    group.add(&pac_row);

    let mut manual_widgets: Vec<gtk::Widget> = Vec::new();
    for (schema, label) in [
        ("org.gnome.system.proxy.http", "HTTP"),
        ("org.gnome.system.proxy.https", "HTTPS"),
        ("org.gnome.system.proxy.socks", "SOCKS"),
    ] {
        if let Some((h, p)) = proxy_host_port_rows(&group, schema, label) {
            manual_widgets.push(h.upcast());
            manual_widgets.push(p.upcast());
        }
    }

    let apply_vis = {
        let pac_row = pac_row.clone();
        let manual_widgets = manual_widgets.clone();
        move |mode_key: &str| {
            pac_row.set_visible(mode_key == "auto");
            let show_manual = mode_key == "manual";
            for w in &manual_widgets {
                w.set_visible(show_manual);
            }
        }
    };
    apply_vis(cur_mode.as_str());

    let s_m = settings;
    mode_row.connect_selected_notify(move |r| {
        if let Some(&(key, _)) = MODES.get(r.selected() as usize) {
            let _ = s_m.set_string("mode", key);
            apply_vis(key);
        }
    });

    Some(group)
}

pub fn build_network_page() -> gtk::Box {
    build_network_base(|root, _refresh| {
        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let wired: Vec<String> = devices_of_type(TYPE_ETHERNET)
            .into_iter()
            .filter(|p| {
                get_prop(p, DEVICE, "Managed")
                    .and_then(|v| v.get::<bool>())
                    .unwrap_or(false)
            })
            .collect();

        if wired.is_empty() {
            page.add(&helpers::status_group("有線の口が見つからない", None));
        } else {
            for path in wired {
                page.add(&wired_group(&path));
            }
        }
        if let Some(saved) = saved_connections_group(root) {
            page.add(&saved);
        }
        if let Some(proxy) = proxy_group() {
            page.add(&proxy);
        }
        page
    })
}

const AP_FLAG_PRIVACY: u32 = 0x1;
const AP_SEC_KEY_MGMT_PSK: u32 = 0x100;
const AP_SEC_KEY_MGMT_802_1X: u32 = 0x200;
const AP_SEC_KEY_MGMT_SAE: u32 = 0x400;

#[derive(Debug, Clone)]
struct WifiApEntry {
    ssid: String,
    ap_path: String,
    strength: u8,
    flags: u32,
    wpa_flags: u32,
    rsn_flags: u32,
    freq_mhz: u32,
    is_active: bool,
}

#[derive(Debug, Clone)]
struct SavedWifiProfile {
    conn_path: String,
    ssid: String,
    active_path: Option<String>,
}

fn strength_icon(strength: u8) -> &'static str {
    if strength >= 75 {
        "network-wireless-signal-excellent-symbolic"
    } else if strength >= 50 {
        "network-wireless-signal-good-symbolic"
    } else if strength >= 25 {
        "network-wireless-signal-ok-symbolic"
    } else {
        "network-wireless-signal-weak-symbolic"
    }
}

/// Determines NetworkManager `802-11-wireless-security.key-mgmt` for a discovered AP.
/// Returns `None` for open networks.
pub fn wifi_key_mgmt(flags: u32, wpa_flags: u32, rsn_flags: u32) -> Option<&'static str> {
    let has_sae = (rsn_flags & AP_SEC_KEY_MGMT_SAE) != 0;
    let has_psk = ((wpa_flags | rsn_flags) & AP_SEC_KEY_MGMT_PSK) != 0;
    let has_eap = ((wpa_flags | rsn_flags) & AP_SEC_KEY_MGMT_802_1X) != 0;
    if has_sae && !has_psk {
        Some("sae")
    } else if has_psk {
        Some("wpa-psk")
    } else if has_eap {
        Some("wpa-eap")
    } else if wpa_flags != 0 || rsn_flags != 0 {
        Some("wpa-psk")
    } else if (flags & AP_FLAG_PRIVACY) != 0 {
        Some("none")
    } else {
        None
    }
}

pub fn wifi_security_label(flags: u32, wpa_flags: u32, rsn_flags: u32) -> &'static str {
    let has_sae = (rsn_flags & AP_SEC_KEY_MGMT_SAE) != 0;
    let has_psk = ((wpa_flags | rsn_flags) & AP_SEC_KEY_MGMT_PSK) != 0;
    let has_eap = ((wpa_flags | rsn_flags) & AP_SEC_KEY_MGMT_802_1X) != 0;
    if has_sae && has_psk {
        "WPA2/WPA3"
    } else if has_sae {
        "WPA3"
    } else if has_eap {
        "WPA Enterprise"
    } else if rsn_flags != 0 {
        "WPA2"
    } else if wpa_flags != 0 {
        "WPA"
    } else if (flags & AP_FLAG_PRIVACY) != 0 {
        "WEP"
    } else {
        "オープン"
    }
}

pub fn format_freq_band(freq_mhz: u32) -> Option<&'static str> {
    match freq_mhz {
        2400..=2500 => Some("2.4 GHz"),
        5000..=5900 => Some("5 GHz"),
        5925..=7125 => Some("6 GHz"),
        _ => None,
    }
}

/// Reads `/sys/class/rfkill` for any WLAN rfkill switch: `(soft_blocked, hard_blocked)`.
fn wifi_rfkill_status() -> (bool, bool) {
    let mut soft = false;
    let mut hard = false;
    let Ok(entries) = fs::read_dir("/sys/class/rfkill") else {
        return (false, false);
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        if kind.trim() != "wlan" {
            continue;
        }
        if fs::read_to_string(p.join("soft"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false)
        {
            soft = true;
        }
        if fs::read_to_string(p.join("hard"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false)
        {
            hard = true;
        }
    }
    (soft, hard)
}

fn is_sp_wifi_disabled_desktop_net() -> bool {
    let Ok(raw) = fs::read_to_string("/etc/ringo/sp-mode-active.json") else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.pointer("/features/wifiDisabledDesktopNet")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        && val
            .pointer("/settings/wifiDisabledDesktopNet/disableWpaSupplicant")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
}

fn build_wifi_connection_settings(
    ssid: &str,
    key_mgmt: Option<&str>,
    password: &str,
    hidden: bool,
) -> HashMap<String, HashMap<String, glib::Variant>> {
    let mut dict: HashMap<String, HashMap<String, glib::Variant>> = HashMap::new();

    let mut s_con = HashMap::new();
    s_con.insert("id".to_string(), ssid.to_variant());
    s_con.insert("type".to_string(), "802-11-wireless".to_variant());
    s_con.insert("uuid".to_string(), glib::uuid_string_random().as_str().to_variant());
    dict.insert("connection".to_string(), s_con);

    let mut s_wifi = HashMap::new();
    s_wifi.insert("ssid".to_string(), ssid.as_bytes().to_vec().to_variant());
    s_wifi.insert("mode".to_string(), "infrastructure".to_variant());
    if hidden {
        s_wifi.insert("hidden".to_string(), true.to_variant());
    }
    dict.insert("802-11-wireless".to_string(), s_wifi);

    if let Some(km) = key_mgmt {
        let mut s_sec = HashMap::new();
        s_sec.insert("key-mgmt".to_string(), km.to_variant());
        if km == "none" {
            s_sec.insert("wep-key0".to_string(), password.to_variant());
            s_sec.insert("wep-key-type".to_string(), (1u32).to_variant());
        } else if !password.is_empty() {
            s_sec.insert("psk".to_string(), password.to_variant());
        }
        dict.insert("802-11-wireless-security".to_string(), s_sec);
    }

    dict
}

fn list_saved_wifi_profiles() -> Vec<SavedWifiProfile> {
    let Some(bus) = system_bus() else {
        return Vec::new();
    };
    let Ok(res) = bus.call_sync(
        Some(NM),
        NM_SETTINGS_PATH,
        NM_SETTINGS_IFACE,
        "ListConnections",
        None,
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) else {
        return Vec::new();
    };
    let Some((conn_paths,)) = res.get::<(Vec<glib::variant::ObjectPath>,)>() else {
        return Vec::new();
    };
    let active_map = active_connections_by_uuid();
    let mut out = Vec::new();
    for conn_obj in conn_paths {
        let conn_path = conn_obj.to_string();
        let Ok(settings_res) = bus.call_sync(
            Some(NM),
            &conn_path,
            NM_CONN_IFACE,
            "GetSettings",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        ) else {
            continue;
        };
        let Some((settings,)) =
            settings_res.get::<(HashMap<String, HashMap<String, glib::Variant>>,)>()
        else {
            continue;
        };
        let Some(wifi_sec) = settings.get("802-11-wireless") else {
            continue;
        };
        if wifi_sec.get("mode").and_then(|v| v.get::<String>()).as_deref() == Some("ap") {
            continue;
        }
        let Some(conn_sec) = settings.get("connection") else {
            continue;
        };
        let uuid = conn_sec
            .get("uuid")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        let id_fallback = conn_sec
            .get("id")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        let ssid = wifi_sec
            .get("ssid")
            .and_then(|v| v.get::<Vec<u8>>())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or(id_fallback);
        if ssid.is_empty() {
            continue;
        }
        let active_path = active_map.get(&uuid).cloned();
        out.push(SavedWifiProfile {
            conn_path,
            ssid,
            active_path,
        });
    }
    out.sort_by(|a, b| {
        b.active_path
            .is_some()
            .cmp(&a.active_path.is_some())
            .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
    });
    out
}

fn request_wifi_scan_async(dev_path: &str, refresh: Option<Rc<dyn Fn()>>) {
    let Some(bus) = system_bus() else {
        return;
    };
    let opts: HashMap<String, glib::Variant> = HashMap::new();
    bus.call(
        Some(NM),
        dev_path,
        WIRELESS,
        "RequestScan",
        Some(&(opts,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        gio::Cancellable::NONE,
        move |_| {
            if let Some(cb) = refresh {
                glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
                    cb();
                });
            }
        },
    );
}

fn activate_saved_wifi_async(
    root: gtk::Box,
    refresh: Rc<dyn Fn()>,
    conn_path: String,
    dev_path: String,
    ap_path: String,
) {
    let Some(bus) = system_bus() else {
        helpers::show_error_for(&root, "Wi-Fi に接続できなかった", "システムバスに接続できない");
        return;
    };
    let (Ok(c_obj), Ok(d_obj), Ok(ap_obj)) = (
        glib::variant::ObjectPath::try_from(conn_path.as_str()),
        glib::variant::ObjectPath::try_from(dev_path.as_str()),
        glib::variant::ObjectPath::try_from(ap_path.as_str()),
    ) else {
        return;
    };
    bus.call(
        Some(NM),
        NM_PATH,
        NM,
        "ActivateConnection",
        Some(&(c_obj, d_obj, ap_obj).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        20_000,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(_) => {
                let r = Rc::clone(&refresh);
                glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || r());
            }
            Err(err) => {
                helpers::show_error_for(
                    &root,
                    "Wi-Fi に接続できなかった",
                    &helpers::dbus_short_error(&err),
                );
            }
        },
    );
}

fn add_and_activate_wifi_async(
    root: gtk::Box,
    refresh: Rc<dyn Fn()>,
    dev_path: String,
    ap_path: String,
    ssid: String,
    key_mgmt: Option<&'static str>,
    password: String,
    hidden: bool,
) {
    let Some(bus) = system_bus() else {
        helpers::show_error_for(&root, "Wi-Fi に接続できなかった", "システムバスに接続できない");
        return;
    };
    let (Ok(d_obj), Ok(ap_obj)) = (
        glib::variant::ObjectPath::try_from(dev_path.as_str()),
        glib::variant::ObjectPath::try_from(ap_path.as_str()),
    ) else {
        return;
    };
    let conn = build_wifi_connection_settings(&ssid, key_mgmt, &password, hidden);
    bus.call(
        Some(NM),
        NM_PATH,
        NM,
        "AddAndActivateConnection",
        Some(&(conn, d_obj, ap_obj).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        25_000,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(_) => {
                let r = Rc::clone(&refresh);
                glib::timeout_add_local_once(std::time::Duration::from_millis(1000), move || r());
            }
            Err(err) => {
                helpers::show_error_for(
                    &root,
                    &format!("「{ssid}」に接続できなかった"),
                    &helpers::dbus_short_error(&err),
                );
            }
        },
    );
}

fn deactivate_active_connection_async(
    root: gtk::Box,
    refresh: Rc<dyn Fn()>,
    active_conn_path: String,
) {
    let Some(bus) = system_bus() else {
        helpers::show_error_for(&root, "切断できなかった", "システムバスに接続できない");
        return;
    };
    let Ok(a_obj) = glib::variant::ObjectPath::try_from(active_conn_path.as_str()) else {
        return;
    };
    bus.call(
        Some(NM),
        NM_PATH,
        NM,
        "DeactivateConnection",
        Some(&(a_obj,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(_) => refresh(),
            Err(err) => {
                helpers::show_error_for(
                    &root,
                    "切断できなかった",
                    &helpers::dbus_short_error(&err),
                );
            }
        },
    );
}

fn delete_saved_connection_async(root: gtk::Box, refresh: Rc<dyn Fn()>, conn_path: String) {
    let Some(bus) = system_bus() else {
        helpers::show_error_for(&root, "削除できなかった", "システムバスに接続できない");
        return;
    };
    bus.call(
        Some(NM),
        &conn_path,
        NM_CONN_IFACE,
        "Delete",
        None,
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(_) => refresh(),
            Err(err) => {
                helpers::show_error_for(
                    &root,
                    "保存済みネットワークを削除できなかった",
                    &helpers::dbus_short_error(&err),
                );
            }
        },
    );
}

fn present_wifi_password_dialog(
    root: &gtk::Box,
    refresh: &Rc<dyn Fn()>,
    dev_path: String,
    ap_path: String,
    ssid: String,
    key_mgmt: &'static str,
    security_label: &'static str,
) {
    let Some(window) = root.root().and_downcast::<adw::ApplicationWindow>() else {
        return;
    };
    let dialog = adw::AlertDialog::new(
        Some(&format!("「{ssid}」に接続")),
        Some(&format!("{security_label} のパスワードを入力してください。")),
    );
    let pw_entry = gtk::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("パスワード")
        .build();
    dialog.set_extra_child(Some(&pw_entry));
    dialog.add_response("cancel", "キャンセル");
    dialog.add_response("connect", "接続");
    dialog.set_response_appearance("connect", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("connect"));
    dialog.set_close_response("cancel");

    let dlg_enter = dialog.clone();
    let root_ent = root.clone();
    let refresh_ent = Rc::clone(refresh);
    let dp_ent = dev_path.clone();
    let ap_ent = ap_path.clone();
    let ssid_ent = ssid.clone();
    pw_entry.connect_activate(move |entry| {
        let pw = entry.text().to_string();
        if pw.is_empty() {
            return;
        }
        dlg_enter.force_close();
        add_and_activate_wifi_async(
            root_ent.clone(),
            Rc::clone(&refresh_ent),
            dp_ent.clone(),
            ap_ent.clone(),
            ssid_ent.clone(),
            Some(key_mgmt),
            pw,
            false,
        );
    });
    let root_cb = root.clone();
    let refresh_cb = Rc::clone(refresh);
    let pw_for_resp = pw_entry.clone();
    dialog.connect_response(None, move |_, resp| {
        if resp == "connect" {
            let pw = pw_for_resp.text().to_string();
            if pw.is_empty() {
                helpers::show_error_for(
                    &root_cb,
                    "パスワードが未入力です",
                    "Wi-Fi のパスワードを入力してから接続してください。",
                );
                return;
            }
            add_and_activate_wifi_async(
                root_cb.clone(),
                Rc::clone(&refresh_cb),
                dev_path.clone(),
                ap_path.clone(),
                ssid.clone(),
                Some(key_mgmt),
                pw,
                false,
            );
        }
    });
    dialog.present(Some(&window));
    pw_entry.grab_focus();
}

fn present_hidden_wifi_dialog(root: &gtk::Box, refresh: &Rc<dyn Fn()>, dev_path: String) {
    let Some(window) = root.root().and_downcast::<adw::ApplicationWindow>() else {
        return;
    };
    let dialog = adw::AlertDialog::new(
        Some("非公開ネットワークに接続"),
        Some("ネットワーク名 (SSID) とパスワード（オープン接続時は空欄）を入力してください。"),
    );
    let form = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let ssid_entry = gtk::Entry::builder()
        .placeholder_text("ネットワーク名 (SSID)")
        .build();
    let pw_entry = gtk::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("パスワード（暗号化なしの場合は空欄）")
        .build();
    form.append(&ssid_entry);
    form.append(&pw_entry);
    dialog.set_extra_child(Some(&form));
    dialog.add_response("cancel", "キャンセル");
    dialog.add_response("connect", "接続");
    dialog.set_response_appearance("connect", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("connect"));
    dialog.set_close_response("cancel");

    let root_cb = root.clone();
    let refresh_cb = Rc::clone(refresh);
    let ssid_for_resp = ssid_entry.clone();
    dialog.connect_response(None, move |_, resp| {
        if resp == "connect" {
            let ssid = ssid_for_resp.text().trim().to_string();
            if ssid.is_empty() {
                helpers::show_error_for(
                    &root_cb,
                    "SSID が未入力です",
                    "接続先のネットワーク名 (SSID) を入力してください。",
                );
                return;
            }
            let pw = pw_entry.text().to_string();
            let km = if pw.is_empty() { None } else { Some("wpa-psk") };
            add_and_activate_wifi_async(
                root_cb.clone(),
                Rc::clone(&refresh_cb),
                dev_path.clone(),
                "/".to_string(),
                ssid,
                km,
                pw,
                true,
            );
        }
    });
    dialog.present(Some(&window));
    ssid_entry.grab_focus();
}

fn networks_group(
    root: &gtk::Box,
    refresh: &Rc<dyn Fn()>,
    dev_path: &str,
    saved_profiles: &[SavedWifiProfile],
) -> adw::PreferencesGroup {
    let iface = get_prop(dev_path, DEVICE, "Interface")
        .and_then(|v| v.get::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Wi-Fi".to_string());
    let dev_state = get_prop(dev_path, DEVICE, "State")
        .and_then(|v| v.get::<u32>())
        .unwrap_or(0);
    let active_conn_path = get_prop(dev_path, DEVICE, "ActiveConnection")
        .and_then(|v| v.get::<glib::variant::ObjectPath>())
        .map(|p| p.to_string())
        .filter(|p| !p.is_empty() && p != "/");
    let active_ap = get_prop(dev_path, WIRELESS, "ActiveAccessPoint")
        .and_then(|v| v.get::<glib::variant::ObjectPath>())
        .map(|p| p.to_string())
        .unwrap_or_default();
    let points = get_prop(dev_path, WIRELESS, "AccessPoints")
        .and_then(|v| v.get::<Vec<glib::variant::ObjectPath>>())
        .unwrap_or_default();
    let (ip4_addr, _) = ip4_of(dev_path);

    let group = adw::PreferencesGroup::builder()
        .title("利用可能なネットワーク")
        .description(&format!("{iface} · {}", state_name(dev_state)))
        .build();

    let scan_content = adw::ButtonContent::builder()
        .icon_name("view-refresh-symbolic")
        .label("再スキャン")
        .build();
    let scan_btn = gtk::Button::builder()
        .child(&scan_content)
        .valign(gtk::Align::Center)
        .build();
    scan_btn.add_css_class("flat");
    {
        let dp = dev_path.to_string();
        let rf = Rc::clone(refresh);
        scan_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            request_wifi_scan_async(&dp, Some(Rc::clone(&rf)));
        });
    }
    group.set_header_suffix(Some(&scan_btn));

    let mut by_ssid: HashMap<String, WifiApEntry> = HashMap::new();
    for ap_obj in points {
        let ap = ap_obj.to_string();
        let Some(raw) = get_prop(&ap, AP, "Ssid").and_then(|v| v.get::<Vec<u8>>()) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let ssid = String::from_utf8_lossy(&raw).to_string();
        let strength = get_prop(&ap, AP, "Strength")
            .and_then(|v| v.get::<u8>())
            .unwrap_or(0);
        let flags = get_prop(&ap, AP, "Flags")
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
        let wpa_flags = get_prop(&ap, AP, "WpaFlags")
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
        let rsn_flags = get_prop(&ap, AP, "RsnFlags")
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
        let freq_mhz = get_prop(&ap, AP, "Frequency")
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
        let is_active = ap == active_ap;

        let replace = match by_ssid.get(&ssid) {
            None => true,
            Some(prev) => is_active || (!prev.is_active && strength > prev.strength),
        };
        if replace {
            by_ssid.insert(
                ssid.clone(),
                WifiApEntry {
                    ssid,
                    ap_path: ap,
                    strength,
                    flags,
                    wpa_flags,
                    rsn_flags,
                    freq_mhz,
                    is_active,
                },
            );
        }
    }

    let saved_by_ssid: HashMap<&str, &SavedWifiProfile> = saved_profiles
        .iter()
        .map(|p| (p.ssid.as_str(), p))
        .collect();

    if by_ssid.is_empty() {
        let empty = adw::ActionRow::builder()
            .title("周囲のネットワークを検索中、または見つかりません")
            .subtitle("右上の「再スキャン」を押して再検索できます")
            .build();
        group.add(&empty);
    } else {
        let mut list: Vec<WifiApEntry> = by_ssid.into_values().collect();
        list.sort_by(|a, b| {
            b.is_active
                .cmp(&a.is_active)
                .then_with(|| {
                    saved_by_ssid
                        .contains_key(b.ssid.as_str())
                        .cmp(&saved_by_ssid.contains_key(a.ssid.as_str()))
                })
                .then_with(|| b.strength.cmp(&a.strength))
                .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
        });

        for entry in list.into_iter().take(24) {
            let sec_label = wifi_security_label(entry.flags, entry.wpa_flags, entry.rsn_flags);
            let key_mgmt = wifi_key_mgmt(entry.flags, entry.wpa_flags, entry.rsn_flags);
            let saved_conn = saved_by_ssid.get(entry.ssid.as_str()).copied();
            let band = format_freq_band(entry.freq_mhz);

            let sub = if entry.is_active {
                let mut parts = vec!["接続済み".to_string()];
                if let Some(b) = band {
                    parts.push(b.to_string());
                }
                if let Some(ref ip) = ip4_addr {
                    parts.push(ip.clone());
                }
                parts.join(" · ")
            } else {
                let mut parts = Vec::new();
                if saved_conn.is_some() {
                    parts.push("保存済み".to_string());
                }
                parts.push(sec_label.to_string());
                if let Some(b) = band {
                    parts.push(b.to_string());
                }
                parts.push(format!("電波 {}%", entry.strength));
                parts.join(" · ")
            };

            let escaped_title = glib::markup_escape_text(&entry.ssid);
            let escaped_sub = glib::markup_escape_text(&sub);
            let row = adw::ActionRow::builder()
                .title(escaped_title.as_str())
                .subtitle(escaped_sub.as_str())
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(strength_icon(entry.strength)));

            if key_mgmt.is_some() {
                let lock = gtk::Image::from_icon_name("network-wireless-encrypted-symbolic");
                lock.add_css_class("dimmed");
                row.add_suffix(&lock);
            }

            if entry.is_active {
                let check = gtk::Image::from_icon_name("object-select-symbolic");
                row.add_suffix(&check);
                if let Some(ref act_path) = active_conn_path {
                    let disc_btn = gtk::Button::builder()
                        .label("切断")
                        .valign(gtk::Align::Center)
                        .build();
                    let root_d = root.clone();
                    let rf_d = Rc::clone(refresh);
                    let act_d = act_path.clone();
                    disc_btn.connect_clicked(move |b| {
                        b.set_sensitive(false);
                        deactivate_active_connection_async(
                            root_d.clone(),
                            Rc::clone(&rf_d),
                            act_d.clone(),
                        );
                    });
                    row.add_suffix(&disc_btn);
                }
            } else {
                row.set_activatable(true);
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                let root_c = root.clone();
                let rf_c = Rc::clone(refresh);
                let dp_c = dev_path.to_string();
                let ap_c = entry.ap_path.clone();
                let ssid_c = entry.ssid.clone();
                let saved_path_c = saved_conn.map(|p| p.conn_path.clone());
                row.connect_activated(move |_| {
                    if let Some(ref cpath) = saved_path_c {
                        activate_saved_wifi_async(
                            root_c.clone(),
                            Rc::clone(&rf_c),
                            cpath.clone(),
                            dp_c.clone(),
                            ap_c.clone(),
                        );
                    } else if let Some(km) = key_mgmt {
                        if km == "wpa-eap" {
                            helpers::show_error_for(
                                &root_c,
                                "エンタープライズ Wi-Fi 接続",
                                "802.1X (WPA Enterprise) ネットワークは `nmcli` または `nmtui` で設定してください。",
                            );
                        } else {
                            present_wifi_password_dialog(
                                &root_c,
                                &rf_c,
                                dp_c.clone(),
                                ap_c.clone(),
                                ssid_c.clone(),
                                km,
                                sec_label,
                            );
                        }
                    } else {
                        add_and_activate_wifi_async(
                            root_c.clone(),
                            Rc::clone(&rf_c),
                            dp_c.clone(),
                            ap_c.clone(),
                            ssid_c.clone(),
                            None,
                            String::new(),
                            false,
                        );
                    }
                });
            }
            group.add(&row);
        }
    }

    let hidden_row = adw::ActionRow::builder()
        .title("非公開ネットワークに接続…")
        .subtitle("SSID を手入力して接続")
        .activatable(true)
        .build();
    hidden_row.add_prefix(&gtk::Image::from_icon_name("list-add-symbolic"));
    hidden_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    {
        let root_h = root.clone();
        let rf_h = Rc::clone(refresh);
        let dp_h = dev_path.to_string();
        hidden_row.connect_activated(move |_| {
            present_hidden_wifi_dialog(&root_h, &rf_h, dp_h.clone());
        });
    }
    group.add(&hidden_row);
    group
}

fn saved_wifi_group(
    root: &gtk::Box,
    refresh: &Rc<dyn Fn()>,
    dev_path: &str,
    saved_profiles: &[SavedWifiProfile],
) -> Option<adw::PreferencesGroup> {
    if saved_profiles.is_empty() {
        return None;
    }
    let group = adw::PreferencesGroup::builder()
        .title("保存済み Wi-Fi ネットワーク")
        .description("以前に接続したアクセスポイントの管理")
        .build();

    for prof in saved_profiles {
        let escaped = glib::markup_escape_text(&prof.ssid);
        let sub = if prof.active_path.is_some() {
            "接続済み"
        } else {
            "保存済み"
        };
        let row = adw::ActionRow::builder()
            .title(escaped.as_str())
            .subtitle(sub)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("network-wireless-symbolic"));

        if let Some(ref act_path) = prof.active_path {
            let btn = gtk::Button::builder()
                .label("切断")
                .valign(gtk::Align::Center)
                .build();
            let root_d = root.clone();
            let rf_d = Rc::clone(refresh);
            let act_d = act_path.clone();
            btn.connect_clicked(move |b| {
                b.set_sensitive(false);
                deactivate_active_connection_async(root_d.clone(), Rc::clone(&rf_d), act_d.clone());
            });
            row.add_suffix(&btn);
        } else {
            let btn = gtk::Button::builder()
                .label("接続")
                .valign(gtk::Align::Center)
                .build();
            let root_c = root.clone();
            let rf_c = Rc::clone(refresh);
            let cp = prof.conn_path.clone();
            let dp = dev_path.to_string();
            btn.connect_clicked(move |b| {
                b.set_sensitive(false);
                activate_saved_wifi_async(
                    root_c.clone(),
                    Rc::clone(&rf_c),
                    cp.clone(),
                    dp.clone(),
                    "/".to_string(),
                );
            });
            row.add_suffix(&btn);
        }

        let del_btn = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("このネットワークを削除")
            .valign(gtk::Align::Center)
            .build();
        del_btn.add_css_class("flat");
        let root_f = root.clone();
        let rf_f = Rc::clone(refresh);
        let cp_f = prof.conn_path.clone();
        let ssid_f = prof.ssid.clone();
        del_btn.connect_clicked(move |_| {
            let Some(window) = root_f.root().and_downcast::<adw::ApplicationWindow>() else {
                return;
            };
            let dialog = adw::AlertDialog::new(
                Some(&format!("「{ssid_f}」を削除しますか？")),
                Some("保存済みのパスワードが消去され、自動接続されなくなります。"),
            );
            dialog.add_response("cancel", "キャンセル");
            dialog.add_response("delete", "削除");
            dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            let r_del = root_f.clone();
            let rf_del = Rc::clone(&rf_f);
            let cp_del = cp_f.clone();
            dialog.connect_response(None, move |_, resp| {
                if resp == "delete" {
                    delete_saved_connection_async(r_del.clone(), Rc::clone(&rf_del), cp_del.clone());
                }
            });
            dialog.present(Some(&window));
        });
        row.add_suffix(&del_btn);

        group.add(&row);
    }

    Some(group)
}

pub fn build_wifi_page() -> gtk::Box {
    let initial_scan_done = Rc::new(Cell::new(false));
    build_network_base(move |root, refresh| {
        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let (rfkill_soft, rfkill_hard) = wifi_rfkill_status();
        let wifi = devices_of_type(TYPE_WIFI);

        if wifi.is_empty() {
            let subtitle = if is_sp_wifi_disabled_desktop_net() {
                "SPモードの「有線専用デスクトップ最適化」が有効なため wpa_supplicant が無効化されています。「システム → SPモード」から変更できます。"
            } else if rfkill_hard {
                "本体のハードウェアスイッチまたはキーボードの機内モードキーで Wi-Fi が無効になっています。"
            } else {
                "Wi-Fi アダプターが検出されませんでした（内蔵 Wi-Fi 非搭載、またはドライバ／ファームウェア未認識の可能性があります）。"
            };
            page.add(&helpers::status_group("Wi-Fi アダプターが見つかりません", Some(subtitle)));
            return page;
        }

        if rfkill_hard {
            page.add(&helpers::status_group(
                "Wi-Fi がハードウェアで無効化されています",
                Some("本体の無線スイッチまたはキーボードの機内モードキーを確認してください。"),
            ));
        } else if rfkill_soft {
            let blk_group = adw::PreferencesGroup::new();
            let blk_row = adw::ActionRow::builder()
                .title("Wi-Fi がソフトウェアでブロックされています (rfkill)")
                .subtitle("「ブロック解除」を押すと無線が有効になります")
                .build();
            let unblock_btn = gtk::Button::builder()
                .label("ブロック解除")
                .valign(gtk::Align::Center)
                .build();
            unblock_btn.add_css_class("suggested-action");
            let root_u = root.clone();
            let rf_u = Rc::clone(refresh);
            unblock_btn.connect_clicked(move |_| {
                let _ = Command::new("rfkill").args(["unblock", "wifi"]).status();
                if let Some(err) = set_prop(NM_PATH, NM, "WirelessEnabled", true.to_variant()) {
                    helpers::show_error_for(&root_u, "Wi-Fi を有効化できなかった", &err);
                } else {
                    rf_u();
                }
            });
            blk_row.add_suffix(&unblock_btn);
            blk_group.add(&blk_row);
            page.add(&blk_group);
        }

        let sw_group = adw::PreferencesGroup::new();
        let sw_row = adw::SwitchRow::builder()
            .title("Wi-Fi")
            .subtitle("無線 LAN 接続を有効にする")
            .build();
        let enabled = get_prop(NM_PATH, NM, "WirelessEnabled")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
            && !rfkill_soft
            && !rfkill_hard;
        sw_row.set_active(enabled);
        let root_err = root.clone();
        let rf_sw = Rc::clone(refresh);
        let wifi_for_sw = wifi.clone();
        sw_row.connect_active_notify(move |row| {
            let want_on = row.is_active();
            if want_on {
                let _ = Command::new("rfkill").args(["unblock", "wifi"]).status();
            }
            if let Some(err) = set_prop(NM_PATH, NM, "WirelessEnabled", want_on.to_variant()) {
                helpers::show_error_for(&root_err, "Wi-Fi を切り替えられなかった", &err);
            } else {
                if want_on {
                    if let Some(first) = wifi_for_sw.first() {
                        request_wifi_scan_async(first, Some(Rc::clone(&rf_sw)));
                    }
                }
                rf_sw();
            }
        });
        sw_group.add(&sw_row);
        page.add(&sw_group);

        let saved_profiles = list_saved_wifi_profiles();
        if enabled {
            if !initial_scan_done.replace(true) {
                for path in &wifi {
                    request_wifi_scan_async(path, Some(Rc::clone(refresh)));
                }
            }
            for path in &wifi {
                page.add(&networks_group(root, refresh, path, &saved_profiles));
            }
        }
        if let Some(first_dev) = wifi.first() {
            if let Some(saved_grp) = saved_wifi_group(root, refresh, first_dev, &saved_profiles) {
                page.add(&saved_grp);
            }
        }
        page
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_key_mgmt_classifies_security_modes() {
        assert_eq!(wifi_key_mgmt(0, 0, 0), None);
        assert_eq!(wifi_key_mgmt(AP_FLAG_PRIVACY, 0, 0), Some("none"));
        assert_eq!(wifi_key_mgmt(AP_FLAG_PRIVACY, AP_SEC_KEY_MGMT_PSK, 0), Some("wpa-psk"));
        assert_eq!(
            wifi_key_mgmt(AP_FLAG_PRIVACY, 0, AP_SEC_KEY_MGMT_PSK | AP_SEC_KEY_MGMT_SAE),
            Some("wpa-psk")
        );
        assert_eq!(
            wifi_key_mgmt(AP_FLAG_PRIVACY, 0, AP_SEC_KEY_MGMT_SAE),
            Some("sae")
        );
        assert_eq!(
            wifi_key_mgmt(AP_FLAG_PRIVACY, 0, AP_SEC_KEY_MGMT_802_1X),
            Some("wpa-eap")
        );
    }

    #[test]
    fn wifi_security_and_freq_labels_match_expected() {
        assert_eq!(wifi_security_label(0, 0, 0), "オープン");
        assert_eq!(wifi_security_label(AP_FLAG_PRIVACY, 0, 0), "WEP");
        assert_eq!(wifi_security_label(AP_FLAG_PRIVACY, 0, AP_SEC_KEY_MGMT_PSK), "WPA2");
        assert_eq!(
            wifi_security_label(AP_FLAG_PRIVACY, 0, AP_SEC_KEY_MGMT_PSK | AP_SEC_KEY_MGMT_SAE),
            "WPA2/WPA3"
        );
        assert_eq!(wifi_security_label(AP_FLAG_PRIVACY, 0, AP_SEC_KEY_MGMT_SAE), "WPA3");
        assert_eq!(format_freq_band(2437), Some("2.4 GHz"));
        assert_eq!(format_freq_band(5180), Some("5 GHz"));
        assert_eq!(format_freq_band(6115), Some("6 GHz"));
        assert_eq!(format_freq_band(0), None);
    }

    #[test]
    fn builds_nm_wifi_settings_dict_for_open_and_secured() {
        let open = build_wifi_connection_settings("CafeFree", None, "", false);
        assert_eq!(
            open["802-11-wireless"]["ssid"].get::<Vec<u8>>().as_deref(),
            Some(b"CafeFree".as_slice())
        );
        assert!(!open.contains_key("802-11-wireless-security"));

        let wpa3 = build_wifi_connection_settings("HomeNet", Some("sae"), "secret1234", true);
        assert_eq!(
            wpa3["802-11-wireless"]["hidden"].get::<bool>(),
            Some(true)
        );
        assert_eq!(
            wpa3["802-11-wireless-security"]["key-mgmt"].get::<String>().as_deref(),
            Some("sae")
        );
        assert_eq!(
            wpa3["802-11-wireless-security"]["psk"].get::<String>().as_deref(),
            Some("secret1234")
        );
    }
}
