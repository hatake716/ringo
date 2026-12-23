//! Bluetooth settings page via BlueZ D-Bus (`org.bluez`), including dedicated
//! system bus connection, battery level display, failure diagnosis, and async
//! `Repair` flow (RemoveDevice -> StartDiscovery -> Pair -> Trusted -> Connect).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;

use adw::prelude::*;
use glib::clone;

use crate::helpers;

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

const TIMED_OUT: &str = "timeout";
const DISCOVERY_TIMEOUT_MS: u32 = 120_000;
const PAIR_TIMEOUT_MS: i32 = 150_000;
const CONNECT_TIMEOUT_MS: i32 = 30_000;

const ORPHAN_SUBTITLE: &str = "ペアリング情報を消した · 未接続";
const ORPHAN_NOTE: &str = "この PC 側の古いペアリング情報は消してある。一覧の「ペアリングし直す」から、もう一度試せる。";

const SCAN_TRANSPORTS: &[(&str, &str)] = &[
    ("auto", "自動（Classic + LE）"),
    ("bredr", "Bluetooth Classic のみ（BR/EDR）"),
    ("le", "Bluetooth LE のみ（省電力）"),
];
const TIMEOUT_PRESETS: &[u32] = &[0, 60, 180, 300, 600, 1800];
const MAIN_CONF_PATH: &str = "/etc/bluetooth/main.conf";

pub type PropMap = HashMap<String, glib::Variant>;
pub type InterfaceMap = HashMap<String, PropMap>;
pub type ManagedObjects = HashMap<glib::variant::ObjectPath, InterfaceMap>;

fn icon_for(bluez_icon: &str) -> &'static str {
    match bluez_icon {
        "audio-card" => "audio-speakers-symbolic",
        "audio-headset" | "audio-headphones" => "audio-headphones-symbolic",
        "input-keyboard" => "input-keyboard-symbolic",
        "input-mouse" => "input-mouse-symbolic",
        "input-tablet" => "input-tablet-symbolic",
        "input-gaming" => "input-gaming-symbolic",
        "phone" => "phone-symbolic",
        "computer" => "computer-symbolic",
        _ => "bluetooth-symbolic",
    }
}

fn shown_keys(iface: &str) -> &'static [&'static str] {
    match iface {
        ADAPTER => &[
            "Powered",
            "Discoverable",
            "DiscoverableTimeout",
            "Pairable",
            "PairableTimeout",
            "Alias",
            "Discovering",
        ],
        DEVICE => &[
            "Alias",
            "Name",
            "Icon",
            "Connected",
            "Paired",
            "Trusted",
            "Blocked",
            "WakeAllowed",
            "RSSI",
        ],
        BATTERY => &["Percentage"],
        _ => &[],
    }
}

pub fn format_timeout_label(seconds: u32, zero_is_default: bool) -> String {
    match seconds {
        0 if zero_is_default => "無制限（既定）".to_string(),
        0 => "無制限（手動で切るまで）".to_string(),
        180 if !zero_is_default => "3 分（既定）".to_string(),
        s if s >= 60 && s % 60 == 0 => format!("{} 分", s / 60),
        s => format!("{s} 秒"),
    }
}

pub fn timeout_options_with_current(current: u32) -> Vec<u32> {
    let mut opts = TIMEOUT_PRESETS.to_vec();
    if !opts.contains(&current) {
        opts.push(current);
        opts.sort_unstable();
    }
    opts
}

pub fn describe_uuid(uuid: &str) -> Option<&'static str> {
    let lower = uuid.trim().to_ascii_lowercase();
    let short = if lower.len() == 4 {
        lower.as_str()
    } else if let Some(rest) = lower.strip_suffix("-0000-1000-8000-00805f9b34fb") {
        let trimmed = rest.trim_start_matches('0');
        if rest.len() == 8 && trimmed.len() <= 4 {
            &rest[4..8]
        } else {
            return None;
        }
    } else {
        return None;
    };
    match short {
        "1108" | "1112" => Some("ヘッドセット (HSP)"),
        "110a" => Some("オーディオ送信 (A2DP Source)"),
        "110b" => Some("オーディオ出力 (A2DP Sink)"),
        "110c" | "110e" | "110f" => Some("メディア操作 (AVRCP)"),
        "111e" | "111f" => Some("ハンズフリー通話 (HFP)"),
        "1124" => Some("入力機器 (HID)"),
        "1812" => Some("入力機器 (BLE HID)"),
        "180f" => Some("バッテリー情報"),
        "180a" => Some("デバイス情報"),
        "1105" | "1106" => Some("ファイル転送 (OBEX)"),
        "1115" | "1116" | "1117" => Some("ネットワーク共有 (PAN)"),
        "1101" => Some("シリアル通信 (SPP)"),
        "112f" | "1130" => Some("電話帳アクセス (PBAP)"),
        "184e" | "184f" | "1850" | "1853" => Some("LE Audio"),
        _ => None,
    }
}

pub fn summarize_uuids(uuids: &[String]) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for u in uuids {
        if let Some(label) = describe_uuid(u) {
            if seen.insert(label) {
                out.push(label);
            }
        }
    }
    out
}

pub fn format_address_type(addr_type: &str) -> &'static str {
    match addr_type {
        "public" => "パブリック",
        "random" => "ランダム",
        _ => "",
    }
}

pub fn format_controller_mode(mode: &str) -> &'static str {
    match mode {
        "dual" => "デュアル（Classic + LE）",
        "bredr" => "Classic のみ（BR/EDR）",
        "le" => "LE のみ（省電力）",
        _ => "既定",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BluetoothSystemConfig {
    pub controller_mode: Option<String>,
    pub auto_enable: Option<bool>,
    pub fast_connectable: Option<bool>,
    pub privacy: Option<String>,
    pub experimental: Option<bool>,
}

pub fn parse_bluetooth_main_conf(content: &str) -> BluetoothSystemConfig {
    let mut cfg = BluetoothSystemConfig::default();
    let mut section = String::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = inner.trim().to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match (section.as_str(), key.as_str()) {
            ("general", "controllermode") if !val.is_empty() => {
                cfg.controller_mode = Some(val.to_ascii_lowercase());
            }
            ("general", "fastconnectable") => {
                cfg.fast_connectable = parse_conf_bool(val);
            }
            ("general", "privacy") if !val.is_empty() => {
                cfg.privacy = Some(val.to_ascii_lowercase());
            }
            ("general", "experimental") => {
                cfg.experimental = parse_conf_bool(val);
            }
            ("policy", "autoenable") => {
                cfg.auto_enable = parse_conf_bool(val);
            }
            _ => {}
        }
    }
    cfg
}

fn parse_conf_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RfkillEntry {
    pub name: String,
    pub soft_blocked: bool,
    pub hard_blocked: bool,
}

pub fn read_bluetooth_rfkill_from(sysfs_dir: &Path) -> Vec<RfkillEntry> {
    let Ok(entries) = fs::read_dir(sysfs_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(kind) = fs::read_to_string(dir.join("type")) else {
            continue;
        };
        if kind.trim() != "bluetooth" {
            continue;
        }
        let name = fs::read_to_string(dir.join("name"))
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| entry.file_name().to_string_lossy().to_string());
        let soft_blocked = fs::read_to_string(dir.join("soft"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        let hard_blocked = fs::read_to_string(dir.join("hard"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        out.push(RfkillEntry {
            name,
            soft_blocked,
            hard_blocked,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn read_bluetooth_rfkill() -> Vec<RfkillEntry> {
    read_bluetooth_rfkill_from(Path::new("/sys/class/rfkill"))
}

fn bluetooth_tray_status() -> &'static str {
    let Ok(output) = Command::new("systemctl")
        .args(["--user", "is-active", "bluetooth-tray.service"])
        .output()
    else {
        return "確認できない";
    };
    match String::from_utf8_lossy(&output.stdout).trim() {
        "active" => "稼働中",
        "inactive" | "failed" | "deactivating" => "停止中",
        "activating" => "起動中",
        _ => "確認できない",
    }
}

pub fn connect_problem(name: &str, message: &str) -> &'static str {
    const KEY_MISSING: &[&str] = &[
        "br-connection-key-missing",
        "le-connection-key-missing",
        "Invalid exchange",
    ];
    const UNREACHABLE: &[&str] = &[
        "br-connection-page-timeout",
        "br-connection-timeout",
        "br-connection-create-socket",
        "le-connection-timeout",
        "Host is down",
        "Connection timed out",
        "Input/output error",
        "Page Timeout",
    ];
    const BUSY: &[&str] = &[
        "br-connection-busy",
        "le-connection-busy",
        "In Progress",
        "Operation already in progress",
    ];
    const NOT_READY: &[&str] = &[
        "br-connection-adapter-not-powered",
        "le-connection-adapter-not-powered",
        "Resource Not Ready",
    ];

    if KEY_MISSING.contains(&message) {
        "key"
    } else if UNREACHABLE.contains(&message) || name == TIMED_OUT {
        "unreachable"
    } else if name == "org.bluez.Error.InProgress" || BUSY.contains(&message) {
        "busy"
    } else if name == "org.bluez.Error.NotReady" || NOT_READY.contains(&message) {
        "not-ready"
    } else {
        ""
    }
}

fn repair_stage_text(stage: &str, dev_name: &str) -> String {
    match stage {
        "remove" => "古いペアリング情報を消している…".to_string(),
        "discover" => format!("{dev_name} を探している…"),
        "pair" => "ペアリングしている…".to_string(),
        "connect" => "接続している…".to_string(),
        _ => String::new(),
    }
}

fn repair_find_text(dev_name: &str) -> String {
    format!(
        "ほかの Mac や iPad の近くにあるなら、先にそちらの Bluetooth を切る。それから {dev_name} の電源を一度切って入れ直す。"
    )
}

fn repair_hint_text(stage: &str, dev_name: &str) -> Option<String> {
    match stage {
        "remove" | "discover" => Some(format!(
            "{}\n\nキャンセルしても、古いペアリング情報は戻らない。",
            repair_find_text(dev_name)
        )),
        "pair" => Some("そのまま待つ。確認の通知が出たら応じる。".to_string()),
        "connect" => Some("そのまま待つ。".to_string()),
        _ => None,
    }
}

fn pair_problem_text(err_name: &str, dev_name: &str, fallback: &str) -> String {
    match err_name {
        "org.bluez.Error.AuthenticationFailed" => format!(
            "認証に失敗した。{dev_name} の電源を一度切って入れ直してから、もう一度試す。"
        ),
        "org.bluez.Error.AuthenticationRejected" => format!(
            "{dev_name} に断られた。ほかの Mac や iPad の近くにあるなら、先にそちらの Bluetooth を切る。"
        ),
        "org.bluez.Error.AuthenticationCanceled" => format!(
            "ペアリングが途中で止まった。確認の通知で拒否したか、{dev_name} との通信が切れた。"
        ),
        "org.bluez.Error.AuthenticationTimeout" | TIMED_OUT => format!(
            "確認が済まないまま時間切れになった。{dev_name} の確認の通知が出ていたら応じる。"
        ),
        "org.bluez.Error.ConnectionAttemptFailed" => {
            format!("{dev_name} に届かなかった。電源が入っているか、近くにあるかを確かめる。")
        }
        _ => fallback.to_string(),
    }
}

fn dedicated_system_bus() -> Option<gio::DBusConnection> {
    let addr = gio::dbus_address_get_for_bus_sync(gio::BusType::System, gio::Cancellable::NONE)
        .ok()?;
    gio::DBusConnection::for_address_sync(
        &addr,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None::<&gio::DBusAuthObserver>,
        gio::Cancellable::NONE,
    )
    .ok()
}

fn get_objects(bus: Option<&gio::DBusConnection>) -> ManagedObjects {
    let Some(bus) = bus else {
        return HashMap::new();
    };
    let Ok(res) = bus.call_sync(
        Some(BLUEZ),
        "/",
        OBJECT_MANAGER,
        "GetManagedObjects",
        None,
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) else {
        return HashMap::new();
    };
    res.get::<(ManagedObjects,)>()
        .map(|(objs,)| objs)
        .unwrap_or_default()
}

fn get_prop(
    bus: Option<&gio::DBusConnection>,
    path: &str,
    iface: &str,
    name: &str,
) -> Option<glib::Variant> {
    let bus = bus?;
    let res = bus
        .call_sync(
            Some(BLUEZ),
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

fn set_prop(
    bus: Option<&gio::DBusConnection>,
    path: &str,
    iface: &str,
    name: &str,
    value: glib::Variant,
) -> Option<String> {
    let Some(bus) = bus else {
        return Some("システムバスに接続できない".to_string());
    };
    if let Err(err) = bus.call_sync(
        Some(BLUEZ),
        path,
        PROPS,
        "Set",
        Some(&(iface, name, value).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) {
        Some(helpers::dbus_error_parts(&err).1)
    } else {
        None
    }
}

#[derive(Clone, Debug)]
struct AdapterInfo {
    path: String,
    alias: String,
    name: String,
    address: String,
    address_type: String,
    class: u32,
    powered: bool,
    discoverable: bool,
    discoverable_timeout: u32,
    pairable: bool,
    pairable_timeout: u32,
    discovering: bool,
    modalias: String,
    roles: Vec<String>,
}

#[derive(Clone, Debug)]
struct DeviceEntry {
    path: String,
    name: String,
    raw_name: String,
    alias: String,
    icon: String,
    connected: bool,
    paired: bool,
    trusted: bool,
    blocked: bool,
    wake_allowed: Option<bool>,
    rssi: Option<i16>,
    uuids: Vec<String>,
    battery: Option<u8>,
    adapter: String,
    address: String,
    address_type: String,
}

fn prop_bool(props: &PropMap, key: &str) -> bool {
    props
        .get(key)
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false)
}

fn prop_str(props: &PropMap, key: &str) -> String {
    props
        .get(key)
        .and_then(|v| v.get::<String>())
        .unwrap_or_default()
}

fn prop_u32(props: &PropMap, key: &str) -> u32 {
    props
        .get(key)
        .and_then(|v| v.get::<u32>())
        .unwrap_or(0)
}

fn extract_device_entry(path: &str, ifaces: &InterfaceMap) -> Option<DeviceEntry> {
    let dev = ifaces.get(DEVICE)?;
    let alias = prop_str(dev, "Alias");
    let raw_name = prop_str(dev, "Name");
    let name = if !alias.is_empty() {
        alias.clone()
    } else if !raw_name.is_empty() {
        raw_name.clone()
    } else {
        "名前のない機器".to_string()
    };
    let icon = prop_str(dev, "Icon");
    let connected = prop_bool(dev, "Connected");
    let paired = prop_bool(dev, "Paired");
    let trusted = prop_bool(dev, "Trusted");
    let blocked = prop_bool(dev, "Blocked");
    let wake_allowed = dev.get("WakeAllowed").and_then(|v| v.get::<bool>());
    let rssi = dev.get("RSSI").and_then(|v| v.get::<i16>());
    let uuids = dev
        .get("UUIDs")
        .and_then(|v| v.get::<Vec<String>>())
        .unwrap_or_default();
    let adapter = dev
        .get("Adapter")
        .and_then(|v| v.get::<glib::variant::ObjectPath>())
        .map(|o| o.to_string())
        .unwrap_or_else(|| path.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default());
    let address = {
        let addr = prop_str(dev, "Address");
        if addr.is_empty() {
            path.rsplit_once("/dev_")
                .map(|(_, s)| s.replace('_', ":"))
                .unwrap_or_default()
        } else {
            addr
        }
    };
    let address_type = prop_str(dev, "AddressType");
    let battery = ifaces
        .get(BATTERY)
        .and_then(|b| b.get("Percentage"))
        .and_then(|v| v.get::<u8>());

    Some(DeviceEntry {
        path: path.to_string(),
        name,
        raw_name,
        alias,
        icon,
        connected,
        paired,
        trusted,
        blocked,
        wake_allowed,
        rssi,
        uuids,
        battery,
        adapter,
        address,
        address_type,
    })
}

fn list_adapter_infos(bus: Option<&gio::DBusConnection>) -> Vec<AdapterInfo> {
    let mut infos: Vec<AdapterInfo> = get_objects(bus)
        .into_iter()
        .filter_map(|(path, ifaces)| {
            let props = ifaces.get(ADAPTER)?;
            let name = prop_str(props, "Name");
            let alias = {
                let a = prop_str(props, "Alias");
                if a.is_empty() { name.clone() } else { a }
            };
            let roles = props
                .get("Roles")
                .and_then(|v| v.get::<Vec<String>>())
                .unwrap_or_default();
            Some(AdapterInfo {
                path: path.to_string(),
                alias,
                name,
                address: prop_str(props, "Address"),
                address_type: prop_str(props, "AddressType"),
                class: prop_u32(props, "Class"),
                powered: prop_bool(props, "Powered"),
                discoverable: prop_bool(props, "Discoverable"),
                discoverable_timeout: prop_u32(props, "DiscoverableTimeout"),
                pairable: prop_bool(props, "Pairable"),
                pairable_timeout: prop_u32(props, "PairableTimeout"),
                discovering: prop_bool(props, "Discovering"),
                modalias: prop_str(props, "Modalias"),
                roles,
            })
        })
        .collect();
    infos.sort_by(|a, b| a.path.cmp(&b.path));
    infos
}

fn set_discovery_filter(
    bus: Option<&gio::DBusConnection>,
    adapter: &str,
    transport: &str,
) -> Option<String> {
    let bus = bus?;
    let mut filter: HashMap<&str, glib::Variant> = HashMap::new();
    filter.insert("Transport", transport.to_variant());
    if let Err(err) = bus.call_sync(
        Some(BLUEZ),
        adapter,
        ADAPTER,
        "SetDiscoveryFilter",
        Some(&(filter,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) {
        Some(helpers::dbus_error_parts(&err).1)
    } else {
        None
    }
}

fn list_devices(bus: Option<&gio::DBusConnection>, adapter_path: &str) -> Vec<DeviceEntry> {
    let prefix = format!("{adapter_path}/");
    let mut out: Vec<DeviceEntry> = get_objects(bus)
        .into_iter()
        .filter_map(|(path, ifaces)| {
            let p = path.to_string();
            if !p.starts_with(&prefix) {
                return None;
            }
            extract_device_entry(&p, &ifaces)
        })
        .collect();
    out.sort_by(|a, b| {
        (!a.connected)
            .cmp(&(!b.connected))
            .then_with(|| (!a.paired).cmp(&(!b.paired)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FocusKey {
    Fixed(&'static str),
    Button(String, String),
    Row(String),
    Device(String),
}

struct RepairSession {
    bus: gio::DBusConnection,
    adapter: String,
    path: String,
    address: String,
    stage: RefCell<String>,
    finished: Cell<bool>,
    started: Cell<bool>,
    discovering: Cell<bool>,
    found: RefCell<Option<String>>,
    pairing: Cell<bool>,
    paired: Cell<bool>,
    timeout_id: RefCell<Option<glib::SourceId>>,
    subscriptions: RefCell<Vec<gio::SignalSubscriptionId>>,
    on_stage: Box<dyn Fn(&str)>,
    on_done: Box<dyn Fn(&str, &str, &str)>,
    others_running: Box<dyn Fn() -> bool>,
}

impl RepairSession {
    fn is_paired(&self) -> bool {
        self.paired.get() || matches!(self.stage.borrow().as_str(), "connect" | "done")
    }

    fn dbus_async<F>(
        &self,
        path: &str,
        iface: &str,
        method: &str,
        args: Option<&glib::Variant>,
        timeout_ms: i32,
        cb: Option<F>,
    ) where
        F: FnOnce(Result<glib::Variant, (String, String)>) + 'static,
    {
        self.bus.call(
            Some(BLUEZ),
            path,
            iface,
            method,
            args,
            None,
            gio::DBusCallFlags::NONE,
            timeout_ms,
            gio::Cancellable::NONE,
            move |res| {
                if let Some(cb) = cb {
                    match res {
                        Ok(val) => cb(Ok(val)),
                        Err(err) => cb(Err(helpers::dbus_error_parts(&err))),
                    }
                }
            },
        );
    }

    fn matches(&self, path: &str, props: &PropMap) -> bool {
        let prefix = format!("{}/", self.adapter);
        path.starts_with(&prefix) && prop_str(props, "Address").to_ascii_uppercase() == self.address
    }

    fn set_stage(&self, stage: &str) {
        *self.stage.borrow_mut() = stage.to_string();
        (self.on_stage)(stage);
    }

    fn stop_discovery(&self) {
        if self.discovering.replace(false) {
            self.dbus_async::<fn(Result<glib::Variant, (String, String)>)>(
                &self.adapter,
                ADAPTER,
                "StopDiscovery",
                None,
                5000,
                None,
            );
        }
    }

    fn finish(&self, stage: &str, name: &str, message: &str) {
        if self.finished.replace(true) {
            return;
        }
        for sub in self.subscriptions.borrow_mut().drain(..) {
            self.bus.signal_unsubscribe(sub);
        }
        if let Some(src) = self.timeout_id.borrow_mut().take() {
            src.remove();
        }
        self.stop_discovery();
        (self.on_done)(stage, name, message);
    }

    fn fail(&self, name: &str, message: &str) {
        let stage = self.stage.borrow().clone();
        self.finish(&stage, name, message);
    }

    fn start(self: &Rc<Self>) {
        if !self.stage.borrow().is_empty() {
            return;
        }
        let s1 = Rc::clone(self);
        let sub_add = self.bus.signal_subscribe(
            Some(BLUEZ),
            Some(OBJECT_MANAGER),
            Some("InterfacesAdded"),
            Some("/"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, params| {
                s1.on_interfaces_added(params);
            },
        );
        self.subscriptions.borrow_mut().push(sub_add);

        let s2 = Rc::clone(self);
        let sub_prop = self.bus.signal_subscribe(
            Some(BLUEZ),
            Some(PROPS),
            Some("PropertiesChanged"),
            None,
            Some(DEVICE),
            gio::DBusSignalFlags::NONE,
            move |_, _, object_path, _, _, params| {
                s2.on_props_changed(params, object_path);
            },
        );
        self.subscriptions.borrow_mut().push(sub_prop);

        self.set_stage("remove");
        let path_obj = glib::variant::ObjectPath::try_from(self.path.as_str()).ok();
        let Some(obj) = path_obj else {
            self.fail("", "不正なデバイスパス");
            return;
        };
        let s_rem = Rc::clone(self);
        self.dbus_async(
            &self.adapter,
            ADAPTER,
            "RemoveDevice",
            Some(&(obj,).to_variant()),
            30_000,
            Some(move |res| s_rem.on_removed(res)),
        );
    }

    fn cancel(&self) {
        if self.finished.get() {
            return;
        }
        if self.pairing.get() && !self.paired.get() {
            if let Some(found) = self.found.borrow().clone() {
                self.dbus_async::<fn(Result<glib::Variant, (String, String)>)>(
                    &found,
                    DEVICE,
                    "CancelPairing",
                    None,
                    5000,
                    None,
                );
            }
        }
        self.finish("cancelled", "", "");
    }

    fn on_removed(self: &Rc<Self>, res: Result<glib::Variant, (String, String)>) {
        if self.finished.get() {
            return;
        }
        if let Err((name, msg)) = res {
            if name != "org.bluez.Error.DoesNotExist" {
                self.fail(&name, &msg);
                return;
            }
        }
        self.set_stage("discover");
        let s_to = Rc::clone(self);
        let src = glib::timeout_add_local_once(
            std::time::Duration::from_millis(u64::from(DISCOVERY_TIMEOUT_MS)),
            move || {
                *s_to.timeout_id.borrow_mut() = None;
                s_to.finish("not-found", TIMED_OUT, "");
            },
        );
        *self.timeout_id.borrow_mut() = Some(src);

        let s_disc = Rc::clone(self);
        self.dbus_async(
            &self.adapter,
            ADAPTER,
            "StartDiscovery",
            None,
            i32::MAX,
            Some(move |res| s_disc.on_discovery_started(res)),
        );
    }

    fn on_discovery_started(self: &Rc<Self>, res: Result<glib::Variant, (String, String)>) {
        if self.finished.get() {
            if res.is_ok() && !(self.others_running)() {
                self.discovering.set(true);
                self.stop_discovery();
            }
            return;
        }
        if let Err((name, msg)) = res {
            if name != "org.bluez.Error.InProgress" {
                self.fail(&name, &msg);
                return;
            }
        }
        self.discovering.set(true);
        self.started.set(true);
        if self.found.borrow().is_some() {
            self.pair();
            return;
        }
        let s_scan = Rc::clone(self);
        self.dbus_async(
            "/",
            OBJECT_MANAGER,
            "GetManagedObjects",
            None,
            5000,
            Some(move |res| s_scan.on_scanned(res)),
        );
    }

    fn on_scanned(self: &Rc<Self>, res: Result<glib::Variant, (String, String)>) {
        if self.finished.get() || self.stage.borrow().as_str() != "discover" {
            return;
        }
        let Ok(val) = res else {
            return;
        };
        let Some((objs,)) = val.get::<(ManagedObjects,)>() else {
            return;
        };
        for (path, ifaces) in objs {
            if let Some(props) = ifaces.get(DEVICE) {
                let p = path.to_string();
                if self.matches(&p, props) && !prop_bool(props, "Paired") {
                    *self.found.borrow_mut() = Some(p);
                    self.pair();
                    return;
                }
            }
        }
    }

    fn on_interfaces_added(self: &Rc<Self>, params: &glib::Variant) {
        if self.finished.get() {
            return;
        }
        let Some(path) = params.child_value(0).get::<glib::variant::ObjectPath>() else {
            return;
        };
        let Some(ifaces) = params.child_value(1).get::<InterfaceMap>() else {
            return;
        };
        let Some(props) = ifaces.get(DEVICE) else {
            return;
        };
        let p = path.to_string();
        if !self.matches(&p, props) {
            return;
        }
        *self.found.borrow_mut() = Some(p);
        if self.stage.borrow().as_str() == "discover" && self.started.get() {
            self.pair();
        }
    }

    fn on_props_changed(&self, params: &glib::Variant, path: &str) {
        let matched = self
            .found
            .borrow()
            .as_deref()
            .is_some_and(|f| f == path);
        if !matched {
            return;
        }
        if let Some(changed) = params.child_value(1).get::<PropMap>() {
            if prop_bool(&changed, "Bonded") || prop_bool(&changed, "Paired") {
                self.paired.set(true);
            }
        }
    }

    fn pair(self: &Rc<Self>) {
        if let Some(src) = self.timeout_id.borrow_mut().take() {
            src.remove();
        }
        let Some(found) = self.found.borrow().clone() else {
            return;
        };
        self.set_stage("pair");
        self.pairing.set(true);
        let s_done = Rc::clone(self);
        self.dbus_async(
            &found,
            DEVICE,
            "Pair",
            None,
            PAIR_TIMEOUT_MS,
            Some(move |res| s_done.on_pair_done(res)),
        );
    }

    fn on_pair_done(self: &Rc<Self>, res: Result<glib::Variant, (String, String)>) {
        self.pairing.set(false);
        if self.finished.get() {
            return;
        }
        if let Err((name, msg)) = res {
            if name != "org.bluez.Error.AlreadyExists" {
                self.fail(&name, &msg);
                return;
            }
        }
        let Some(found) = self.found.borrow().clone() else {
            return;
        };
        self.set_stage("connect");
        let s_conn = Rc::clone(self);
        self.dbus_async(
            &found,
            PROPS,
            "Set",
            Some(&(DEVICE, "Trusted", true.to_variant()).to_variant()),
            10_000,
            Some(move |_| s_conn.connect_device()),
        );
    }

    fn connect_device(self: &Rc<Self>) {
        if self.finished.get() {
            return;
        }
        let Some(found) = self.found.borrow().clone() else {
            return;
        };
        let s_done = Rc::clone(self);
        self.dbus_async(
            &found,
            DEVICE,
            "Connect",
            None,
            CONNECT_TIMEOUT_MS,
            Some(move |res| s_done.on_connect_done(res)),
        );
    }

    fn on_connect_done(self: &Rc<Self>, res: Result<glib::Variant, (String, String)>) {
        if self.finished.get() {
            return;
        }
        match res {
            Ok(_) => self.finish("done", "", ""),
            Err((name, msg)) => {
                const ALREADY: &[&str] = &[
                    "br-connection-already-connected",
                    "le-connection-already-connected",
                    "Already Connected",
                ];
                if name == "org.bluez.Error.AlreadyConnected" || ALREADY.contains(&msg.as_str()) {
                    self.finish("done", "", "");
                } else if connect_problem(&name, &msg) == "busy" {
                    let Some(found) = self.found.borrow().clone() else {
                        self.fail(&name, &msg);
                        return;
                    };
                    let s_chk = Rc::clone(&self);
                    let n_clone = name;
                    let m_clone = msg;
                    self.dbus_async(
                        &found,
                        PROPS,
                        "Get",
                        Some(&(DEVICE, "Connected").to_variant()),
                        5000,
                        Some(move |get_res: Result<glib::Variant, (String, String)>| {
                            let is_conn = get_res
                                .ok()
                                .and_then(|v| v.get::<(glib::Variant,)>())
                                .and_then(|(inner,)| inner.get::<bool>())
                                .unwrap_or(false);
                            if is_conn {
                                s_chk.finish("done", "", "");
                            } else {
                                s_chk.fail(&n_clone, &m_clone);
                            }
                        }),
                    );
                } else {
                    self.fail(&name, &msg);
                }
            }
        }
    }
}

struct BluetoothState {
    root: gtk::Box,
    stack: gtk::Stack,
    main_slot: gtk::Box,
    adv_slot: gtk::Box,
    bus: Option<gio::DBusConnection>,
    page: RefCell<Option<adw::PreferencesPage>>,
    adv_page_box: RefCell<Option<gtk::Box>>,
    rebuild_id: RefCell<Option<glib::SourceId>>,
    repair: RefCell<Option<Rc<RepairSession>>>,
    repair_dialog: RefCell<Option<adw::AlertDialog>>,
    orphans: RefCell<HashMap<String, DeviceEntry>>,
    shown: RefCell<HashSet<String>>,
    rows: RefCell<HashMap<String, (adw::ActionRow, gtk::Button)>>,
    fixed: RefCell<HashMap<&'static str, gtk::Widget>>,
    fallback: RefCell<Option<gtk::Widget>>,
    pending_focus: RefCell<Option<(FocusKey, gtk::Widget)>>,
    discovering_adapter: RefCell<Option<String>>,
    discovery_timer: RefCell<Option<glib::SourceId>>,
    selected_adapter: RefCell<Option<String>>,
    scan_transport: RefCell<String>,
    show_unnamed: Cell<bool>,
    expanded_device: RefCell<Option<String>>,
    main_dirty: Cell<bool>,
    adv_dirty: Cell<bool>,
}

impl BluetoothState {
    fn resolve_adapter(&self, adapters: &[AdapterInfo]) -> Option<AdapterInfo> {
        let wanted = self.selected_adapter.borrow();
        if let Some(path) = wanted.as_deref() {
            if let Some(found) = adapters.iter().find(|a| a.path == path) {
                return Some(found.clone());
            }
        }
        adapters.first().cloned()
    }

    fn is_editing_advanced(&self) -> bool {
        if self.stack.visible_child_name().as_deref() != Some("advanced") {
            return false;
        }
        let Some(mut widget) = self.root.root().and_then(|r| r.focus()) else {
            return false;
        };
        let adv_widget = self.adv_slot.clone().upcast::<gtk::Widget>();
        let mut inside_adv = false;
        let mut editable = false;
        loop {
            if widget.is::<gtk::Popover>() {
                return true;
            }
            if widget.is::<gtk::Editable>() || widget.is::<adw::EntryRow>() {
                editable = true;
            }
            if widget == adv_widget {
                inside_adv = true;
                break;
            }
            let Some(parent) = widget.parent() else {
                break;
            };
            widget = parent;
        }
        inside_adv && editable
    }

    fn schedule_rebuild(self: &Rc<Self>) {
        if self.rebuild_id.borrow().is_some() {
            return;
        }
        let st = Rc::clone(self);
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            *st.rebuild_id.borrow_mut() = None;
            st.rebuild_active();
        });
        *self.rebuild_id.borrow_mut() = Some(id);
    }

    fn rebuild_active(self: &Rc<Self>) {
        if self.stack.visible_child_name().as_deref() == Some("advanced") {
            self.main_dirty.set(true);
            if self.is_editing_advanced() {
                self.adv_dirty.set(true);
                return;
            }
            self.build_advanced();
        } else {
            self.build_main();
        }
    }

    fn open_advanced(self: &Rc<Self>, expand_path: Option<String>) {
        if let Some(p) = expand_path {
            *self.expanded_device.borrow_mut() = Some(p);
        }
        self.build_advanced();
        self.stack.set_visible_child_name("advanced");
    }

    fn close_advanced(self: &Rc<Self>) {
        self.stack.set_visible_child_name("main");
        if self.main_dirty.get() {
            self.build_main();
        }
    }

    fn build_main(self: &Rc<Self>) {
        let mut focus = self.focus_key();
        if let Some((pending_key, pending_widget)) = self.pending_focus.borrow_mut().take() {
            let current = self.root.root().and_then(|r| r.focus());
            if current.is_none() || current.as_ref() == Some(&pending_widget) {
                focus = Some(pending_key);
            }
        }

        if let Some(old) = self.page.borrow_mut().take() {
            self.main_slot.remove(&old);
        }
        self.rows.borrow_mut().clear();
        self.fixed.borrow_mut().clear();
        *self.fallback.borrow_mut() = None;
        self.shown.borrow_mut().clear();
        self.main_dirty.set(false);

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let adapters = list_adapter_infos(self.bus.as_ref());
        if let Some(adapter) = self.resolve_adapter(&adapters) {
            page.add(&self.adapter_group(&adapter.path));
            if adapter.powered {
                let items = list_devices(self.bus.as_ref(), &adapter.path);
                page.add(&self.devices_group(&adapter.path, &items));
                page.add(&self.nearby_group(&adapter.path, &items));
            }
        } else {
            page.add(&helpers::status_group(
                "Bluetooth を使えない",
                Some("アダプタが見つからない"),
            ));
        }

        let adv_group = adw::PreferencesGroup::new();
        let adv_row = adw::ActionRow::builder()
            .title("Bluetooth の詳細設定")
            .subtitle("アダプタ名・検出設定、機器ごとの詳細・信頼・ブロック管理")
            .activatable(true)
            .build();
        let chevron = gtk::Image::from_icon_name("go-next-symbolic");
        chevron.set_pixel_size(14);
        chevron.add_css_class("settings-chevron");
        adv_row.add_suffix(&chevron);
        let st_open = Rc::clone(self);
        adv_row.connect_activated(move |_| {
            st_open.open_advanced(None);
        });
        adv_group.add(&adv_row);
        page.add(&adv_group);

        self.main_slot.append(&page);
        *self.page.borrow_mut() = Some(page);
        if let Some(f) = focus {
            self.grab(&f);
        }
    }

    fn adapter_group(self: &Rc<Self>, adapter: &str) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::new();
        let powered = get_prop(self.bus.as_ref(), adapter, ADAPTER, "Powered")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        let power_row = adw::SwitchRow::builder().title("Bluetooth").build();
        power_row.set_active(powered);
        let st_p = Rc::clone(self);
        let adp_p = adapter.to_string();
        power_row.connect_active_notify(move |row| {
            if let Some(err) = set_prop(
                st_p.bus.as_ref(),
                &adp_p,
                ADAPTER,
                "Powered",
                row.is_active().to_variant(),
            ) {
                st_p.show_error("Bluetooth を切り替えられなかった", &err, None);
            }
        });
        group.add(&power_row);
        self.fixed
            .borrow_mut()
            .insert("power", power_row.upcast::<gtk::Widget>());

        if powered {
            let visible_row = adw::SwitchRow::builder()
                .title("ほかの機器から見えるようにする")
                .subtitle("接続を待つあいだだけ入れる")
                .build();
            let disc = get_prop(self.bus.as_ref(), adapter, ADAPTER, "Discoverable")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            visible_row.set_active(disc);
            let st_v = Rc::clone(self);
            let adp_v = adapter.to_string();
            visible_row.connect_active_notify(move |row| {
                if let Some(err) = set_prop(
                    st_v.bus.as_ref(),
                    &adp_v,
                    ADAPTER,
                    "Discoverable",
                    row.is_active().to_variant(),
                ) {
                    st_v.show_error("設定を変えられなかった", &err, None);
                }
            });
            group.add(&visible_row);
            self.fixed
                .borrow_mut()
                .insert("visible", visible_row.upcast::<gtk::Widget>());
        }
        group
    }

    fn devices_group(
        self: &Rc<Self>,
        adapter: &str,
        items: &[DeviceEntry],
    ) -> adw::PreferencesGroup {
        let paired: Vec<DeviceEntry> = items.iter().filter(|d| d.paired).cloned().collect();
        let paired_paths: HashSet<String> = paired.iter().map(|d| d.path.clone()).collect();
        {
            let mut orphans = self.orphans.borrow_mut();
            for p in &paired_paths {
                orphans.remove(p);
            }
        }
        let prefix = format!("{adapter}/");
        let orphans: Vec<DeviceEntry> = self
            .orphans
            .borrow()
            .iter()
            .filter(|(p, _)| !paired_paths.contains(*p) && p.starts_with(&prefix))
            .map(|(_, entry)| entry.clone())
            .collect();

        let count = paired.len() + orphans.len();
        let group = adw::PreferencesGroup::builder().title("機器").build();
        if count > 0 {
            group.set_description(Some(&format!("{count} 件")));
        }

        if count == 0 {
            let row = adw::ActionRow::builder()
                .title("つないだ機器がまだない")
                .subtitle("下の「近くの機器」から探して追加する")
                .build();
            group.add(&row);
            *self.fallback.borrow_mut() = Some(row.upcast::<gtk::Widget>());
            return group;
        }

        for dev in paired {
            group.add(&self.device_row(dev));
        }
        for orp in orphans {
            group.add(&self.orphan_row(orp));
        }
        group
    }

    fn stop_discovery(self: &Rc<Self>) {
        if let Some(id) = self.discovery_timer.borrow_mut().take() {
            id.remove();
        }
        if let Some(adapter) = self.discovering_adapter.borrow_mut().take() {
            if let Some(bus) = self.bus.as_ref() {
                bus.call(
                    Some(BLUEZ),
                    &adapter,
                    ADAPTER,
                    "StopDiscovery",
                    None,
                    None,
                    gio::DBusCallFlags::NONE,
                    5000,
                    gio::Cancellable::NONE,
                    |_| {},
                );
            }
        }
    }

    fn start_discovery(self: &Rc<Self>, adapter: &str) {
        let Some(bus) = self.bus.as_ref() else {
            self.show_error("探せなかった", "システムバスに接続できない", None);
            return;
        };
        let transport = self.scan_transport.borrow().clone();
        let _ = set_discovery_filter(Some(bus), adapter, &transport);
        if let Err(err) = bus.call_sync(
            Some(BLUEZ),
            adapter,
            ADAPTER,
            "StartDiscovery",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        ) {
            let (_, msg) = helpers::dbus_error_parts(&err);
            if !msg.to_lowercase().contains("in progress") {
                self.show_error("探せなかった", &msg, None);
                return;
            }
        }
        *self.discovering_adapter.borrow_mut() = Some(adapter.to_string());
        if let Some(old) = self.discovery_timer.borrow_mut().take() {
            old.remove();
        }
        let st_t = Rc::clone(self);
        let src = glib::timeout_add_local_once(std::time::Duration::from_secs(25), move || {
            *st_t.discovery_timer.borrow_mut() = None;
            st_t.stop_discovery();
            st_t.schedule_rebuild();
        });
        *self.discovery_timer.borrow_mut() = Some(src);
        self.schedule_rebuild();
    }

    fn nearby_group(
        self: &Rc<Self>,
        adapter: &str,
        items: &[DeviceEntry],
    ) -> adw::PreferencesGroup {
        let is_discovering = self
            .discovering_adapter
            .borrow()
            .as_deref()
            .is_some_and(|a| a == adapter);
        let group = adw::PreferencesGroup::builder()
            .title("近くの機器")
            .description(if is_discovering {
                "周囲の Bluetooth 機器を探しています…"
            } else {
                "新しい機器をペアリングして追加する"
            })
            .build();

        let btn = gtk::Button::with_label(if is_discovering {
            "検索を停止"
        } else {
            "探す"
        });
        btn.set_valign(gtk::Align::Center);
        if !is_discovering {
            btn.add_css_class("suggested-action");
        }
        let st_b = Rc::clone(self);
        let adp_b = adapter.to_string();
        btn.connect_clicked(move |_| {
            if st_b.discovering_adapter.borrow().is_some() {
                st_b.stop_discovery();
                st_b.schedule_rebuild();
            } else {
                st_b.start_discovery(&adp_b);
            }
        });
        group.set_header_suffix(Some(&btn));

        let show_unnamed = self.show_unnamed.get();
        let nearby: Vec<&DeviceEntry> = items
            .iter()
            .filter(|d| !d.paired && (show_unnamed || d.name != "名前のない機器"))
            .collect();
        if nearby.is_empty() {
            let row = adw::ActionRow::builder()
                .title(if is_discovering {
                    "機器を探しています…"
                } else {
                    "見つかった機器がない"
                })
                .build();
            group.add(&row);
            return group;
        }

        for dev in nearby {
            let (title, subtitle) = if dev.name == "名前のない機器" {
                (dev.address.as_str(), "名前のない機器")
            } else {
                (dev.name.as_str(), dev.address.as_str())
            };
            let row = adw::ActionRow::builder()
                .title(title)
                .subtitle(subtitle)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(icon_for(&dev.icon)));
            let pair_btn = gtk::Button::with_label("ペアリング");
            pair_btn.set_valign(gtk::Align::Center);
            pair_btn.add_css_class("suggested-action");
            let st_p = Rc::clone(self);
            let dev_p = dev.clone();
            pair_btn.connect_clicked(move |b| {
                b.set_sensitive(false);
                b.set_label("処理中…");
                st_p.pair_and_connect_nearby(dev_p.clone());
            });
            row.add_suffix(&pair_btn);
            group.add(&row);
        }
        group
    }

    fn pair_and_connect_nearby(self: &Rc<Self>, dev: DeviceEntry) {
        let Some(bus) = self.bus.clone() else {
            self.show_error("ペアリングできなかった", "システムバスに接続できない", None);
            self.schedule_rebuild();
            return;
        };
        let st_done = Rc::clone(self);
        let bus_trust = bus.clone();
        let dev_path = dev.path.clone();
        let dev_path_cb = dev_path.clone();
        let dev_name = dev.name.clone();
        bus.call(
            Some(BLUEZ),
            &dev_path,
            DEVICE,
            "Pair",
            None,
            None,
            gio::DBusCallFlags::NONE,
            PAIR_TIMEOUT_MS,
            gio::Cancellable::NONE,
            move |res| {
                if let Err(err) = res {
                    let (name, msg) = helpers::dbus_error_parts(&err);
                    if name != "org.bluez.Error.AlreadyExists" {
                        let body = pair_problem_text(&name, &dev_name, &msg);
                        st_done.show_error("ペアリングできなかった", &body, Some(&dev_path_cb));
                        st_done.schedule_rebuild();
                        return;
                    }
                }
                let bus_conn = bus_trust.clone();
                let p_conn = dev_path_cb.clone();
                let st_conn = Rc::clone(&st_done);
                bus_trust.call(
                    Some(BLUEZ),
                    &dev_path_cb,
                    PROPS,
                    "Set",
                    Some(&(DEVICE, "Trusted", true.to_variant()).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    5000,
                    gio::Cancellable::NONE,
                    move |_| {
                        let st_fin = Rc::clone(&st_conn);
                        let p_conn_cb = p_conn.clone();
                        bus_conn.call(
                            Some(BLUEZ),
                            &p_conn,
                            DEVICE,
                            "Connect",
                            None,
                            None,
                            gio::DBusCallFlags::NONE,
                            CONNECT_TIMEOUT_MS,
                            gio::Cancellable::NONE,
                            move |conn_res| {
                                if let Err(err) = conn_res {
                                    let (_, msg) = helpers::dbus_error_parts(&err);
                                    st_fin.show_error("接続できなかった", &msg, Some(&p_conn_cb));
                                }
                                st_fin.schedule_rebuild();
                            },
                        );
                    },
                );
            },
        );
    }

    fn confirm_remove_device(self: &Rc<Self>, dev: DeviceEntry) {
        let dialog = adw::AlertDialog::builder()
            .heading(&format!("{} のペアリングを解除する？", dev.name))
            .body("もう一度使うときは「近くの機器」からペアリングし直す。")
            .build();
        dialog.add_response("cancel", "キャンセル");
        dialog.add_response("remove", "削除");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let st = Rc::clone(self);
        self.present_dialog(dialog, Some(dev.path.clone()), Some(move |response: &str| {
            if response != "remove" {
                return;
            }
            let Some(bus) = st.bus.as_ref() else {
                st.show_error("削除できなかった", "システムバスに接続できない", None);
                return;
            };
            let Ok(obj_path) = glib::variant::ObjectPath::try_from(dev.path.as_str()) else {
                return;
            };
            if let Err(err) = bus.call_sync(
                Some(BLUEZ),
                &dev.adapter,
                ADAPTER,
                "RemoveDevice",
                Some(&(obj_path,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                5000,
                gio::Cancellable::NONE,
            ) {
                let (_, msg) = helpers::dbus_error_parts(&err);
                st.show_error("削除できなかった", &msg, Some(&dev.path));
            }
            st.schedule_rebuild();
        }));
    }

    fn toggle_device_connection(self: &Rc<Self>, btn: &gtk::Button, dev: DeviceEntry) {
        btn.set_sensitive(false);
        btn.set_label(if dev.connected {
            "切断中…"
        } else {
            "接続中…"
        });
        let st_work = Rc::clone(self);
        glib::idle_add_local_once(move || {
            let Some(bus) = st_work.bus.as_ref() else {
                st_work.show_error(
                    "接続できなかった",
                    "システムバスに接続できない",
                    Some(&dev.path),
                );
                st_work.schedule_rebuild();
                return;
            };
            let method = if dev.connected {
                "Disconnect"
            } else {
                "Connect"
            };
            if let Err(err) = bus.call_sync(
                Some(BLUEZ),
                &dev.path,
                DEVICE,
                method,
                None,
                None,
                gio::DBusCallFlags::NONE,
                20_000,
                gio::Cancellable::NONE,
            ) {
                let failure = helpers::dbus_error_parts(&err);
                if dev.connected {
                    st_work.show_error(
                        "切断できなかった",
                        &format!(
                            "{} を切断しようとして、次のエラーになった。\n\n{}",
                            dev.name, failure.1
                        ),
                        Some(&dev.path),
                    );
                } else {
                    st_work.connect_failed(dev, &failure.0, &failure.1, false);
                }
            }
            st_work.schedule_rebuild();
        });
    }

    fn device_row(self: &Rc<Self>, dev: DeviceEntry) -> adw::ActionRow {
        let row = adw::ActionRow::builder().title(&dev.name).build();
        row.add_prefix(&gtk::Image::from_icon_name(icon_for(&dev.icon)));

        let mut parts = vec![if dev.connected { "接続中" } else { "未接続" }.to_string()];
        if let Some(pct) = dev.battery {
            parts.push(format!("電池 {pct}%"));
        }
        row.set_subtitle(&parts.join(" · "));

        let button = gtk::Button::with_label(if dev.connected { "切断" } else { "接続" });
        button.set_valign(gtk::Align::Center);
        button.add_css_class(if dev.connected {
            "destructive-action"
        } else {
            "suggested-action"
        });

        let st = Rc::clone(self);
        let dev_clone = dev.clone();
        button.connect_clicked(move |btn| {
            st.toggle_device_connection(btn, dev_clone.clone());
        });

        let info_btn = gtk::Button::from_icon_name("dialog-information-symbolic");
        info_btn.set_valign(gtk::Align::Center);
        info_btn.add_css_class("flat");
        info_btn.set_tooltip_text(Some("この機器の詳細設定"));
        let st_info = Rc::clone(self);
        let info_path = dev.path.clone();
        info_btn.connect_clicked(move |_| {
            st_info.open_advanced(Some(info_path.clone()));
        });

        let remove_btn = gtk::Button::from_icon_name("user-trash-symbolic");
        remove_btn.set_valign(gtk::Align::Center);
        remove_btn.add_css_class("flat");
        remove_btn.set_tooltip_text(Some("ペアリングを解除"));
        let st_rm = Rc::clone(self);
        let dev_rm = dev.clone();
        remove_btn.connect_clicked(move |_| st_rm.confirm_remove_device(dev_rm.clone()));

        row.add_suffix(&button);
        row.add_suffix(&info_btn);
        row.add_suffix(&remove_btn);
        self.register_row(&dev.path, &row, &button);
        row
    }

    fn build_advanced(self: &Rc<Self>) {
        self.adv_dirty.set(false);
        if let Some(old) = self.adv_page_box.borrow_mut().take() {
            self.adv_slot.remove(&old);
        }

        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.set_vexpand(true);

        let header = app_common::make_box(false, 10, "settings-subpage-header");
        header.set_valign(gtk::Align::Center);

        let back_btn = gtk::Button::new();
        back_btn.add_css_class("settings-subpage-back");
        let back_inner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let back_icon = gtk::Image::from_icon_name("go-previous-symbolic");
        back_icon.set_pixel_size(14);
        let back_lbl = gtk::Label::new(Some("Bluetooth"));
        back_inner.append(&back_icon);
        back_inner.append(&back_lbl);
        back_btn.set_child(Some(&back_inner));
        let st_back = Rc::clone(self);
        back_btn.connect_clicked(move |_| {
            st_back.close_advanced();
        });
        header.append(&back_btn);

        let title = app_common::make_label(
            "Bluetooth の詳細設定",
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
        refresh_btn.set_tooltip_text(Some("Bluetooth の状態を再読み込み"));
        refresh_btn.set_valign(gtk::Align::Center);
        let st_ref = Rc::clone(self);
        refresh_btn.connect_clicked(move |_| {
            st_ref.build_advanced();
        });
        header.append(&refresh_btn);

        container.append(&header);

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        let adapters = list_adapter_infos(self.bus.as_ref());
        let selected = self.resolve_adapter(&adapters);
        let items = selected
            .as_ref()
            .map(|a| list_devices(self.bus.as_ref(), &a.path))
            .unwrap_or_default();

        page.add(&self.adv_adapter_group(&adapters, selected.as_ref()));
        if let Some(adp) = selected.as_ref() {
            page.add(&self.adv_discovery_group(adp));
            page.add(&self.adv_devices_group(&items));
        }
        page.add(&self.adv_maintenance_group(selected.as_ref(), &items));

        container.append(&page);
        self.adv_slot.append(&container);
        *self.adv_page_box.borrow_mut() = Some(container);
    }

    fn adv_adapter_group(
        self: &Rc<Self>,
        adapters: &[AdapterInfo],
        selected: Option<&AdapterInfo>,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("無線とアダプタ")
            .build();

        let rfkill_entries = read_bluetooth_rfkill();
        let hard_blocked = rfkill_entries.iter().any(|e| e.hard_blocked);
        let soft_blocked = rfkill_entries.iter().any(|e| e.soft_blocked);

        if hard_blocked || soft_blocked {
            let subtitle = if hard_blocked {
                "ハードウェアスイッチまたは機内モードで無効化されている"
            } else {
                "ソフトウェア（rfkill）でブロックされている"
            };
            let block_row = adw::ActionRow::builder()
                .title("Bluetooth 無線がブロックされている")
                .subtitle(subtitle)
                .build();
            block_row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
            if soft_blocked && !hard_blocked {
                let unblock_btn = gtk::Button::with_label("ブロックを解除");
                unblock_btn.set_valign(gtk::Align::Center);
                unblock_btn.add_css_class("suggested-action");
                let st_ub = Rc::clone(self);
                unblock_btn.connect_clicked(move |_| {
                    match Command::new("rfkill").args(["unblock", "bluetooth"]).output() {
                        Ok(out) if out.status.success() => {
                            st_ub.schedule_rebuild();
                        }
                        Ok(out) => {
                            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                            st_ub.show_error(
                                "ブロックを解除できなかった",
                                if err.is_empty() {
                                    "rfkill がエラーで終了した"
                                } else {
                                    &err
                                },
                                None,
                            );
                        }
                        Err(e) => {
                            st_ub.show_error(
                                "ブロックを解除できなかった",
                                &format!("rfkill を実行できなかった: {e}"),
                                None,
                            );
                        }
                    }
                });
                block_row.add_suffix(&unblock_btn);
            }
            group.add(&block_row);
        } else if adapters.is_empty() {
            let row = adw::ActionRow::builder()
                .title("Bluetooth アダプタが見つからない")
                .subtitle("rfkill によるブロックはない。USB 接続やサービス状態を確認する")
                .build();
            row.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
            group.add(&row);
        }

        if adapters.len() > 1 {
            let labels: Vec<String> = adapters
                .iter()
                .map(|a| {
                    if a.address.is_empty() {
                        a.alias.clone()
                    } else {
                        format!("{} ({})", a.alias, a.address)
                    }
                })
                .collect();
            let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
            let combo = adw::ComboRow::builder().title("使用するアダプタ").build();
            combo.set_model(Some(&gtk::StringList::new(&refs)));
            if let Some(sel) = selected {
                if let Some(pos) = adapters.iter().position(|a| a.path == sel.path) {
                    combo.set_selected(pos as u32);
                }
            }
            let paths: Vec<String> = adapters.iter().map(|a| a.path.clone()).collect();
            let st_sel = Rc::clone(self);
            combo.connect_selected_notify(move |c| {
                if let Some(path) = paths.get(c.selected() as usize) {
                    *st_sel.selected_adapter.borrow_mut() = Some(path.clone());
                    st_sel.main_dirty.set(true);
                    st_sel.build_advanced();
                }
            });
            group.add(&combo);
        }

        if let Some(adp) = selected {
            let alias_row = adw::EntryRow::builder()
                .title("この PC の名前")
                .show_apply_button(true)
                .build();
            alias_row.set_text(&adp.alias);
            let st_alias = Rc::clone(self);
            let adp_path = adp.path.clone();
            let default_name = adp.name.clone();
            alias_row.connect_apply(move |entry| {
                let next = entry.text().trim().to_string();
                if let Some(err) = set_prop(
                    st_alias.bus.as_ref(),
                    &adp_path,
                    ADAPTER,
                    "Alias",
                    next.to_variant(),
                ) {
                    st_alias.show_error("名前を変えられなかった", &err, None);
                } else {
                    st_alias.adv_dirty.set(false);
                    if next.is_empty() && !default_name.is_empty() {
                        entry.set_text(&default_name);
                    }
                    st_alias.main_dirty.set(true);
                }
            });
            group.add(&alias_row);

            let power_text = if adp.powered { "電源オン" } else { "電源オフ" };
            let sub = if adp.address.is_empty() {
                power_text.to_string()
            } else {
                format!("{} · {power_text}", adp.address)
            };
            let info_row = adw::ExpanderRow::builder()
                .title("アダプタ情報")
                .subtitle(&sub)
                .build();

            if !adp.address.is_empty() {
                let addr_type = format_address_type(&adp.address_type);
                let val = if addr_type.is_empty() {
                    adp.address.clone()
                } else {
                    format!("{} ({addr_type})", adp.address)
                };
                let r = adw::ActionRow::builder().title("MAC アドレス").build();
                r.add_suffix(&helpers::dim_value_label(&val, true, false, None));
                info_row.add_row(&r);
            }
            if !adp.name.is_empty() {
                let r = adw::ActionRow::builder().title("既定名").build();
                r.add_suffix(&helpers::dim_value_label(&adp.name, true, true, Some(28)));
                info_row.add_row(&r);
            }
            if !adp.modalias.is_empty() {
                let r = adw::ActionRow::builder()
                    .title("ハードウェア識別 (Modalias)")
                    .build();
                r.add_suffix(&helpers::dim_value_label(
                    &adp.modalias,
                    true,
                    true,
                    Some(28),
                ));
                info_row.add_row(&r);
            }
            if adp.class != 0 {
                let r = adw::ActionRow::builder().title("デバイスクラス").build();
                r.add_suffix(&helpers::dim_value_label(
                    &format!("0x{:06x}", adp.class),
                    true,
                    false,
                    None,
                ));
                info_row.add_row(&r);
            }
            if !adp.roles.is_empty() {
                let r = adw::ActionRow::builder().title("対応ロール").build();
                r.add_suffix(&helpers::dim_value_label(
                    &adp.roles.join(", "),
                    false,
                    true,
                    Some(28),
                ));
                info_row.add_row(&r);
            }
            {
                let r = adw::ActionRow::builder().title("スキャン状態").build();
                r.add_suffix(&helpers::dim_value_label(
                    if adp.discovering { "検出中" } else { "待機中" },
                    false,
                    false,
                    None,
                ));
                info_row.add_row(&r);
            }
            group.add(&info_row);
        }

        group
    }

    fn adv_discovery_group(self: &Rc<Self>, adp: &AdapterInfo) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("検出とペアリング")
            .description("見え方や制限時間、スキャン方式を調整する")
            .build();

        let disc_row = adw::SwitchRow::builder()
            .title("ほかの機器から見えるようにする")
            .subtitle(if adp.powered {
                "接続やペアリングを待つあいだだけ有効にする"
            } else {
                "Bluetooth が電源オフのため変更できない"
            })
            .build();
        disc_row.set_active(adp.discoverable);
        disc_row.set_sensitive(adp.powered);
        let st_d = Rc::clone(self);
        let adp_d = adp.path.clone();
        disc_row.connect_active_notify(move |row| {
            if let Some(err) = set_prop(
                st_d.bus.as_ref(),
                &adp_d,
                ADAPTER,
                "Discoverable",
                row.is_active().to_variant(),
            ) {
                st_d.show_error("設定を変えられなかった", &err, None);
                st_d.schedule_rebuild();
            }
        });
        group.add(&disc_row);

        let disc_opts = timeout_options_with_current(adp.discoverable_timeout);
        let disc_labels: Vec<String> = disc_opts
            .iter()
            .map(|&s| format_timeout_label(s, false))
            .collect();
        let disc_refs: Vec<&str> = disc_labels.iter().map(|s| s.as_str()).collect();
        let disc_to_row = adw::ComboRow::builder()
            .title("検出可能の制限時間")
            .build();
        disc_to_row.set_model(Some(&gtk::StringList::new(&disc_refs)));
        if let Some(pos) = disc_opts.iter().position(|&s| s == adp.discoverable_timeout) {
            disc_to_row.set_selected(pos as u32);
        }
        let st_dt = Rc::clone(self);
        let adp_dt = adp.path.clone();
        disc_to_row.connect_selected_notify(move |c| {
            if let Some(&sec) = disc_opts.get(c.selected() as usize) {
                if let Some(err) = set_prop(
                    st_dt.bus.as_ref(),
                    &adp_dt,
                    ADAPTER,
                    "DiscoverableTimeout",
                    sec.to_variant(),
                ) {
                    st_dt.show_error("設定を変えられなかった", &err, None);
                    st_dt.schedule_rebuild();
                }
            }
        });
        group.add(&disc_to_row);

        let pair_row = adw::SwitchRow::builder()
            .title("ペアリングを受け付ける")
            .subtitle("新しい機器からのペアリング要求を許可する")
            .build();
        pair_row.set_active(adp.pairable);
        pair_row.set_sensitive(adp.powered);
        let st_p = Rc::clone(self);
        let adp_p = adp.path.clone();
        pair_row.connect_active_notify(move |row| {
            if let Some(err) = set_prop(
                st_p.bus.as_ref(),
                &adp_p,
                ADAPTER,
                "Pairable",
                row.is_active().to_variant(),
            ) {
                st_p.show_error("設定を変えられなかった", &err, None);
                st_p.schedule_rebuild();
            }
        });
        group.add(&pair_row);

        let pair_opts = timeout_options_with_current(adp.pairable_timeout);
        let pair_labels: Vec<String> = pair_opts
            .iter()
            .map(|&s| format_timeout_label(s, true))
            .collect();
        let pair_refs: Vec<&str> = pair_labels.iter().map(|s| s.as_str()).collect();
        let pair_to_row = adw::ComboRow::builder()
            .title("ペアリング受付の制限時間")
            .build();
        pair_to_row.set_model(Some(&gtk::StringList::new(&pair_refs)));
        if let Some(pos) = pair_opts.iter().position(|&s| s == adp.pairable_timeout) {
            pair_to_row.set_selected(pos as u32);
        }
        let st_pt = Rc::clone(self);
        let adp_pt = adp.path.clone();
        pair_to_row.connect_selected_notify(move |c| {
            if let Some(&sec) = pair_opts.get(c.selected() as usize) {
                if let Some(err) = set_prop(
                    st_pt.bus.as_ref(),
                    &adp_pt,
                    ADAPTER,
                    "PairableTimeout",
                    sec.to_variant(),
                ) {
                    st_pt.show_error("設定を変えられなかった", &err, None);
                    st_pt.schedule_rebuild();
                }
            }
        });
        group.add(&pair_to_row);

        let transport_labels: Vec<&str> = SCAN_TRANSPORTS.iter().map(|(_, l)| *l).collect();
        let transport_row = adw::ComboRow::builder()
            .title("スキャン方式")
            .subtitle("「近くの機器」で探すときの通信方式")
            .build();
        transport_row.set_model(Some(&gtk::StringList::new(&transport_labels)));
        let cur_transport = self.scan_transport.borrow().clone();
        if let Some(pos) = SCAN_TRANSPORTS.iter().position(|(v, _)| *v == cur_transport) {
            transport_row.set_selected(pos as u32);
        }
        let st_tr = Rc::clone(self);
        let adp_tr = adp.path.clone();
        transport_row.connect_selected_notify(move |c| {
            if let Some(&(val, _)) = SCAN_TRANSPORTS.get(c.selected() as usize) {
                *st_tr.scan_transport.borrow_mut() = val.to_string();
                let is_discovering = st_tr
                    .discovering_adapter
                    .borrow()
                    .as_deref()
                    .is_some_and(|a| a == adp_tr);
                if is_discovering {
                    let _ = set_discovery_filter(st_tr.bus.as_ref(), &adp_tr, val);
                }
            }
        });
        group.add(&transport_row);

        let unnamed_row = adw::SwitchRow::builder()
            .title("名前のない機器も検索に表示")
            .subtitle("アドレスのみ通知する Bluetooth LE 機器なども「近くの機器」に表示する")
            .build();
        unnamed_row.set_active(self.show_unnamed.get());
        let st_un = Rc::clone(self);
        unnamed_row.connect_active_notify(move |row| {
            st_un.show_unnamed.set(row.is_active());
            st_un.main_dirty.set(true);
        });
        group.add(&unnamed_row);

        group
    }

    fn adv_devices_group(self: &Rc<Self>, items: &[DeviceEntry]) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("機器ごとの詳細")
            .description("表示名の変更、信頼・ブロック・スリープ復帰、プロファイル情報")
            .build();

        let mut managed: Vec<DeviceEntry> = items
            .iter()
            .filter(|d| d.paired || d.connected || d.blocked)
            .cloned()
            .collect();
        managed.sort_by(|a, b| {
            (!a.connected)
                .cmp(&(!b.connected))
                .then_with(|| (!a.paired).cmp(&(!b.paired)))
                .then_with(|| (!a.blocked).cmp(&(!b.blocked)))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        if managed.is_empty() {
            group.add(
                &adw::ActionRow::builder()
                    .title("管理対象の機器がない")
                    .subtitle("ペアリング済み、またはブロック中の機器がここに表示される")
                    .build(),
            );
            return group;
        }

        let expanded = self.expanded_device.borrow().clone();
        for dev in managed {
            let mut parts = vec![if dev.connected { "接続中" } else { "未接続" }.to_string()];
            if let Some(pct) = dev.battery {
                parts.push(format!("電池 {pct}%"));
            }
            if dev.trusted {
                parts.push("信頼済み".to_string());
            }
            if dev.blocked {
                parts.push("ブロック中".to_string());
            }

            let exp = adw::ExpanderRow::builder()
                .title(&dev.name)
                .subtitle(&parts.join(" · "))
                .build();
            exp.add_prefix(&gtk::Image::from_icon_name(icon_for(&dev.icon)));
            if expanded.as_deref() == Some(dev.path.as_str()) {
                exp.set_expanded(true);
            }
            let st_exp = Rc::clone(self);
            let exp_path = dev.path.clone();
            exp.connect_expanded_notify(move |r| {
                if r.is_expanded() {
                    *st_exp.expanded_device.borrow_mut() = Some(exp_path.clone());
                } else if st_exp.expanded_device.borrow().as_deref() == Some(exp_path.as_str()) {
                    *st_exp.expanded_device.borrow_mut() = None;
                }
            });

            let alias_row = adw::EntryRow::builder()
                .title("表示名")
                .show_apply_button(true)
                .build();
            alias_row.set_text(&dev.alias);
            let st_al = Rc::clone(self);
            let al_path = dev.path.clone();
            let raw_name_fallback = dev.raw_name.clone();
            alias_row.connect_apply(move |entry| {
                let next = entry.text().trim().to_string();
                if let Some(err) = set_prop(
                    st_al.bus.as_ref(),
                    &al_path,
                    DEVICE,
                    "Alias",
                    next.to_variant(),
                ) {
                    st_al.show_error("名前を変えられなかった", &err, Some(&al_path));
                } else {
                    st_al.adv_dirty.set(false);
                    if next.is_empty() && !raw_name_fallback.is_empty() {
                        entry.set_text(&raw_name_fallback);
                    }
                    st_al.main_dirty.set(true);
                }
            });
            exp.add_row(&alias_row);

            let trust_row = adw::SwitchRow::builder()
                .title("自動接続を許可（信頼する）")
                .subtitle("機器側からの接続要求を確認なしで許可する")
                .build();
            trust_row.set_active(dev.trusted);
            let st_tr = Rc::clone(self);
            let tr_path = dev.path.clone();
            trust_row.connect_active_notify(move |row| {
                if let Some(err) = set_prop(
                    st_tr.bus.as_ref(),
                    &tr_path,
                    DEVICE,
                    "Trusted",
                    row.is_active().to_variant(),
                ) {
                    st_tr.show_error("設定を変えられなかった", &err, Some(&tr_path));
                    st_tr.schedule_rebuild();
                }
            });
            exp.add_row(&trust_row);

            let block_row = adw::SwitchRow::builder()
                .title("ブロックする")
                .subtitle("この機器からの接続やペアリング要求を拒否する")
                .build();
            block_row.set_active(dev.blocked);
            let st_bl = Rc::clone(self);
            let bl_path = dev.path.clone();
            block_row.connect_active_notify(move |row| {
                if let Some(err) = set_prop(
                    st_bl.bus.as_ref(),
                    &bl_path,
                    DEVICE,
                    "Blocked",
                    row.is_active().to_variant(),
                ) {
                    st_bl.show_error("設定を変えられなかった", &err, Some(&bl_path));
                    st_bl.schedule_rebuild();
                }
            });
            exp.add_row(&block_row);

            if let Some(wake) = dev.wake_allowed {
                let wake_row = adw::SwitchRow::builder()
                    .title("スリープからの復帰を許可")
                    .subtitle("この機器の操作で PC のスリープを解除する")
                    .build();
                wake_row.set_active(wake);
                let st_wk = Rc::clone(self);
                let wk_path = dev.path.clone();
                wake_row.connect_active_notify(move |row| {
                    if let Some(err) = set_prop(
                        st_wk.bus.as_ref(),
                        &wk_path,
                        DEVICE,
                        "WakeAllowed",
                        row.is_active().to_variant(),
                    ) {
                        st_wk.show_error("設定を変えられなかった", &err, Some(&wk_path));
                        st_wk.schedule_rebuild();
                    }
                });
                exp.add_row(&wake_row);
            }

            if !dev.address.is_empty() {
                let addr_type = format_address_type(&dev.address_type);
                let val = if addr_type.is_empty() {
                    dev.address.clone()
                } else {
                    format!("{} ({addr_type})", dev.address)
                };
                let r = adw::ActionRow::builder().title("アドレス").build();
                r.add_suffix(&helpers::dim_value_label(&val, true, false, None));
                exp.add_row(&r);
            }

            if !dev.raw_name.is_empty() && dev.raw_name != dev.name {
                let r = adw::ActionRow::builder().title("元の機器名").build();
                r.add_suffix(&helpers::dim_value_label(
                    &dev.raw_name,
                    true,
                    true,
                    Some(28),
                ));
                exp.add_row(&r);
            }

            if let Some(rssi) = dev.rssi {
                let r = adw::ActionRow::builder().title("電波強度 (RSSI)").build();
                r.add_suffix(&helpers::dim_value_label(
                    &format!("{rssi} dBm"),
                    false,
                    false,
                    None,
                ));
                exp.add_row(&r);
            }

            let profiles = summarize_uuids(&dev.uuids);
            if !profiles.is_empty() {
                let r = adw::ActionRow::builder()
                    .title("対応プロファイル")
                    .subtitle(&profiles.join("・"))
                    .build();
                exp.add_row(&r);
            }

            let ops_row = adw::ActionRow::builder().title("操作").build();
            let ops_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            ops_box.set_valign(gtk::Align::Center);

            if dev.paired || dev.connected {
                let conn_btn = gtk::Button::with_label(if dev.connected { "切断" } else { "接続" });
                conn_btn.add_css_class(if dev.connected {
                    "destructive-action"
                } else {
                    "suggested-action"
                });
                let st_c = Rc::clone(self);
                let dev_c = dev.clone();
                conn_btn.connect_clicked(move |btn| {
                    st_c.toggle_device_connection(btn, dev_c.clone());
                });
                ops_box.append(&conn_btn);
            }

            if dev.paired {
                let repair_btn = gtk::Button::with_label("ペアリングし直す");
                let st_rp = Rc::clone(self);
                let dev_rp = dev.clone();
                repair_btn.connect_clicked(move |_| {
                    st_rp.start_repair(dev_rp.clone());
                });
                ops_box.append(&repair_btn);
            }

            let rm_btn = gtk::Button::with_label("削除");
            rm_btn.add_css_class("flat");
            rm_btn.add_css_class("destructive-action");
            let st_rm = Rc::clone(self);
            let dev_rm = dev.clone();
            rm_btn.connect_clicked(move |_| {
                st_rm.confirm_remove_device(dev_rm.clone());
            });
            ops_box.append(&rm_btn);

            ops_row.add_suffix(&ops_box);
            exp.add_row(&ops_row);

            group.add(&exp);
        }

        group
    }

    fn adv_maintenance_group(
        self: &Rc<Self>,
        selected: Option<&AdapterInfo>,
        items: &[DeviceEntry],
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("メンテナンスとシステム構成")
            .build();

        if let Some(adp) = selected {
            let cached: Vec<String> = items
                .iter()
                .filter(|d| !d.paired && !d.connected && !d.blocked)
                .map(|d| d.path.clone())
                .collect();
            if !cached.is_empty() {
                let count = cached.len();
                let clear_row = adw::ActionRow::builder()
                    .title("検出キャッシュを消去")
                    .subtitle(&format!("{count} 件の未ペアリング機器情報を削除する"))
                    .build();
                let clear_btn = gtk::Button::with_label("消去");
                clear_btn.set_valign(gtk::Align::Center);
                let st_cl = Rc::clone(self);
                let adp_path = adp.path.clone();
                clear_btn.connect_clicked(move |_| {
                    let Some(bus) = st_cl.bus.as_ref() else {
                        st_cl.show_error("消去できなかった", "システムバスに接続できない", None);
                        return;
                    };
                    let mut last_err: Option<String> = None;
                    for p in &cached {
                        let Ok(obj) = glib::variant::ObjectPath::try_from(p.as_str()) else {
                            continue;
                        };
                        if let Err(err) = bus.call_sync(
                            Some(BLUEZ),
                            &adp_path,
                            ADAPTER,
                            "RemoveDevice",
                            Some(&(obj,).to_variant()),
                            None,
                            gio::DBusCallFlags::NONE,
                            5000,
                            gio::Cancellable::NONE,
                        ) {
                            let (name, msg) = helpers::dbus_error_parts(&err);
                            if name != "org.bluez.Error.DoesNotExist" {
                                last_err = Some(msg);
                            }
                        }
                    }
                    if let Some(err) = last_err {
                        st_cl.show_error("一部のキャッシュを消去できなかった", &err, None);
                    }
                    st_cl.schedule_rebuild();
                });
                clear_row.add_suffix(&clear_btn);
                group.add(&clear_row);
            }
        }

        let sys_exp = adw::ExpanderRow::builder()
            .title("システム構成")
            .subtitle("Ringo 設定と常駐エージェントの状態")
            .build();

        let conf = fs::read_to_string(MAIN_CONF_PATH)
            .ok()
            .map(|s| parse_bluetooth_main_conf(&s))
            .unwrap_or_default();

        let mode_row = adw::ActionRow::builder().title("コントローラモード").build();
        let mode_text = conf
            .controller_mode
            .as_deref()
            .map(format_controller_mode)
            .unwrap_or("既定");
        mode_row.add_suffix(&helpers::dim_value_label(mode_text, false, false, None));
        sys_exp.add_row(&mode_row);

        let auto_row = adw::ActionRow::builder()
            .title("起動時の自動有効化")
            .build();
        let auto_text = match conf.auto_enable {
            Some(true) => "有効",
            Some(false) => "無効",
            None => "既定（有効）",
        };
        auto_row.add_suffix(&helpers::dim_value_label(auto_text, false, false, None));
        sys_exp.add_row(&auto_row);

        if let Some(fc) = conf.fast_connectable {
            let r = adw::ActionRow::builder()
                .title("高速再接続 (FastConnectable)")
                .build();
            r.add_suffix(&helpers::dim_value_label(
                if fc { "有効" } else { "無効" },
                false,
                false,
                None,
            ));
            sys_exp.add_row(&r);
        }

        if let Some(ref privacy) = conf.privacy {
            let r = adw::ActionRow::builder()
                .title("プライバシー (Privacy)")
                .build();
            r.add_suffix(&helpers::dim_value_label(privacy, false, false, None));
            sys_exp.add_row(&r);
        }

        if let Some(exp_flag) = conf.experimental {
            let r = adw::ActionRow::builder()
                .title("実験的機能 (Experimental)")
                .build();
            r.add_suffix(&helpers::dim_value_label(
                if exp_flag { "有効" } else { "無効" },
                false,
                false,
                None,
            ));
            sys_exp.add_row(&r);
        }

        let agent_row = adw::ActionRow::builder()
            .title("ペアリング応答エージェント")
            .subtitle("bluetooth-tray.service")
            .build();
        agent_row.add_suffix(&helpers::dim_value_label(
            bluetooth_tray_status(),
            false,
            false,
            None,
        ));
        sys_exp.add_row(&agent_row);

        group.add(&sys_exp);
        group
    }

    fn orphan_row(self: &Rc<Self>, dev: DeviceEntry) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(&dev.name)
            .subtitle(ORPHAN_SUBTITLE)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(icon_for(&dev.icon)));
        let button = gtk::Button::with_label("ペアリングし直す");
        button.set_valign(gtk::Align::Center);
        button.add_css_class("suggested-action");
        let st = Rc::clone(self);
        let dev_cb = dev.clone();
        button.connect_clicked(move |_| st.start_repair(dev_cb.clone()));
        let remove_btn = gtk::Button::from_icon_name("user-trash-symbolic");
        remove_btn.set_valign(gtk::Align::Center);
        remove_btn.add_css_class("flat");
        remove_btn.set_tooltip_text(Some("ペアリングを解除"));
        let st_rm = Rc::clone(self);
        let dev_rm = dev.clone();
        remove_btn.connect_clicked(move |_| st_rm.confirm_remove_device(dev_rm.clone()));

        row.add_suffix(&button);
        row.add_suffix(&remove_btn);
        self.register_row(&dev.path, &row, &button);
        row
    }

    fn register_row(&self, path: &str, row: &adw::ActionRow, button: &gtk::Button) {
        self.rows
            .borrow_mut()
            .insert(path.to_string(), (row.clone(), button.clone()));
        self.shown.borrow_mut().insert(path.to_string());
        if self.fallback.borrow().is_none() {
            *self.fallback.borrow_mut() = Some(row.clone().upcast::<gtk::Widget>());
        }
    }

    fn focus_key(&self) -> Option<FocusKey> {
        let root = self.root.root()?;
        let mut widget = root.focus();
        let self_widget = self.root.clone().upcast::<gtk::Widget>();
        while let Some(w) = widget {
            if w == self_widget {
                break;
            }
            for (path, (row, btn)) in self.rows.borrow().iter() {
                if &w == btn.upcast_ref::<gtk::Widget>() {
                    let lbl = btn.label().map(|s| s.to_string()).unwrap_or_default();
                    return Some(FocusKey::Button(path.clone(), lbl));
                }
                if &w == row.upcast_ref::<gtk::Widget>() {
                    return Some(FocusKey::Row(path.clone()));
                }
            }
            for (&name, fixed_w) in self.fixed.borrow().iter() {
                if &w == fixed_w {
                    return Some(FocusKey::Fixed(name));
                }
            }
            widget = w.parent();
        }
        None
    }

    fn grab(&self, key: &FocusKey) {
        let Some(root) = self.root.root().and_downcast::<adw::ApplicationWindow>() else {
            return;
        };
        if root.visible_dialog().is_some() {
            return;
        }
        let mut settled = true;
        let mut target: Option<gtk::Widget> = None;

        match key {
            FocusKey::Fixed(name) => {
                target = self.fixed.borrow().get(name).cloned();
            }
            FocusKey::Button(path, _) | FocusKey::Row(path) | FocusKey::Device(path) => {
                if let Some((row, btn)) = self.rows.borrow().get(path) {
                    target = Some(row.clone().upcast::<gtk::Widget>());
                    let ok = match key {
                        FocusKey::Button(_, want_lbl) => {
                            btn.label().is_some_and(|l| l.as_str() == want_lbl)
                        }
                        FocusKey::Device(_) => !btn.has_css_class("destructive-action"),
                        _ => false,
                    };
                    if ok {
                        if btn.is_sensitive() {
                            target = Some(btn.clone().upcast::<gtk::Widget>());
                        } else {
                            settled = false;
                        }
                    }
                } else {
                    settled = false;
                }
            }
        }

        if target.is_none() {
            target = self.fallback.borrow().clone();
        }
        if let Some(t) = target {
            t.grab_focus();
            if !settled {
                *self.pending_focus.borrow_mut() = Some((key.clone(), t));
            }
        }
    }

    fn connect_failed(
        self: &Rc<Self>,
        dev: DeviceEntry,
        error_name: &str,
        message: &str,
        after_repair: bool,
    ) {
        let problem = connect_problem(error_name, message);
        let lead = if after_repair {
            "ペアリングはし直せた。\n\n"
        } else {
            ""
        };
        let dialog = adw::AlertDialog::builder().heading("接続できなかった").build();

        if problem == "key" {
            dialog.set_body(&format!(
                "{lead}{} は、この PC とのペアリング情報を失っている。ほかの Mac や iPad などとペアリングし直すと起きる。\n\n「ペアリングし直す」で、この PC 側の古い情報を消してから組み直す。",
                dev.name
            ));
            dialog.add_response("cancel", "キャンセル");
            dialog.add_response("repair", "ペアリングし直す");
            dialog.set_response_appearance("repair", adw::ResponseAppearance::Suggested);
            dialog.set_default_response(Some("repair"));
            dialog.set_close_response("cancel");
        } else {
            let mut body = match problem {
                "unreachable" => format!(
                    "{} に届かなかった。電源が入っているか、近くにあるか、ほかの Mac や iPad とつながっていないかを確かめる。",
                    dev.name
                ),
                "busy" => format!(
                    "{} はほかの接続の途中だった。少し待ってから、もう一度「接続」を押す。",
                    dev.name
                ),
                "not-ready" => {
                    "Bluetooth が切れていた。上の「Bluetooth」を入れてから、もう一度試す。"
                        .to_string()
                }
                _ => format!("{} とつなごうとして、次のエラーになった。\n\n{message}", dev.name),
            };
            dialog.add_response("ok", "閉じる");
            dialog.set_default_response(Some("ok"));
            dialog.set_close_response("ok");
            if after_repair {
                dialog.add_response("connect", "もう一度接続");
                dialog.set_response_appearance("connect", adw::ResponseAppearance::Suggested);
                dialog.set_default_response(Some("connect"));
            } else if problem.is_empty() || problem == "unreachable" {
                body.push_str(
                    "\n\n電源が入っていて近くにあるのにつながらないときは、ペアリングし直す。",
                );
                dialog.add_response("repair", "ペアリングし直す");
            }
            dialog.set_body(&format!("{lead}{body}"));
        }

        let st = Rc::clone(self);
        let path_cb = dev.path.clone();
        self.present_dialog(dialog, Some(path_cb.clone()), Some(move |response: &str| {
            if response == "repair" {
                st.start_repair(dev.clone());
            } else if response == "connect" {
                st.connect_again(&path_cb);
            }
        }));
    }

    fn connect_again(&self, path: &str) {
        let maybe_btn = self
            .rows
            .borrow()
            .get(path)
            .map(|(_, btn)| btn.clone());
        if let Some(button) = maybe_btn {
            if button.label().is_some_and(|l| l.as_str() == "接続") && button.is_sensitive() {
                button.grab_focus();
                button.emit_clicked();
            }
        }
    }

    fn start_repair(self: &Rc<Self>, dev: DeviceEntry) {
        if self.repair.borrow().is_some() {
            return;
        }
        let Some(bus) = self.bus.clone() else {
            self.show_error(
                "ペアリングし直せなかった",
                "システムバスに接続できない",
                Some(&dev.path),
            );
            return;
        };

        let status = app_common::make_label("", "", true, false, false);
        status.set_justify(gtk::Justification::Center);
        let box_w = gtk::Box::new(gtk::Orientation::Vertical, 12);
        box_w.set_focusable(true);
        let spinner = adw::Spinner::new();
        spinner.set_size_request(32, 32);
        box_w.append(&spinner);
        box_w.append(&status);

        let dialog = adw::AlertDialog::builder()
            .heading("ペアリングし直している")
            .extra_child(&box_w)
            .build();
        dialog.add_response("cancel", "キャンセル");
        dialog.set_close_response("cancel");

        let dlg_weak = dialog.downgrade();
        let box_weak = box_w.downgrade();
        box_w.connect_map(move |_| {
            let dlg_w = dlg_weak.clone();
            let b_w = box_weak.clone();
            glib::idle_add_local_once(move || {
                if let (Some(d), Some(b)) = (dlg_w.upgrade(), b_w.upgrade()) {
                    adw::prelude::AdwDialogExt::set_focus(&d, Some(&b));
                }
            });
        });

        let st_cancel = Rc::clone(self);
        dialog.connect_response(None, move |_, _| st_cancel.cancel_repair());

        let status_stage = status;
        let dlg_stage = dialog.clone();
        let dev_name_stage = dev.name.clone();
        let on_stage = Box::new(move |stage: &str| {
            status_stage.set_label(&repair_stage_text(stage, &dev_name_stage));
            if let Some(hint) = repair_hint_text(stage, &dev_name_stage) {
                dlg_stage.set_body(&hint);
            }
        });

        let session_holder: Rc<RefCell<Option<Rc<RepairSession>>>> = Rc::new(RefCell::new(None));
        let st_done = Rc::clone(self);
        let dev_done = dev.clone();
        let holder_done = Rc::clone(&session_holder);
        let on_done = Box::new(move |stage: &str, err_name: &str, msg: &str| {
            if let Some(rep) = holder_done.borrow_mut().take() {
                st_done.repair_done(&rep, dev_done.clone(), stage, err_name, msg);
            }
        });

        let st_other = Rc::clone(self);
        let others_running = Box::new(move || st_other.repair.borrow().is_some());

        let session = Rc::new(RepairSession {
            bus,
            adapter: dev.adapter.clone(),
            path: dev.path.clone(),
            address: dev.address.to_ascii_uppercase(),
            stage: RefCell::new(String::new()),
            finished: Cell::new(false),
            started: Cell::new(false),
            discovering: Cell::new(false),
            found: RefCell::new(None),
            pairing: Cell::new(false),
            paired: Cell::new(false),
            timeout_id: RefCell::new(None),
            subscriptions: RefCell::new(Vec::new()),
            on_stage,
            on_done,
            others_running,
        });

        *session_holder.borrow_mut() = Some(Rc::clone(&session));
        *self.repair.borrow_mut() = Some(Rc::clone(&session));
        *self.repair_dialog.borrow_mut() = Some(dialog.clone());

        (session.on_stage)("remove");
        self.present_dialog::<fn(&str)>(dialog, Some(dev.path.clone()), None);
        session.start();
    }

    fn cancel_repair(&self) {
        if let Some(rep) = self.repair.borrow().as_ref().cloned() {
            *self.repair_dialog.borrow_mut() = None;
            rep.cancel();
        }
    }

    fn repair_done(
        self: &Rc<Self>,
        repair: &Rc<RepairSession>,
        dev: DeviceEntry,
        stage: &str,
        error_name: &str,
        message: &str,
    ) {
        let same = self
            .repair
            .borrow()
            .as_ref()
            .is_some_and(|cur| Rc::ptr_eq(cur, repair));
        if !same {
            return;
        }
        *self.repair.borrow_mut() = None;
        if let Some(dlg) = self.repair_dialog.borrow_mut().take() {
            dlg.force_close();
        }
        if repair.is_paired() {
            self.orphans.borrow_mut().remove(&dev.path);
        } else {
            self.orphans.borrow_mut().insert(dev.path.clone(), dev.clone());
        }
        self.schedule_rebuild();

        if stage == "done" || stage == "cancelled" {
            return;
        }
        if stage == "connect" {
            self.connect_failed(dev, error_name, message, true);
            return;
        }

        let mut body = if stage == "not-found" {
            format!(
                "{} 秒待っても見つからなかった。{}その後で、もう一度試す。",
                DISCOVERY_TIMEOUT_MS / 1000,
                repair_find_text(&dev.name)
            )
        } else if stage == "pair" {
            pair_problem_text(error_name, &dev.name, message)
        } else {
            message.to_string()
        };
        if stage != "remove" {
            body.push_str("\n\n");
            body.push_str(ORPHAN_NOTE);
        }

        let failed = adw::AlertDialog::builder()
            .heading("ペアリングし直せなかった")
            .body(&body)
            .build();
        failed.add_response("ok", "閉じる");
        failed.set_close_response("ok");
        if error_name != "org.bluez.Error.NotReady" {
            failed.add_response("retry", "もう一度");
            failed.set_response_appearance("retry", adw::ResponseAppearance::Suggested);
            failed.set_default_response(Some("retry"));
        }
        let st_retry = Rc::clone(self);
        let dev_retry = dev.clone();
        self.present_dialog(failed, Some(dev.path), Some(move |resp: &str| {
            if resp == "retry" {
                st_retry.start_repair(dev_retry.clone());
            }
        }));
    }

    fn present_dialog<F>(
        self: &Rc<Self>,
        dialog: adw::AlertDialog,
        path: Option<String>,
        on_response: Option<F>,
    ) where
        F: Fn(&str) + 'static,
    {
        let Some(window) = self.root.root().and_downcast::<adw::ApplicationWindow>() else {
            return;
        };
        if let Some(cb) = on_response {
            dialog.connect_response(None, move |_, resp| cb(resp));
        }
        if let Some(p) = path {
            let st = Rc::clone(self);
            dialog.connect_closed(move |_| {
                let st_inner = Rc::clone(&st);
                let p_inner = p.clone();
                glib::idle_add_local_once(move || st_inner.grab(&FocusKey::Device(p_inner)));
            });
        }
        dialog.present(Some(&window));
    }

    fn show_error(self: &Rc<Self>, heading: &str, body: &str, path: Option<&str>) {
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .build();
        dialog.add_response("ok", "閉じる");
        self.present_dialog::<fn(&str)>(dialog, path.map(|s| s.to_string()), None);
    }
}

pub fn build_bluetooth_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_vexpand(true);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);

    let main_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_slot.set_vexpand(true);
    let adv_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    adv_slot.set_vexpand(true);

    stack.add_named(&main_slot, Some("main"));
    stack.add_named(&adv_slot, Some("advanced"));
    stack.set_visible_child_name("main");
    root.append(&stack);

    let bus = dedicated_system_bus();
    let state = Rc::new(BluetoothState {
        root: root.clone(),
        stack,
        main_slot,
        adv_slot,
        bus: bus.clone(),
        page: RefCell::new(None),
        adv_page_box: RefCell::new(None),
        rebuild_id: RefCell::new(None),
        repair: RefCell::new(None),
        repair_dialog: RefCell::new(None),
        orphans: RefCell::new(HashMap::new()),
        shown: RefCell::new(HashSet::new()),
        rows: RefCell::new(HashMap::new()),
        fixed: RefCell::new(HashMap::new()),
        fallback: RefCell::new(None),
        pending_focus: RefCell::new(None),
        discovering_adapter: RefCell::new(None),
        discovery_timer: RefCell::new(None),
        selected_adapter: RefCell::new(None),
        scan_transport: RefCell::new("auto".to_string()),
        show_unnamed: Cell::new(false),
        expanded_device: RefCell::new(None),
        main_dirty: Cell::new(false),
        adv_dirty: Cell::new(false),
    });

    state.build_main();

    let subscriptions: Rc<RefCell<Vec<gio::SignalSubscriptionId>>> =
        Rc::new(RefCell::new(Vec::new()));
    if let Some(bus_conn) = &bus {
        for signal in ["InterfacesAdded", "InterfacesRemoved"] {
            let st = Rc::clone(&state);
            let id = bus_conn.signal_subscribe(
                Some(BLUEZ),
                Some(OBJECT_MANAGER),
                Some(signal),
                Some("/"),
                None,
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, sig_name, params| {
                    let Some(path) = params.child_value(0).get::<glib::variant::ObjectPath>() else {
                        return;
                    };
                    let p = path.to_string();
                    if sig_name == "InterfacesAdded" {
                        let Some(ifaces) = params.child_value(1).get::<InterfaceMap>() else {
                            return;
                        };
                        let dev_paired = ifaces.get(DEVICE).is_some_and(|d| prop_bool(d, "Paired"));
                        let discovering = st.discovering_adapter.borrow().is_some();
                        if ifaces.contains_key(ADAPTER)
                            || st.shown.borrow().contains(&p)
                            || dev_paired
                            || (discovering && ifaces.contains_key(DEVICE))
                        {
                            st.schedule_rebuild();
                        }
                    } else if st.shown.borrow().contains(&p) {
                        st.schedule_rebuild();
                    }
                },
            );
            subscriptions.borrow_mut().push(id);
        }

        let st_prop = Rc::clone(&state);
        let prop_id = bus_conn.signal_subscribe(
            Some(BLUEZ),
            Some(PROPS),
            Some("PropertiesChanged"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, path, _, _, params| {
                let Some(iface) = params.child_value(0).get::<String>() else {
                    return;
                };
                let shown = shown_keys(&iface);
                if shown.is_empty() {
                    return;
                }
                let mut hit = false;
                let mut paired_hit = false;
                if let Some(changed) = params.child_value(1).get::<PropMap>() {
                    for k in changed.keys() {
                        if shown.contains(&k.as_str()) {
                            hit = true;
                            if k == "Paired" {
                                paired_hit = true;
                            }
                        }
                    }
                }
                if let Some(invalidated) = params.child_value(2).get::<Vec<String>>() {
                    for k in invalidated {
                        if shown.contains(&k.as_str()) {
                            hit = true;
                            if k == "Paired" {
                                paired_hit = true;
                            }
                        }
                    }
                }
                if !hit {
                    return;
                }
                if iface == ADAPTER || paired_hit || st_prop.shown.borrow().contains(path) {
                    st_prop.schedule_rebuild();
                }
            },
        );
        subscriptions.borrow_mut().push(prop_id);
    }

    root.connect_unrealize(clone!(
        #[strong]
        state,
        #[strong]
        subscriptions,
        move |_| {
            state.stop_discovery();
            state.cancel_repair();
            if let Some(bus_conn) = &state.bus {
                for id in subscriptions.borrow_mut().drain(..) {
                    bus_conn.signal_unsubscribe(id);
                }
            }
        }
    ));

    root
}
