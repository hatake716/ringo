//! System telemetry, V4L2 privacy probe, UPower, BlueZ, NetworkManager, Rfkill, and backlight control.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::rc::Rc;

use gio::prelude::*;

use crate::i18n::tr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryInfo {
    pub percentage: i32,
    pub is_charging: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub name: String,
    pub device_type: String,
    pub percentage: Option<i32>,
    pub icon: String,
    pub address: String,
    pub dbus_path: Option<String>,
    pub connected: bool,
    pub is_bluetooth: bool,
}

#[derive(Debug, Clone)]
pub struct DiscoveredBtDevice {
    pub name: String,
    pub address: String,
    pub dbus_path: String,
    pub paired: bool,
    pub connected: bool,
    pub icon: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WifiInfo {
    pub available: bool,
    pub enabled: bool,
    pub connected: bool,
    pub ssid: Option<String>,
    pub signal: i32,
    pub hotspot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedWifiNetwork {
    pub uuid: String,
    pub path: String,
    pub ssid: String,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiAccessPoint {
    pub ssid: String,
    pub signal: i32,
    pub secure: bool,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct MountedDrive {
    pub name: String,
    pub path: String,
    pub space: String,
    pub can_eject: bool,
    pub mount: gio::Mount,
}

#[derive(Debug, Clone)]
struct BacklightDevice {
    name: String,
    max: u32,
}

struct SystemInner {
    session_bus: Option<gio::DBusConnection>,
    system_bus: Option<gio::DBusConnection>,
    subs: Vec<gio::SignalSubscriptionId>,
    destroyed: bool,

    // CPU & Net
    last_cpu_total: u64,
    last_cpu_idle: u64,
    cpu_usage: i32,
    last_net_rx: Option<u64>,
    last_net_tx: Option<u64>,
    last_net_stamp_s: f64,
    net_rx_rate: f64,
    net_tx_rate: f64,

    // Privacy
    v4l_in_use: bool,
    v4l_probing: bool,
    dev_monitor: Option<gio::FileMonitor>,
    cam_refresh_id: Option<glib::SourceId>,

    // UPower
    display_battery: Option<BatteryInfo>,
    upower_accessories: Vec<DeviceEntry>,
    upower_refreshing: bool,

    // BlueZ
    bt_adapter_path: Option<Option<String>>,
    bt_powered: bool,
    bt_powered_refreshing: bool,
    bluez_cache: Vec<DeviceEntry>,
    bluez_refreshing: bool,
    bt_discovered_cache: Vec<DiscoveredBtDevice>,
    bt_discovered_refreshing: bool,

    // Rfkill / Brightness
    airplane_mode: bool,
    backlight: Option<Option<BacklightDevice>>,
    logind_path: Option<Option<String>>,
    gsd_brightness: Option<i32>,

    // NetworkManager
    nm_wifi_dev_path: Option<String>,
    wifi_info: WifiInfo,
    active_ap_freq: u32,
    saved_wifi: Vec<SavedWifiNetwork>,
    wifi_aps: Vec<WifiAccessPoint>,
    nm_refreshing: bool,

    // Callbacks
    on_wifi_changed: Option<Rc<dyn Fn()>>,
    on_battery_changed: Option<Rc<dyn Fn()>>,
    on_v4l_changed: Option<Rc<dyn Fn(bool)>>,
}

#[derive(Clone)]
pub struct SystemBackend {
    inner: Rc<RefCell<SystemInner>>,
}

impl SystemBackend {
    pub fn new() -> Self {
        let session_bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok();
        let system_bus = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok();
        let backend = Self {
            inner: Rc::new(RefCell::new(SystemInner {
                session_bus,
                system_bus,
                subs: Vec::new(),
                destroyed: false,
                last_cpu_total: 0,
                last_cpu_idle: 0,
                cpu_usage: 0,
                last_net_rx: None,
                last_net_tx: None,
                last_net_stamp_s: 0.0,
                net_rx_rate: 0.0,
                net_tx_rate: 0.0,
                v4l_in_use: false,
                v4l_probing: false,
                dev_monitor: None,
                cam_refresh_id: None,
                display_battery: None,
                upower_accessories: Vec::new(),
                upower_refreshing: false,
                bt_adapter_path: None,
                bt_powered: false,
                bt_powered_refreshing: false,
                bluez_cache: Vec::new(),
                bluez_refreshing: false,
                bt_discovered_cache: Vec::new(),
                bt_discovered_refreshing: false,
                airplane_mode: false,
                backlight: None,
                logind_path: None,
                gsd_brightness: None,
                nm_wifi_dev_path: None,
                wifi_info: WifiInfo::default(),
                active_ap_freq: 0,
                saved_wifi: Vec::new(),
                wifi_aps: Vec::new(),
                nm_refreshing: false,
                on_wifi_changed: None,
                on_battery_changed: None,
                on_v4l_changed: None,
            })),
        };
        backend.init_watchers();
        backend
    }

    pub fn set_on_wifi_changed<F: Fn() + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_wifi_changed = Some(Rc::new(cb));
    }

    pub fn set_on_battery_changed<F: Fn() + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_battery_changed = Some(Rc::new(cb));
    }

    pub fn set_on_v4l_changed<F: Fn(bool) + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_v4l_changed = Some(Rc::new(cb));
    }

    pub fn destroy(&self) {
        let mut st = self.inner.borrow_mut();
        st.destroyed = true;
        if let Some(id) = st.cam_refresh_id.take() {
            crate::remove_source_if_present(id);
        }
        if let Some(mon) = st.dev_monitor.take() {
            mon.cancel();
        }
        let subs: Vec<_> = st.subs.drain(..).collect();
        if let Some(ref bus) = st.system_bus {
            for id in subs {
                bus.signal_unsubscribe(id);
            }
        }
        st.on_wifi_changed = None;
        st.on_battery_changed = None;
        st.on_v4l_changed = None;
    }

    fn init_watchers(&self) {
        self.start_v4l_monitor();
        self.refresh_upower();
        self.refresh_rfkill();
        self.refresh_nm_async();
        self.subscribe_system_signals();
    }

    fn subscribe_system_signals(&self) {
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            return;
        };
        let b1 = self.clone();
        let nm_sub = bus.signal_subscribe(
            Some("org.freedesktop.NetworkManager"),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            Some("/org/freedesktop/NetworkManager"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| {
                if !b1.inner.borrow().destroyed {
                    b1.refresh_nm_async();
                }
            },
        );
        let b2 = self.clone();
        let up_sub = bus.signal_subscribe(
            Some("org.freedesktop.UPower"),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| {
                if !b2.inner.borrow().destroyed {
                    b2.refresh_upower();
                }
            },
        );
        let mut st = self.inner.borrow_mut();
        st.subs.push(nm_sub);
        st.subs.push(up_sub);
    }

    // ---- Metrics ----

    pub fn sample_usage(&self) {
        self.update_cpu_usage();
        self.update_net_usage();
    }

    fn update_cpu_usage(&self) {
        let Ok(contents) = fs::read_to_string("/proc/stat") else {
            return;
        };
        if let Some((total, idle)) = contents
            .lines()
            .find(|l| l.starts_with("cpu "))
            .and_then(parse_proc_stat_cpu)
        {
            let mut st = self.inner.borrow_mut();
            let total_delta = total.saturating_sub(st.last_cpu_total);
            let idle_delta = idle.saturating_sub(st.last_cpu_idle);
            if total_delta > 0 {
                st.cpu_usage = (((total_delta.saturating_sub(idle_delta)) as f64
                    / total_delta as f64)
                    * 100.0)
                    .round() as i32;
            }
            st.last_cpu_total = total;
            st.last_cpu_idle = idle;
        }
    }

    pub fn cpu_usage(&self) -> i32 {
        self.inner.borrow().cpu_usage
    }

    fn update_net_usage(&self) {
        let Ok(contents) = fs::read_to_string("/proc/net/dev") else {
            return;
        };
        let (rx, tx) = parse_proc_net_dev(&contents);
        let now = glib::monotonic_time() as f64 / 1_000_000.0;
        let mut st = self.inner.borrow_mut();
        if let (Some(prev_rx), Some(prev_tx)) = (st.last_net_rx, st.last_net_tx) {
            let dt = now - st.last_net_stamp_s;
            if dt > 0.0 {
                st.net_rx_rate = ((rx.saturating_sub(prev_rx)) as f64 / dt).max(0.0);
                st.net_tx_rate = ((tx.saturating_sub(prev_tx)) as f64 / dt).max(0.0);
            }
        }
        st.last_net_rx = Some(rx);
        st.last_net_tx = Some(tx);
        st.last_net_stamp_s = now;
    }

    pub fn net_down_rate(&self) -> f64 {
        self.inner.borrow().net_rx_rate
    }

    pub fn net_up_rate(&self) -> f64 {
        self.inner.borrow().net_tx_rate
    }

    pub fn net_down_label(&self) -> String {
        format_rate(self.inner.borrow().net_rx_rate)
    }

    pub fn net_up_label(&self) -> String {
        format_rate(self.inner.borrow().net_tx_rate)
    }

    pub fn ram_usage(&self) -> i32 {
        let Ok(contents) = fs::read_to_string("/proc/meminfo") else {
            return 0;
        };
        parse_meminfo(&contents).0
    }

    pub fn swap_usage(&self) -> i32 {
        let Ok(contents) = fs::read_to_string("/proc/meminfo") else {
            return 0;
        };
        parse_meminfo(&contents).1
    }

    pub fn disk_usage(&self) -> i32 {
        let Ok(c_root) = CString::new("/") else {
            return 0;
        };
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_root.as_ptr(), &mut stat) };
        if rc != 0 || stat.f_blocks == 0 {
            return 0;
        }
        let total = stat.f_blocks as f64;
        let avail = stat.f_bavail as f64;
        let used = (total - avail).max(0.0);
        ((used / total) * 100.0).round() as i32
    }

    // ---- Camera V4L2 privacy ----

    pub fn is_v4l_camera_in_use(&self) -> bool {
        self.inner.borrow().v4l_in_use
    }

    fn start_v4l_monitor(&self) {
        let dev_dir = gio::File::for_path("/dev");
        if let Ok(mon) = dev_dir.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        {
            let b = self.clone();
            mon.connect_changed(move |_, file, _, _| {
                if b.inner.borrow().destroyed {
                    return;
                }
                let name = file
                    .basename()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if name.starts_with("video") {
                    b.schedule_v4l_probe();
                }
            });
            self.inner.borrow_mut().dev_monitor = Some(mon);
        }
        self.schedule_v4l_probe();
    }

    pub fn schedule_v4l_probe(&self) {
        let mut st = self.inner.borrow_mut();
        if st.destroyed || st.cam_refresh_id.is_some() || st.v4l_probing {
            return;
        }
        let b = self.clone();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
            {
                let mut st = b.inner.borrow_mut();
                st.cam_refresh_id = None;
                if st.destroyed {
                    return;
                }
                st.v4l_probing = true;
            }
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(probe_v4l2_camera_in_use).await;
                let update = {
                    let mut st = b.inner.borrow_mut();
                    st.v4l_probing = false;
                    let Ok(in_use) = result else { return };
                    if st.destroyed || st.v4l_in_use == in_use {
                        return;
                    }
                    st.v4l_in_use = in_use;
                    (st.on_v4l_changed.clone(), in_use)
                };
                if let (Some(cb), in_use) = update {
                    cb(in_use);
                }
            });
        });
        st.cam_refresh_id = Some(id);
    }

    // ---- Battery & UPower ----

    pub fn battery_info(&self) -> Option<BatteryInfo> {
        self.refresh_upower();
        self.inner.borrow().display_battery.clone()
    }

    pub fn refresh_upower(&self) {
        let bus = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.upower_refreshing {
                return;
            }
            let Some(bus) = st.system_bus.clone() else {
                return;
            };
            st.upower_refreshing = true;
            bus
        };

        let b = self.clone();
        let bus_for_cb = bus.clone();
        bus.call(
            Some("org.freedesktop.UPower"),
            "/org/freedesktop/UPower",
            "org.freedesktop.UPower",
            "GetDisplayDevice",
            None,
            Some(glib::VariantTy::new("(o)").unwrap()),
            gio::DBusCallFlags::NONE,
            1500,
            gio::Cancellable::NONE,
            move |res| {
                if b.inner.borrow().destroyed {
                    return;
                }
                if let Ok(reply) = res {
                    if let Some((path,)) = reply.get::<(glib::variant::ObjectPath,)>() {
                        let b2 = b.clone();
                        read_upower_device(&bus_for_cb, path.as_str(), move |props| {
                            let info = props.and_then(|p| {
                                let present = p.get("IsPresent")?.get::<bool>()?;
                                if !present {
                                    return None;
                                }
                                let pct = p.get("Percentage")?.get::<f64>()?;
                                if !pct.is_finite() {
                                    return None;
                                }
                                let state = p.get("State").and_then(|v| v.get::<u32>()).unwrap_or(0);
                                Some(BatteryInfo {
                                    percentage: pct.round() as i32,
                                    is_charging: matches!(state, 1 | 4 | 5),
                                })
                            });
                            let changed = {
                                let mut st = b2.inner.borrow_mut();
                                let c = st.display_battery != info;
                                st.display_battery = info;
                                c
                            };
                            if changed {
                                let cb = b2.inner.borrow().on_battery_changed.clone();
                                if let Some(cb) = cb {
                                    cb();
                                }
                            }
                        });
                    }
                }
            },
        );

        let bus2 = self.inner.borrow().system_bus.clone();
        if let Some(bus2) = bus2 {
            let b3 = self.clone();
            let bus2_cb = bus2.clone();
            bus2.call(
                Some("org.freedesktop.UPower"),
                "/org/freedesktop/UPower",
                "org.freedesktop.UPower",
                "EnumerateDevices",
                None,
                Some(glib::VariantTy::new("(ao)").unwrap()),
                gio::DBusCallFlags::NONE,
                1500,
                gio::Cancellable::NONE,
                move |res| {
                    if b3.inner.borrow().destroyed {
                        b3.inner.borrow_mut().upower_refreshing = false;
                        return;
                    }
                    let paths = res
                        .ok()
                        .and_then(|r| r.get::<(Vec<glib::variant::ObjectPath>,)>())
                        .map(|(v,)| v)
                        .unwrap_or_default();
                    if paths.is_empty() {
                        let mut st = b3.inner.borrow_mut();
                        st.upower_accessories.clear();
                        st.upower_refreshing = false;
                        return;
                    }
                    let acc = Rc::new(RefCell::new(Vec::new()));
                    let rem = Rc::new(RefCell::new(paths.len()));
                    for p in paths {
                        let path_str = p.to_string();
                        let path_for_cb = path_str.clone();
                        let acc_c = acc.clone();
                        let rem_c = rem.clone();
                        let b4 = b3.clone();
                        read_upower_device(&bus2_cb, &path_str, move |props| {
                            if let Some(props) = props {
                                let kind = props
                                    .get("Type")
                                    .and_then(|v| v.get::<u32>())
                                    .unwrap_or(0);
                                let skip_bat = kind == 2
                                    && (path_for_cb.contains("battery_BAT")
                                        || path_for_cb.contains("DisplayDevice"));
                                if !skip_bat && matches!(kind, 2 | 5 | 6 | 11 | 12 | 13) {
                                    let (dtype, icon) = match kind {
                                        5 => (tr("Mouse"), "input-mouse-symbolic"),
                                        6 => (tr("Keyboard"), "input-keyboard-symbolic"),
                                        11 | 12 => (tr("Audio Device"), "audio-headset-symbolic"),
                                        13 => (tr("Tablet"), "input-tablet-symbolic"),
                                        _ => (tr("Battery"), "battery-symbolic"),
                                    };
                                    let model = props
                                        .get("Model")
                                        .and_then(|v| v.str())
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .unwrap_or_else(|| tr("Wireless Device"));
                                    let pct = props
                                        .get("Percentage")
                                        .and_then(|v| v.get::<f64>())
                                        .filter(|f| f.is_finite())
                                        .map(|f| f.round() as i32);
                                    acc_c.borrow_mut().push(DeviceEntry {
                                        name: model.clone(),
                                        device_type: dtype,
                                        percentage: pct,
                                        icon: icon.to_string(),
                                        address: model,
                                        dbus_path: None,
                                        connected: false,
                                        is_bluetooth: false,
                                    });
                                }
                            }
                            let mut left = rem_c.borrow_mut();
                            *left = left.saturating_sub(1);
                            if *left == 0 {
                                let mut st = b4.inner.borrow_mut();
                                st.upower_accessories = acc_c.borrow().clone();
                                st.upower_refreshing = false;
                            }
                        });
                    }
                },
            );
        }
    }

    // ---- Brightness ----

    pub fn get_brightness(&self, shell_global_scale: Option<f64>) -> Option<i32> {
        if let Some(scale) = shell_global_scale {
            if scale.is_finite() {
                return Some((scale * 100.0).round() as i32);
            }
        }
        if let Some(dev) = self.backlight_device() {
            let p = format!("/sys/class/backlight/{}/brightness", dev.name);
            if let Ok(txt) = fs::read_to_string(p) {
                if let Ok(raw) = txt.trim().parse::<u32>() {
                    if dev.max > 0 {
                        return Some(((raw as f64 / dev.max as f64) * 100.0).round() as i32);
                    }
                }
            }
        }
        self.refresh_gsd_brightness();
        self.inner.borrow().gsd_brightness
    }

    pub fn set_brightness_via_logind(&self, value: i32) {
        let clamped = value.clamp(0, 100);
        let Some(dev) = self.backlight_device() else {
            return;
        };
        let raw = ((clamped as f64 / 100.0) * dev.max as f64).round() as u32;
        let Some(session_path) = self.logind_session_path() else {
            return;
        };
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            return;
        };
        bus.call(
            Some("org.freedesktop.login1"),
            &session_path,
            "org.freedesktop.login1.Session",
            "SetBrightness",
            Some(&glib::Variant::from(("backlight", dev.name.as_str(), raw))),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    fn refresh_gsd_brightness(&self) {
        let Some(bus) = self.inner.borrow().session_bus.clone() else {
            return;
        };
        let b = self.clone();
        bus.call(
            Some("org.gnome.SettingsDaemon.Power"),
            "/org/gnome/SettingsDaemon/Power",
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&glib::Variant::from((
                "org.gnome.SettingsDaemon.Power.Screen",
                "Brightness",
            ))),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NONE,
            500,
            gio::Cancellable::NONE,
            move |res| {
                if b.inner.borrow().destroyed {
                    return;
                }
                let val = res
                    .ok()
                    .and_then(|r| r.get::<(glib::Variant,)>())
                    .and_then(|(v,)| v.get::<i32>())
                    .filter(|&v| v >= 0);
                b.inner.borrow_mut().gsd_brightness = val;
            },
        );
    }

    fn backlight_device(&self) -> Option<BacklightDevice> {
        if let Some(cached) = self.inner.borrow().backlight.clone() {
            return cached;
        }
        let mut found = None;
        if let Ok(entries) = fs::read_dir("/sys/class/backlight") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let max_path = entry.path().join("max_brightness");
                if let Ok(txt) = fs::read_to_string(max_path) {
                    if let Ok(max) = txt.trim().parse::<u32>() {
                        if max > 0 {
                            found = Some(BacklightDevice { name, max });
                            break;
                        }
                    }
                }
            }
        }
        self.inner.borrow_mut().backlight = Some(found.clone());
        found
    }

    fn logind_session_path(&self) -> Option<String> {
        if let Some(cached) = self.inner.borrow().logind_path.clone() {
            return cached;
        }
        let bus = self.inner.borrow().system_bus.clone()?;
        let mut resolved: Option<String> = None;
        if let Ok(reply) = bus.call_sync(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "GetSessionByPID",
            Some(&glib::Variant::from((0u32,))),
            Some(glib::VariantTy::new("(o)").unwrap()),
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
        ) {
            if let Some((path,)) = reply.get::<(glib::variant::ObjectPath,)>() {
                resolved = Some(path.to_string());
            }
        }
        if resolved.is_none() {
            let uid = unsafe { libc::getuid() };
            if let Ok(user_res) = bus.call_sync(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
                "GetUser",
                Some(&glib::Variant::from((uid,))),
                Some(glib::VariantTy::new("(o)").unwrap()),
                gio::DBusCallFlags::NONE,
                1000,
                gio::Cancellable::NONE,
            ) {
                if let Some((user_path,)) = user_res.get::<(glib::variant::ObjectPath,)>() {
                    if let Ok(disp) = bus.call_sync(
                        Some("org.freedesktop.login1"),
                        user_path.as_str(),
                        "org.freedesktop.DBus.Properties",
                        "Get",
                        Some(&glib::Variant::from((
                            "org.freedesktop.login1.User",
                            "Display",
                        ))),
                        Some(glib::VariantTy::new("(v)").unwrap()),
                        gio::DBusCallFlags::NONE,
                        1000,
                        gio::Cancellable::NONE,
                    ) {
                        if let Some((v,)) = disp.get::<(glib::Variant,)>() {
                            if let Some((_sid, obj_path)) =
                                v.get::<(String, glib::variant::ObjectPath)>()
                            {
                                resolved = Some(obj_path.to_string());
                            }
                        }
                    }
                }
            }
        }
        self.inner.borrow_mut().logind_path = Some(resolved.clone());
        resolved
    }

    // ---- Airplane Mode (Rfkill) ----

    pub fn refresh_rfkill(&self) {
        let Some(bus) = self.inner.borrow().session_bus.clone() else {
            return;
        };
        let b = self.clone();
        bus.call(
            Some("org.gnome.SettingsDaemon.Rfkill"),
            "/org/gnome/SettingsDaemon/Rfkill",
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&glib::Variant::from((
                "org.gnome.SettingsDaemon.Rfkill",
                "AirplaneMode",
            ))),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |res| {
                if b.inner.borrow().destroyed {
                    return;
                }
                if let Ok(reply) = res {
                    if let Some((v,)) = reply.get::<(glib::Variant,)>() {
                        if let Some(on) = v.get::<bool>() {
                            b.inner.borrow_mut().airplane_mode = on;
                        }
                    }
                }
            },
        );
    }

    pub fn airplane_mode(&self) -> bool {
        self.refresh_rfkill();
        self.inner.borrow().airplane_mode
    }

    pub fn set_airplane_mode(&self, on: bool) {
        self.inner.borrow_mut().airplane_mode = on;
        let Some(bus) = self.inner.borrow().session_bus.clone() else {
            return;
        };
        bus.call(
            Some("org.gnome.SettingsDaemon.Rfkill"),
            "/org/gnome/SettingsDaemon/Rfkill",
            "org.freedesktop.DBus.Properties",
            "Set",
            Some(&glib::Variant::from((
                "org.gnome.SettingsDaemon.Rfkill",
                "AirplaneMode",
                glib::Variant::from(on),
            ))),
            None,
            gio::DBusCallFlags::NONE,
            1500,
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    // ---- Bluetooth (BlueZ) ----

    pub fn get_bluetooth_devices<F: Fn() + 'static>(&self, on_update: F) -> Vec<DeviceEntry> {
        self.refresh_bluez_devices(on_update);
        self.refresh_upower();
        let mut by_key: HashMap<String, DeviceEntry> = HashMap::new();
        let mut name_to_key: HashMap<String, String> = HashMap::new();

        let (bluez, upower) = {
            let st = self.inner.borrow();
            (st.bluez_cache.clone(), st.upower_accessories.clone())
        };

        for dev in bluez.into_iter().chain(upower.into_iter()) {
            let name_key = dev.name.to_lowercase();
            let mut key = if !dev.address.is_empty() {
                dev.address.to_lowercase()
            } else {
                name_key.clone()
            };
            if !by_key.contains_key(&key) && !name_key.is_empty() {
                if let Some(mapped) = name_to_key.get(&name_key) {
                    key = mapped.clone();
                }
            }
            if let Some(existing) = by_key.get(&key).cloned() {
                let pct = dev.percentage.or(existing.percentage);
                by_key.insert(
                    key.clone(),
                    DeviceEntry {
                        percentage: pct,
                        dbus_path: dev.dbus_path.or(existing.dbus_path),
                        connected: dev.connected || existing.connected,
                        is_bluetooth: dev.is_bluetooth || existing.is_bluetooth,
                        ..dev
                    },
                );
            } else {
                by_key.insert(key.clone(), dev);
            }
            if !name_key.is_empty() {
                name_to_key.insert(name_key, key);
            }
        }

        let mut list: Vec<DeviceEntry> = by_key.into_values().collect();
        list.sort_by(|a, b| {
            b.connected
                .cmp(&a.connected)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        list
    }

    fn refresh_bluez_devices<F: Fn() + 'static>(&self, on_update: F) {
        let bus = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.bluez_refreshing {
                return;
            }
            let Some(bus) = st.system_bus.clone() else {
                return;
            };
            st.bluez_refreshing = true;
            bus
        };

        let b = self.clone();
        bus.call(
            Some("org.bluez"),
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            None,
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
            move |res| {
                if b.inner.borrow().destroyed {
                    b.inner.borrow_mut().bluez_refreshing = false;
                    return;
                }
                if let Ok(reply) = res {
                    let parsed = parse_bluez_devices(&reply);
                    let changed = {
                        let mut st = b.inner.borrow_mut();
                        let c = bluez_sig(&parsed) != bluez_sig(&st.bluez_cache);
                        st.bluez_cache = parsed;
                        st.bluez_refreshing = false;
                        c
                    };
                    if changed {
                        on_update();
                    }
                    return;
                }
                b.inner.borrow_mut().bluez_refreshing = false;
            },
        );
    }

    pub fn set_bluetooth_connected<F: FnOnce(bool, Option<String>) + 'static>(
        &self,
        dbus_path: &str,
        connect: bool,
        cb: F,
    ) {
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            cb(false, Some(tr("no device path")));
            return;
        };
        let method = if connect { "Connect" } else { "Disconnect" };
        bus.call(
            Some("org.bluez"),
            dbus_path,
            "org.bluez.Device1",
            method,
            None,
            None,
            gio::DBusCallFlags::NONE,
            15000,
            gio::Cancellable::NONE,
            move |res| match res {
                Ok(_) => cb(true, None),
                Err(e) => cb(false, Some(e.to_string())),
            },
        );
    }

    fn bluez_adapter_path(&self) -> Option<String> {
        if let Some(cached) = self.inner.borrow().bt_adapter_path.clone() {
            return cached;
        }
        let bus = self.inner.borrow().system_bus.clone()?;
        let mut found = None;
        if let Ok(reply) = bus.call_sync(
            Some("org.bluez"),
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            None,
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        ) {
            type ObjMap = HashMap<
                glib::variant::ObjectPath,
                HashMap<String, HashMap<String, glib::Variant>>,
            >;
            if let Some((objects,)) = reply.get::<(ObjMap,)>() {
                for (path, ifaces) in objects {
                    if ifaces.contains_key("org.bluez.Adapter1") {
                        found = Some(path.to_string());
                        break;
                    }
                }
            }
        }
        self.inner.borrow_mut().bt_adapter_path = Some(found.clone());
        found
    }

    pub fn bluetooth_powered(&self) -> bool {
        self.refresh_bt_powered();
        self.inner.borrow().bt_powered
    }

    fn refresh_bt_powered(&self) {
        let path = self.bluez_adapter_path();
        let Some(path) = path else {
            return;
        };
        let bus = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.bt_powered_refreshing {
                return;
            }
            let Some(bus) = st.system_bus.clone() else {
                return;
            };
            st.bt_powered_refreshing = true;
            bus
        };
        let b = self.clone();
        bus.call(
            Some("org.bluez"),
            &path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&glib::Variant::from(("org.bluez.Adapter1", "Powered"))),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
            move |res| {
                let mut st = b.inner.borrow_mut();
                st.bt_powered_refreshing = false;
                if let Ok(reply) = res {
                    if let Some((v,)) = reply.get::<(glib::Variant,)>() {
                        if let Some(on) = v.get::<bool>() {
                            st.bt_powered = on;
                        }
                    }
                }
            },
        );
    }

    pub fn set_bluetooth_radio<F: FnOnce(bool) + 'static>(&self, on: bool, cb: F) {
        let Some(path) = self.bluez_adapter_path() else {
            cb(false);
            return;
        };
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            cb(false);
            return;
        };
        let b = self.clone();
        bus.call(
            Some("org.bluez"),
            &path,
            "org.freedesktop.DBus.Properties",
            "Set",
            Some(&glib::Variant::from((
                "org.bluez.Adapter1",
                "Powered",
                glib::Variant::from(on),
            ))),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
            move |res| {
                if res.is_ok() {
                    b.inner.borrow_mut().bt_powered = on;
                    cb(true);
                } else {
                    cb(false);
                }
            },
        );
    }

    pub fn start_bluetooth_discovery<F: FnOnce(bool) + 'static>(&self, cb: F) {
        let Some(path) = self.bluez_adapter_path() else {
            cb(false);
            return;
        };
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            cb(false);
            return;
        };
        bus.call(
            Some("org.bluez"),
            &path,
            "org.bluez.Adapter1",
            "StartDiscovery",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
            move |res| match res {
                Ok(_) => cb(true),
                Err(e) => cb(e.to_string().contains("InProgress")),
            },
        );
    }

    pub fn stop_bluetooth_discovery(&self) {
        let Some(path) = self.bluez_adapter_path() else {
            return;
        };
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            return;
        };
        bus.call(
            Some("org.bluez"),
            &path,
            "org.bluez.Adapter1",
            "StopDiscovery",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    pub fn get_discovered_bluetooth_devices(&self) -> Vec<DiscoveredBtDevice> {
        self.refresh_discovered_bt();
        self.inner.borrow().bt_discovered_cache.clone()
    }

    fn refresh_discovered_bt(&self) {
        let bus = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.bt_discovered_refreshing {
                return;
            }
            let Some(bus) = st.system_bus.clone() else {
                return;
            };
            st.bt_discovered_refreshing = true;
            bus
        };
        let b = self.clone();
        bus.call(
            Some("org.bluez"),
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            None,
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
            move |res| {
                if let Ok(reply) = res {
                    let list = parse_bluez_discovered(&reply);
                    let mut st = b.inner.borrow_mut();
                    st.bt_discovered_cache = list;
                    st.bt_discovered_refreshing = false;
                } else {
                    b.inner.borrow_mut().bt_discovered_refreshing = false;
                }
            },
        );
    }

    pub fn pair_bluetooth_device<F: FnOnce(bool, Option<String>) + 'static>(
        &self,
        dbus_path: &str,
        cb: F,
    ) {
        if dbus_path.is_empty() {
            cb(false, Some(tr("no device path")));
            return;
        }
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            cb(false, Some(tr("no device path")));
            return;
        };
        let p = dbus_path.to_string();
        let bus2 = bus.clone();
        let cb_cell = Rc::new(RefCell::new(Some(cb)));
        let cb2 = cb_cell.clone();
        let do_connect = move || {
            bus2.call(
                Some("org.bluez"),
                &p,
                "org.bluez.Device1",
                "Connect",
                None,
                None,
                gio::DBusCallFlags::NONE,
                20000,
                gio::Cancellable::NONE,
                move |res| {
                    if let Some(f) = cb2.borrow_mut().take() {
                        match res {
                            Ok(_) => f(true, None),
                            Err(e) => f(false, Some(e.to_string())),
                        }
                    }
                },
            );
        };
        let cb_err = cb_cell.clone();
        bus.call(
            Some("org.bluez"),
            dbus_path,
            "org.bluez.Device1",
            "Pair",
            None,
            None,
            gio::DBusCallFlags::NONE,
            30000,
            gio::Cancellable::NONE,
            move |res| match res {
                Ok(_) => do_connect(),
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("AlreadyExists") || msg.contains("Already Exists") {
                        do_connect();
                    } else if let Some(f) = cb_err.borrow_mut().take() {
                        f(false, Some(msg));
                    }
                }
            },
        );
    }

    // ---- Wi-Fi & Hotspot (NetworkManager D-Bus) ----

    pub fn wifi_info(&self) -> WifiInfo {
        self.inner.borrow().wifi_info.clone()
    }

    pub fn saved_wifi_connections(&self) -> Vec<SavedWifiNetwork> {
        self.inner.borrow().saved_wifi.clone()
    }

    pub fn wifi_access_points(&self) -> Vec<WifiAccessPoint> {
        self.inner.borrow().wifi_aps.clone()
    }

    pub fn refresh_nm_async(&self) {
        let bus = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.nm_refreshing {
                return;
            }
            let Some(bus) = st.system_bus.clone() else {
                return;
            };
            st.nm_refreshing = true;
            bus
        };
        let b = self.clone();
        glib::spawn_future_local(async move {
            let snap_res = gio::spawn_blocking(move || collect_nm_snapshot(&bus)).await;
            let Ok(snap) = snap_res else {
                b.inner.borrow_mut().nm_refreshing = false;
                return;
            };
            if b.inner.borrow().destroyed {
                b.inner.borrow_mut().nm_refreshing = false;
                return;
            }
            let changed = {
                let mut st = b.inner.borrow_mut();
                st.nm_refreshing = false;
                let c = st.wifi_info != snap.info
                    || st.saved_wifi != snap.saved
                    || st.wifi_aps != snap.aps;
                st.nm_wifi_dev_path = snap.dev_path;
                st.wifi_info = snap.info;
                st.active_ap_freq = snap.active_freq;
                st.saved_wifi = snap.saved;
                st.wifi_aps = snap.aps;
                c
            };
            if changed {
                let cb = b.inner.borrow().on_wifi_changed.clone();
                if let Some(cb) = cb {
                    cb();
                }
            }
        });
    }

    pub fn set_wifi_enabled(&self, on: bool) {
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            return;
        };
        let b = self.clone();
        bus.call(
            Some("org.freedesktop.NetworkManager"),
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.DBus.Properties",
            "Set",
            Some(&glib::Variant::from((
                "org.freedesktop.NetworkManager",
                "WirelessEnabled",
                glib::Variant::from(on),
            ))),
            None,
            gio::DBusCallFlags::NONE,
            3000,
            gio::Cancellable::NONE,
            move |_| {
                b.refresh_nm_async();
            },
        );
    }

    pub fn request_wifi_scan<F: FnOnce() + 'static>(&self, cb: F) {
        let (bus, dev_path) = {
            let st = self.inner.borrow();
            (st.system_bus.clone(), st.nm_wifi_dev_path.clone())
        };
        let (Some(bus), Some(dev_path)) = (bus, dev_path) else {
            cb();
            return;
        };
        let b = self.clone();
        let empty_opts: HashMap<&str, glib::Variant> = HashMap::new();
        bus.call(
            Some("org.freedesktop.NetworkManager"),
            &dev_path,
            "org.freedesktop.NetworkManager.Device.Wireless",
            "RequestScan",
            Some(&glib::Variant::from((empty_opts,))),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
            move |_| {
                b.refresh_nm_async();
                cb();
            },
        );
    }

    pub fn activate_saved_wifi<F: FnOnce(bool, Option<String>) + 'static>(
        &self,
        uuid: &str,
        cb: F,
    ) {
        let Some(bus) = self.inner.borrow().system_bus.clone() else {
            cb(false, Some(tr("no connection")));
            return;
        };
        let (dev_path, saved) = {
            let st = self.inner.borrow();
            (
                st.nm_wifi_dev_path.clone(),
                st.saved_wifi.iter().find(|n| n.uuid == uuid).cloned(),
            )
        };
        let Some(dev_path) = dev_path else {
            cb(false, Some(tr("no wifi device")));
            return;
        };
        let Some(net) = saved else {
            cb(false, Some(tr("no connection")));
            return;
        };

        let b = self.clone();
        let conn_path = net.path.clone();
        let ssid = net.ssid.clone();
        self.ensure_wifi_ssid_in_range(&ssid, move |in_range| {
            if !in_range {
                cb(false, Some("not in range".to_string()));
                return;
            }
            activate_nm_connection(&bus, &conn_path, &dev_path, move |ok, err| {
                b.refresh_nm_async();
                cb(ok, err);
            });
        });
    }

    pub fn connect_wifi<F: FnOnce(bool, Option<String>) + 'static>(
        &self,
        ssid: &str,
        password: &str,
        cb: F,
    ) {
        if ssid.is_empty() {
            cb(false, Some(tr("no ssid")));
            return;
        }
        let (bus, dev_path, existing_path) = {
            let st = self.inner.borrow();
            (
                st.system_bus.clone(),
                st.nm_wifi_dev_path.clone(),
                st.saved_wifi
                    .iter()
                    .find(|n| n.ssid == ssid)
                    .map(|n| n.path.clone()),
            )
        };
        let Some(bus) = bus else {
            cb(false, Some(tr("no wifi device")));
            return;
        };
        let Some(dev_path) = dev_path else {
            cb(false, Some(tr("no wifi device")));
            return;
        };
        let ssid_s = ssid.to_string();
        let pw_s = password.to_string();
        let b = self.clone();
        let ssid_probe = ssid_s.clone();
        self.ensure_wifi_ssid_in_range(&ssid_probe, move |in_range| {
            if !in_range {
                cb(false, Some("not in range".to_string()));
                return;
            }
            if let Some(conn_path) = existing_path {
                activate_nm_connection(&bus, &conn_path, &dev_path, move |ok, err| {
                    b.refresh_nm_async();
                    cb(ok, err);
                });
                return;
            }
            let conn = build_wifi_connection_dict(&ssid_s, &pw_s, None);
            let dev_obj = glib::variant::ObjectPath::try_from(dev_path.as_str()).unwrap();
            let spec_obj = glib::variant::ObjectPath::try_from("/").unwrap();
            bus.call(
                Some("org.freedesktop.NetworkManager"),
                "/org/freedesktop/NetworkManager",
                "org.freedesktop.NetworkManager",
                "AddAndActivateConnection",
                Some(&glib::Variant::from((conn, dev_obj, spec_obj))),
                Some(glib::VariantTy::new("(oo)").unwrap()),
                gio::DBusCallFlags::NONE,
                15000,
                gio::Cancellable::NONE,
                move |res| {
                    b.refresh_nm_async();
                    match res {
                        Ok(_) => cb(true, None),
                        Err(e) => cb(false, Some(e.to_string())),
                    }
                },
            );
        });
    }

    pub fn set_hotspot_enabled<F: FnOnce(bool, Option<(String, String, bool)>) + 'static>(
        &self,
        on: bool,
        cb: F,
    ) {
        let (bus, dev_path, active_freq) = {
            let st = self.inner.borrow();
            (st.system_bus.clone(), st.nm_wifi_dev_path.clone(), st.active_ap_freq)
        };
        let (Some(bus), Some(dev_path)) = (bus, dev_path) else {
            cb(false, None);
            return;
        };
        let b = self.clone();
        if !on {
            glib::spawn_future_local(async move {
                let ok = gio::spawn_blocking(move || {
                    let active_conn = nm_get_active_connection(&bus, &dev_path);
                    if let Some(ac) = active_conn {
                        let ac_obj = glib::variant::ObjectPath::try_from(ac.as_str()).unwrap();
                        bus.call_sync(
                            Some("org.freedesktop.NetworkManager"),
                            "/org/freedesktop/NetworkManager",
                            "org.freedesktop.NetworkManager",
                            "DeactivateConnection",
                            Some(&glib::Variant::from((ac_obj,))),
                            None,
                            gio::DBusCallFlags::NONE,
                            5000,
                            gio::Cancellable::NONE,
                        )
                        .is_ok()
                    } else {
                        true
                    }
                })
                .await
                .unwrap_or(false);
                b.refresh_nm_async();
                cb(ok, None);
            });
            return;
        }

        self.set_wifi_enabled(true);
        let (ap_pin, concurrent) = match active_freq {
            2412..=2484 => {
                let ch = if active_freq == 2484 {
                    14
                } else {
                    (active_freq - 2407) / 5
                };
                (Some(("bg", ch)), true)
            }
            5000..=5899 => (Some(("bg", 1)), false),
            _ => (None, true),
        };

        let ssid = glib::host_name().to_string();
        let ssid = if ssid.is_empty() {
            "NotchNux".to_string()
        } else {
            ssid
        };
        let password = gen_hotspot_password();
        let conn = build_wifi_connection_dict(&ssid, &password, Some(ap_pin));
        let dev_obj = glib::variant::ObjectPath::try_from(dev_path.as_str()).unwrap();
        let spec_obj = glib::variant::ObjectPath::try_from("/").unwrap();
        bus.call(
            Some("org.freedesktop.NetworkManager"),
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
            "AddAndActivateConnection",
            Some(&glib::Variant::from((conn, dev_obj, spec_obj))),
            Some(glib::VariantTy::new("(oo)").unwrap()),
            gio::DBusCallFlags::NONE,
            15000,
            gio::Cancellable::NONE,
            move |res| {
                b.refresh_nm_async();
                if res.is_ok() {
                    cb(true, Some((ssid, password, concurrent)));
                } else {
                    cb(false, None);
                }
            },
        );
    }

    fn ensure_wifi_ssid_in_range<F: FnOnce(bool) + 'static>(&self, ssid: &str, cb: F) {
        if ssid.is_empty() {
            cb(false);
            return;
        }
        if self.inner.borrow().wifi_aps.iter().any(|a| a.ssid == ssid) {
            cb(true);
            return;
        }
        let b = self.clone();
        let target = ssid.to_string();
        self.request_wifi_scan(move || {
            glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                let found = b
                    .inner
                    .borrow()
                    .wifi_aps
                    .iter()
                    .any(|a| a.ssid == target);
                cb(found);
            });
        });
    }

    // ---- Mounted drives ----

    pub fn mounted_drives(&self) -> Vec<MountedDrive> {
        let mut out = Vec::new();
        let vm = gio::VolumeMonitor::get();
        for mount in vm.mounts() {
            let Some(path) = mount.root().path() else {
                continue;
            };
            let path_str = path.to_string_lossy().into_owned();
            if !path_str.starts_with("/run/media/") && !path_str.starts_with("/media/") {
                continue;
            }
            let name = {
                let n = mount.name().to_string();
                if n.is_empty() {
                    tr("External Volume")
                } else {
                    n
                }
            };
            let space = match gio::File::for_path(&path).query_filesystem_info(
                "filesystem::free,filesystem::size",
                gio::Cancellable::NONE,
            ) {
                Ok(info) => {
                    let free_b = info.attribute_uint64("filesystem::free");
                    let total_b = info.attribute_uint64("filesystem::size");
                    let free_gb = format!("{:.1}", free_b as f64 / (1024.0 * 1024.0 * 1024.0));
                    let total_gb = format!("{:.0}", total_b as f64 / (1024.0 * 1024.0 * 1024.0));
                    crate::i18n::tr_fmt("{0} GB free of {1} GB", &[&free_gb, &total_gb])
                }
                Err(_) => tr("Unknown Space"),
            };
            out.push(MountedDrive {
                name,
                path: path_str,
                space,
                can_eject: mount.can_eject(),
                mount,
            });
        }
        out
    }

    pub fn eject_drive(&self, mount: &gio::Mount) {
        mount.eject_with_operation(
            gio::MountUnmountFlags::NONE,
            gio::MountOperation::NONE,
            gio::Cancellable::NONE,
            |_| {},
        );
    }
}

impl Default for SystemBackend {
    fn default() -> Self {
        Self::new()
    }
}

pub fn format_rate(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec < 1.0 {
        return "0 KB/s".to_string();
    }
    let kb = bytes_per_sec / 1024.0;
    if kb < 1000.0 {
        if kb < 10.0 {
            format!("{kb:.1} KB/s")
        } else {
            format!("{} KB/s", kb.round() as u64)
        }
    } else {
        let mb = kb / 1024.0;
        if mb < 10.0 {
            format!("{mb:.1} MB/s")
        } else {
            format!("{} MB/s", mb.round() as u64)
        }
    }
}

pub fn parse_proc_stat_cpu(line: &str) -> Option<(u64, u64)> {
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if nums.len() < 8 {
        return None;
    }
    let idle = nums[3].saturating_add(nums[4]);
    let non_idle = nums[0] + nums[1] + nums[2] + nums[5] + nums[6] + nums[7];
    Some((idle + non_idle, idle))
}

pub fn parse_proc_net_dev(contents: &str) -> (u64, u64) {
    let mut rx = 0u64;
    let mut tx = 0u64;
    for line in contents.lines() {
        let Some((iface_raw, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = iface_raw.trim();
        if iface == "lo"
            || iface.starts_with("veth")
            || iface.starts_with("docker")
            || iface.starts_with("br-")
            || iface.starts_with("virbr")
        {
            continue;
        }
        let cols: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        if cols.len() >= 9 {
            rx = rx.saturating_add(cols[0]);
            tx = tx.saturating_add(cols[8]);
        }
    }
    (rx, tx)
}

pub fn parse_meminfo(contents: &str) -> (i32, i32) {
    let mut mem_total = 0u64;
    let mut mem_avail = 0u64;
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            mem_total = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            mem_avail = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("SwapTotal:") {
            swap_total = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("SwapFree:") {
            swap_free = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    let ram = if mem_total > 0 {
        let used = mem_total.saturating_sub(mem_avail);
        ((used as f64 / mem_total as f64) * 100.0).round() as i32
    } else {
        0
    };
    let swap = if swap_total > 0 {
        let used = swap_total.saturating_sub(swap_free);
        ((used as f64 / swap_total as f64) * 100.0).round() as i32
    } else {
        0
    };
    (ram, swap)
}

pub fn probe_v4l2_camera_in_use() -> bool {
    let has_video_dev = fs::read_dir("/dev").ok().is_some_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("video"))
    });
    if !has_video_dev {
        return false;
    }
    let Ok(procs) = fs::read_dir("/proc") else {
        return false;
    };
    for p in procs.flatten() {
        let fname = p.file_name();
        let pid_str = fname.to_string_lossy();
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let fd_dir = p.path().join("fd");
        let Ok(fds) = fs::read_dir(fd_dir) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                let ts = target.to_string_lossy();
                if ts.starts_with("/dev/video") {
                    return true;
                }
            }
        }
    }
    false
}

fn read_upower_device<F: FnOnce(Option<HashMap<String, glib::Variant>>) + 'static>(
    bus: &gio::DBusConnection,
    path: &str,
    cb: F,
) {
    bus.call(
        Some("org.freedesktop.UPower"),
        path,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        Some(&glib::Variant::from(("org.freedesktop.UPower.Device",))),
        Some(glib::VariantTy::new("(a{sv})").unwrap()),
        gio::DBusCallFlags::NONE,
        1500,
        gio::Cancellable::NONE,
        move |res| {
            let map = res
                .ok()
                .and_then(|r| r.get::<(HashMap<String, glib::Variant>,)>())
                .map(|(m,)| m);
            cb(map);
        },
    );
}

fn bluez_sig(list: &[DeviceEntry]) -> String {
    let mut parts: Vec<String> = list
        .iter()
        .map(|d| {
            format!(
                "{}:{}:{}",
                d.name,
                if d.connected { 1 } else { 0 },
                d.percentage.map(|p| p.to_string()).unwrap_or_default()
            )
        })
        .collect();
    parts.sort();
    parts.join("|")
}

fn bluez_type_and_icon(icon_name: &str, uuids: &[String]) -> (&'static str, &'static str) {
    let uuid_text = uuids.join(" ").to_ascii_lowercase();
    if icon_name.contains("audio")
        || uuid_text.contains("110b")
        || uuid_text.contains("110e")
        || uuid_text.contains("1108")
    {
        ("Audio Device", "audio-headset-symbolic")
    } else if icon_name.contains("mouse") {
        ("Mouse", "input-mouse-symbolic")
    } else if icon_name.contains("keyboard") {
        ("Keyboard", "input-keyboard-symbolic")
    } else if icon_name.contains("phone") {
        ("Phone", "phone-symbolic")
    } else if icon_name.contains("tablet") {
        ("Tablet", "input-tablet-symbolic")
    } else {
        ("Bluetooth Device", "bluetooth-active-symbolic")
    }
}

fn parse_bluez_devices(reply: &glib::Variant) -> Vec<DeviceEntry> {
    type ObjMap = HashMap<
        glib::variant::ObjectPath,
        HashMap<String, HashMap<String, glib::Variant>>,
    >;
    let Some((objects,)) = reply.get::<(ObjMap,)>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (path, ifaces) in objects {
        let Some(dev) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let connected = dev
            .get("Connected")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        let paired = dev
            .get("Paired")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        if !connected && !paired {
            continue;
        }
        let icon_raw = dev.get("Icon").and_then(|v| v.str()).unwrap_or("");
        let uuids = dev
            .get("UUIDs")
            .and_then(|v| v.get::<Vec<String>>())
            .unwrap_or_default();
        let (dtype, icon) = bluez_type_and_icon(icon_raw, &uuids);
        let name = dev
            .get("Alias")
            .or_else(|| dev.get("Name"))
            .and_then(|v| v.str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| tr("Bluetooth Device"));
        let address = dev
            .get("Address")
            .and_then(|v| v.str())
            .map(str::to_string)
            .unwrap_or_else(|| path.to_string());
        let pct = ifaces
            .get("org.bluez.Battery1")
            .and_then(|b| b.get("Percentage"))
            .and_then(|v| {
                v.get::<u8>()
                    .map(|x| x as i32)
                    .or_else(|| v.get::<f64>().map(|f| f.round() as i32))
            });

        out.push(DeviceEntry {
            name,
            device_type: dtype.to_string(),
            percentage: pct,
            icon: icon.to_string(),
            address,
            dbus_path: Some(path.to_string()),
            connected,
            is_bluetooth: true,
        });
    }
    out
}

fn parse_bluez_discovered(reply: &glib::Variant) -> Vec<DiscoveredBtDevice> {
    type ObjMap = HashMap<
        glib::variant::ObjectPath,
        HashMap<String, HashMap<String, glib::Variant>>,
    >;
    let Some((objects,)) = reply.get::<(ObjMap,)>() else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for (path, ifaces) in objects {
        let Some(dev) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let icon_raw = dev.get("Icon").and_then(|v| v.str()).unwrap_or("");
        let uuids = dev
            .get("UUIDs")
            .and_then(|v| v.get::<Vec<String>>())
            .unwrap_or_default();
        let (_, icon) = bluez_type_and_icon(icon_raw, &uuids);
        let address = dev
            .get("Address")
            .and_then(|v| v.str())
            .map(str::to_string)
            .unwrap_or_else(|| path.to_string());
        let name = dev
            .get("Alias")
            .or_else(|| dev.get("Name"))
            .or_else(|| dev.get("Address"))
            .and_then(|v| v.str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| tr("Unknown device"));
        let paired = dev
            .get("Paired")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        let connected = dev
            .get("Connected")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        list.push(DiscoveredBtDevice {
            name,
            address,
            dbus_path: path.to_string(),
            paired,
            connected,
            icon: icon.to_string(),
        });
    }
    list.sort_by(|a, b| {
        let a_mac = looks_like_mac(&a.name);
        let b_mac = looks_like_mac(&b.name);
        a_mac
            .cmp(&b_mac)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    list
}

fn looks_like_mac(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 17
        && bytes[2] == b':'
        && bytes[5] == b':'
        && bytes[8] == b':'
        && bytes[11] == b':'
        && bytes[14] == b':'
}

struct NmSnapshot {
    dev_path: Option<String>,
    info: WifiInfo,
    active_freq: u32,
    saved: Vec<SavedWifiNetwork>,
    aps: Vec<WifiAccessPoint>,
}

fn nm_get_prop(
    bus: &gio::DBusConnection,
    path: &str,
    iface: &str,
    prop: &str,
) -> Option<glib::Variant> {
    let res = bus
        .call_sync(
            Some("org.freedesktop.NetworkManager"),
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&glib::Variant::from((iface, prop))),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    res.get::<(glib::Variant,)>().map(|(v,)| v)
}

fn nm_get_active_connection(bus: &gio::DBusConnection, dev_path: &str) -> Option<String> {
    nm_get_prop(
        bus,
        dev_path,
        "org.freedesktop.NetworkManager.Device",
        "ActiveConnection",
    )
    .and_then(|v| v.get::<glib::variant::ObjectPath>())
    .map(|p| p.to_string())
    .filter(|p| p != "/")
}

fn collect_nm_snapshot(bus: &gio::DBusConnection) -> NmSnapshot {
    let mut snap = NmSnapshot {
        dev_path: None,
        info: WifiInfo::default(),
        active_freq: 0,
        saved: Vec::new(),
        aps: Vec::new(),
    };

    let Ok(devs_res) = bus.call_sync(
        Some("org.freedesktop.NetworkManager"),
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
        "GetDevices",
        None,
        Some(glib::VariantTy::new("(ao)").unwrap()),
        gio::DBusCallFlags::NONE,
        1000,
        gio::Cancellable::NONE,
    ) else {
        return snap;
    };
    let Some((devices,)) = devs_res.get::<(Vec<glib::variant::ObjectPath>,)>() else {
        return snap;
    };

    for dev in devices {
        let dp = dev.to_string();
        if let Some(dtype) = nm_get_prop(bus, &dp, "org.freedesktop.NetworkManager.Device", "DeviceType")
            .and_then(|v| v.get::<u32>())
        {
            if dtype == 2 {
                snap.dev_path = Some(dp);
                break;
            }
        }
    }

    let Some(ref dev_path) = snap.dev_path else {
        return snap;
    };
    snap.info.available = true;
    snap.info.enabled = nm_get_prop(
        bus,
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
        "WirelessEnabled",
    )
    .and_then(|v| v.get::<bool>())
    .unwrap_or(false);

    if !snap.info.enabled {
        return snap;
    }

    let mode = nm_get_prop(
        bus,
        dev_path,
        "org.freedesktop.NetworkManager.Device.Wireless",
        "Mode",
    )
    .and_then(|v| v.get::<u32>())
    .unwrap_or(0);
    snap.info.hotspot = mode == 3;

    let active_ap_path = nm_get_prop(
        bus,
        dev_path,
        "org.freedesktop.NetworkManager.Device.Wireless",
        "ActiveAccessPoint",
    )
    .and_then(|v| v.get::<glib::variant::ObjectPath>())
    .map(|p| p.to_string())
    .filter(|p| p != "/");

    if let Some(ref ap_path) = active_ap_path {
        if let Some(bytes) = nm_get_prop(
            bus,
            ap_path,
            "org.freedesktop.NetworkManager.AccessPoint",
            "Ssid",
        )
        .and_then(|v| v.get::<Vec<u8>>())
        {
            snap.info.ssid = Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        snap.info.signal = nm_get_prop(
            bus,
            ap_path,
            "org.freedesktop.NetworkManager.AccessPoint",
            "Strength",
        )
        .and_then(|v| v.get::<u8>())
        .map(|s| s as i32)
        .unwrap_or(0);
        snap.active_freq = nm_get_prop(
            bus,
            ap_path,
            "org.freedesktop.NetworkManager.AccessPoint",
            "Frequency",
        )
        .and_then(|v| v.get::<u32>())
        .unwrap_or(0);
        snap.info.connected = !snap.info.hotspot;
    }

    // Saved connections
    if let Ok(conns_res) = bus.call_sync(
        Some("org.freedesktop.NetworkManager"),
        "/org/freedesktop/NetworkManager/Settings",
        "org.freedesktop.NetworkManager.Settings",
        "ListConnections",
        None,
        Some(glib::VariantTy::new("(ao)").unwrap()),
        gio::DBusCallFlags::NONE,
        1500,
        gio::Cancellable::NONE,
    ) {
        if let Some((conn_paths,)) = conns_res.get::<(Vec<glib::variant::ObjectPath>,)>() {
            for cp in conn_paths {
                let cpath = cp.to_string();
                let Ok(settings_res) = bus.call_sync(
                    Some("org.freedesktop.NetworkManager"),
                    &cpath,
                    "org.freedesktop.NetworkManager.Settings.Connection",
                    "GetSettings",
                    None,
                    Some(glib::VariantTy::new("(a{sa{sv}})").unwrap()),
                    gio::DBusCallFlags::NONE,
                    1000,
                    gio::Cancellable::NONE,
                ) else {
                    continue;
                };
                type SettingsDict = HashMap<String, HashMap<String, glib::Variant>>;
                let Some((settings,)) = settings_res.get::<(SettingsDict,)>() else {
                    continue;
                };
                let Some(s_wifi) = settings.get("802-11-wireless") else {
                    continue;
                };
                if s_wifi.get("mode").and_then(|v| v.str()) == Some("ap") {
                    continue;
                }
                let s_con = settings.get("connection");
                let uuid = s_con
                    .and_then(|m| m.get("uuid"))
                    .and_then(|v| v.str())
                    .map(str::to_string)
                    .unwrap_or_else(|| cpath.clone());
                let id_fallback = s_con
                    .and_then(|m| m.get("id"))
                    .and_then(|v| v.str())
                    .unwrap_or("")
                    .to_string();
                let ssid = s_wifi
                    .get("ssid")
                    .and_then(|v| v.get::<Vec<u8>>())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id_fallback);
                let connected = snap.info.ssid.as_deref() == Some(ssid.as_str());
                snap.saved.push(SavedWifiNetwork {
                    uuid,
                    path: cpath,
                    ssid,
                    connected,
                });
            }
        }
    }
    snap.saved.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.ssid.to_lowercase().cmp(&b.ssid.to_lowercase()))
    });

    // Visible APs
    if let Some(ap_paths) = nm_get_prop(
        bus,
        dev_path,
        "org.freedesktop.NetworkManager.Device.Wireless",
        "AccessPoints",
    )
    .and_then(|v| v.get::<Vec<glib::variant::ObjectPath>>())
    {
        let mut by_ssid: HashMap<String, WifiAccessPoint> = HashMap::new();
        for ap in ap_paths {
            let ap_path = ap.to_string();
            let Some(ssid_bytes) = nm_get_prop(
                bus,
                &ap_path,
                "org.freedesktop.NetworkManager.AccessPoint",
                "Ssid",
            )
            .and_then(|v| v.get::<Vec<u8>>()) else {
                continue;
            };
            let ssid = String::from_utf8_lossy(&ssid_bytes).into_owned();
            if ssid.is_empty() {
                continue;
            }
            let signal = nm_get_prop(
                bus,
                &ap_path,
                "org.freedesktop.NetworkManager.AccessPoint",
                "Strength",
            )
            .and_then(|v| v.get::<u8>())
            .map(|s| s as i32)
            .unwrap_or(0);
            let wpa = nm_get_prop(
                bus,
                &ap_path,
                "org.freedesktop.NetworkManager.AccessPoint",
                "WpaFlags",
            )
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
            let rsn = nm_get_prop(
                bus,
                &ap_path,
                "org.freedesktop.NetworkManager.AccessPoint",
                "RsnFlags",
            )
            .and_then(|v| v.get::<u32>())
            .unwrap_or(0);
            let secure = wpa != 0 || rsn != 0;
            let active = active_ap_path.as_deref() == Some(ap_path.as_str());
            if let Some(existing) = by_ssid.get_mut(&ssid) {
                if signal > existing.signal {
                    existing.signal = signal;
                    existing.secure = secure;
                }
                if active {
                    existing.active = true;
                }
            } else {
                by_ssid.insert(
                    ssid.clone(),
                    WifiAccessPoint {
                        ssid,
                        signal,
                        secure,
                        active,
                    },
                );
            }
        }
        snap.aps = by_ssid.into_values().collect();
        snap.aps.sort_by(|a, b| b.signal.cmp(&a.signal));
    }

    snap
}

fn activate_nm_connection<F: FnOnce(bool, Option<String>) + 'static>(
    bus: &gio::DBusConnection,
    conn_path: &str,
    dev_path: &str,
    cb: F,
) {
    let conn_obj = glib::variant::ObjectPath::try_from(conn_path).unwrap();
    let dev_obj = glib::variant::ObjectPath::try_from(dev_path).unwrap();
    let spec_obj = glib::variant::ObjectPath::try_from("/").unwrap();
    bus.call(
        Some("org.freedesktop.NetworkManager"),
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
        "ActivateConnection",
        Some(&glib::Variant::from((conn_obj, dev_obj, spec_obj))),
        Some(glib::VariantTy::new("(o)").unwrap()),
        gio::DBusCallFlags::NONE,
        15000,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(_) => cb(true, None),
            Err(e) => cb(false, Some(e.to_string())),
        },
    );
}

fn build_wifi_connection_dict(
    ssid: &str,
    password: &str,
    ap_chan: Option<Option<(&str, u32)>>,
) -> HashMap<&'static str, HashMap<&'static str, glib::Variant>> {
    let mut dict: HashMap<&'static str, HashMap<&'static str, glib::Variant>> = HashMap::new();
    let uuid = uuid_v4_simple();

    let mut s_con = HashMap::new();
    s_con.insert("id", glib::Variant::from(if ap_chan.is_some() { "Hotspot" } else { ssid }));
    s_con.insert("type", glib::Variant::from("802-11-wireless"));
    s_con.insert("uuid", glib::Variant::from(uuid.as_str()));
    if ap_chan.is_some() {
        s_con.insert("autoconnect", glib::Variant::from(false));
    }
    dict.insert("connection", s_con);

    let mut s_wifi = HashMap::new();
    s_wifi.insert("ssid", glib::Variant::from(ssid.as_bytes()));
    if let Some(maybe_chan) = ap_chan {
        s_wifi.insert("mode", glib::Variant::from("ap"));
        if let Some((band, ch)) = maybe_chan {
            s_wifi.insert("band", glib::Variant::from(band));
            s_wifi.insert("channel", glib::Variant::from(ch));
        }
        let mut s_ip4 = HashMap::new();
        s_ip4.insert("method", glib::Variant::from("shared"));
        dict.insert("ipv4", s_ip4);
        let mut s_ip6 = HashMap::new();
        s_ip6.insert("method", glib::Variant::from("ignore"));
        dict.insert("ipv6", s_ip6);
    } else {
        s_wifi.insert("mode", glib::Variant::from("infrastructure"));
    }
    dict.insert("802-11-wireless", s_wifi);

    if !password.is_empty() {
        let mut s_sec = HashMap::new();
        s_sec.insert("key-mgmt", glib::Variant::from("wpa-psk"));
        s_sec.insert("psk", glib::Variant::from(password));
        dict.insert("802-11-wireless-security", s_sec);
    }

    dict
}

fn gen_hotspot_password() -> String {
    const CHARS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    (0..8)
        .map(|_| {
            let idx = (rand::random::<u32>() as usize) % CHARS.len();
            CHARS[idx] as char
        })
        .collect()
}

fn uuid_v4_simple() -> String {
    let mut b = [0u8; 16];
    for byte in &mut b {
        *byte = rand::random();
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_and_meminfo_and_net() {
        let cpu = parse_proc_stat_cpu("cpu  100 10 50 800 40 0 0 0 0 0").unwrap();
        assert_eq!(cpu, (1000, 840));

        let mem = "MemTotal: 16384000 kB\nMemAvailable: 8192000 kB\nSwapTotal: 4000 kB\nSwapFree: 1000 kB\n";
        assert_eq!(parse_meminfo(mem), (50, 75));

        let net = "Inter-|\n lo: 100 0 0 0 0 0 0 0 100\n enp8s0: 2048 0 0 0 0 0 0 0 4096\n docker0: 999 0 0 0 0 0 0 0 999\n";
        assert_eq!(parse_proc_net_dev(net), (2048, 4096));
    }

    #[test]
    fn formats_network_rates() {
        assert_eq!(format_rate(0.0), "0 KB/s");
        assert_eq!(format_rate(2560.0), "2.5 KB/s");
        assert_eq!(format_rate(15.0 * 1024.0), "15 KB/s");
        assert_eq!(format_rate(2.5 * 1024.0 * 1024.0), "2.5 MB/s");
    }

    #[test]
    fn v4l2_camera_probe_runs_without_panic() {
        let _ = probe_v4l2_camera_in_use();
    }
}
