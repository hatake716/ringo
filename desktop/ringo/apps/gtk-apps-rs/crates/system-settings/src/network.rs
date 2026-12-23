//! Network and Wi-Fi pages via NetworkManager D-Bus (`org.freedesktop.NetworkManager`).

use std::cell::RefCell;
use std::collections::HashMap;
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
    F: Fn(&gtk::Box) -> adw::PreferencesPage + 'static,
{
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page_holder: Rc<RefCell<Option<adw::PreferencesPage>>> = Rc::new(RefCell::new(None));
    let rebuild_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let make_fn = Rc::new(make_page);

    let rebuild = {
        let root = root.clone();
        let page_holder = Rc::clone(&page_holder);
        let rebuild_id = Rc::clone(&rebuild_id);
        let make_fn = Rc::clone(&make_fn);
        move || {
            *rebuild_id.borrow_mut() = None;
            if let Some(old) = page_holder.borrow_mut().take() {
                root.remove(&old);
            }
            let new_page = make_fn(&root);
            root.append(&new_page);
            *page_holder.borrow_mut() = Some(new_page);
        }
    };

    rebuild();

    let sub_id: Rc<RefCell<Option<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(None));
    if let Some(bus) = system_bus() {
        let rebuild_cb = rebuild;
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
                let r = rebuild_cb.clone();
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
    build_network_base(|root| {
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

fn networks_group(path: &str) -> adw::PreferencesGroup {
    let active = get_prop(path, WIRELESS, "ActiveAccessPoint")
        .and_then(|v| v.get::<glib::variant::ObjectPath>())
        .map(|p| p.to_string())
        .unwrap_or_default();
    let points = get_prop(path, WIRELESS, "AccessPoints")
        .and_then(|v| v.get::<Vec<glib::variant::ObjectPath>>())
        .unwrap_or_default();

    let group = adw::PreferencesGroup::builder()
        .title("ネットワーク")
        .description("検出されたアクセスポイント")
        .build();

    let mut seen: HashMap<String, (String, u8)> = HashMap::new();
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
        if seen.get(&ssid).is_none_or(|(_, s)| strength > *s) {
            seen.insert(ssid, (ap, strength));
        }
    }

    if seen.is_empty() {
        group.add(&adw::ActionRow::builder().title("見つかったネットワークがない").build());
        return group;
    }

    let mut list: Vec<(String, String, u8)> = seen
        .into_iter()
        .map(|(ssid, (ap, strength))| (ssid, ap, strength))
        .collect();
    list.sort_by(|a, b| b.2.cmp(&a.2));
    for (ssid, ap, strength) in list.into_iter().take(12) {
        let sub = if ap == active {
            "接続中".to_string()
        } else {
            format!("電波 {strength}%")
        };
        let row = adw::ActionRow::builder().title(&ssid).subtitle(&sub).build();
        row.add_prefix(&gtk::Image::from_icon_name(strength_icon(strength)));
        group.add(&row);
    }
    group
}

pub fn build_wifi_page() -> gtk::Box {
    build_network_base(|root| {
        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let wifi = devices_of_type(TYPE_WIFI);
        if wifi.is_empty() {
            page.add(&helpers::status_group(
                "Wi-Fi を使えない",
                Some("有線専用構成のため Wi-Fi アダプター非搭載・wpa_supplicant 無効化済み"),
            ));
            return page;
        }

        let sw_group = adw::PreferencesGroup::new();
        let sw_row = adw::SwitchRow::builder().title("Wi-Fi").build();
        let enabled = get_prop(NM_PATH, NM, "WirelessEnabled")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        sw_row.set_active(enabled);
        let root_err = root.clone();
        sw_row.connect_active_notify(move |row| {
            if let Some(err) = set_prop(NM_PATH, NM, "WirelessEnabled", row.is_active().to_variant()) {
                helpers::show_error_for(&root_err, "Wi-Fi を切り替えられなかった", &err);
            }
        });
        sw_group.add(&sw_row);
        page.add(&sw_group);

        if enabled {
            for path in wifi {
                page.add(&networks_group(&path));
            }
        }
        page
    })
}
