//! Power & energy settings page (`org.freedesktop.UPower.PowerProfiles` + dconf)
//! with native drill-down subpage (`電源の詳細設定`) providing:
//! - Screen brightness control: sysfs `/sys/class/backlight`, DDC/CI (`ddcutil`)
//!   hardware brightness for external monitors, and `org.ringo.Shell.Brightness`
//!   compositor software dimming (global + per-monitor).
//! - Battery status & telemetry via `org.freedesktop.UPower` (system power source,
//!   lid state, primary battery/UPS health & wattage, peripheral device batteries).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adw::prelude::*;
use glib::clone;

use crate::displays;
use crate::helpers;

const POWER_SCHEMA: &str = "org.gnome.settings-daemon.plugins.power";

const PROFILE_SERVICES: &[(&str, &str)] = &[
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
    ),
    ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
];

const UPOWER_BUS: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const UPOWER_DEVICE_IFACE: &str = "org.freedesktop.UPower.Device";

const RINGO_BRIGHTNESS_SERVICES: &[&str] = &["org.ringo.Shell", "org.gnome.Shell"];
const RINGO_BRIGHTNESS_PATH: &str = "/org/ringo/Shell/Brightness";
const RINGO_BRIGHTNESS_IFACE: &str = "org.ringo.Shell.Brightness";

const IDLE_ACTIONS: &[(&str, &str)] = &[
    ("nothing", "何もしない"),
    ("blank", "画面を消す"),
    ("suspend", "スリープ"),
    ("hibernate", "休止状態"),
    ("shutdown", "電源を切る"),
    ("logout", "ログアウト"),
];

const BUTTON_ACTIONS: &[(&str, &str)] = &[
    ("nothing", "何もしない"),
    ("suspend", "スリープ"),
    ("hibernate", "休止状態"),
    ("interactive", "確認してから決める"),
];

const IDLE_TIMEOUTS: &[(i32, &str)] = &[
    (0, "しない"),
    (300, "5 分"),
    (600, "10 分"),
    (900, "15 分"),
    (1800, "30 分"),
    (2700, "45 分"),
    (3600, "1 時間"),
    (7200, "2 時間"),
];

fn profile_label(profile: &str) -> &str {
    match profile {
        "power-saver" => "省電力",
        "balanced" => "バランス",
        "performance" => "高パフォーマンス",
        other => other,
    }
}

fn system_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok()
}

fn session_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()
}

fn profiles_service() -> Option<(&'static str, &'static str)> {
    let bus = system_bus()?;
    for &(name, path) in PROFILE_SERVICES {
        if bus
            .call_sync(
                Some(name),
                path,
                "org.freedesktop.DBus.Properties",
                "Get",
                Some(&(name, "ActiveProfile").to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                2000,
                gio::Cancellable::NONE,
            )
            .is_ok()
        {
            return Some((name, path));
        }
    }
    None
}

fn available_profiles(name: &str, path: &str) -> Vec<String> {
    let Some(bus) = system_bus() else {
        return Vec::new();
    };
    let Ok(res) = bus.call_sync(
        Some(name),
        path,
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&(name, "Profiles").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        gio::Cancellable::NONE,
    ) else {
        return Vec::new();
    };
    let Some((inner,)) = res.get::<(glib::Variant,)>() else {
        return Vec::new();
    };
    let Some(items) = inner.get::<Vec<HashMap<String, glib::Variant>>>() else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|m| m.get("Profile").and_then(|v| v.get::<String>()))
        .collect()
}

fn active_profile(name: &str, path: &str) -> Option<String> {
    let bus = system_bus()?;
    let res = bus
        .call_sync(
            Some(name),
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(name, "ActiveProfile").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            3000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    res.get::<(glib::Variant,)>()
        .and_then(|(v,)| v.get::<String>())
}

fn set_profile(name: &str, path: &str, profile: &str) -> Option<String> {
    let Some(bus) = system_bus() else {
        return Some("システムバスに接続できない".to_string());
    };
    if let Err(err) = bus.call_sync(
        Some(name),
        path,
        "org.freedesktop.DBus.Properties",
        "Set",
        Some(&(name, "ActiveProfile", profile.to_variant()).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) {
        Some(helpers::dbus_short_error(&err))
    } else {
        None
    }
}

fn build_enum_row(
    settings: &gio::Settings,
    key: &'static str,
    title: &str,
    choices: &'static [(&'static str, &'static str)],
) -> adw::ComboRow {
    let labels: Vec<&str> = choices.iter().map(|(_, l)| *l).collect();
    let row = adw::ComboRow::builder().title(title).build();
    row.set_model(Some(&gtk::StringList::new(&labels)));
    let current = settings.string(key);
    if let Some(pos) = choices.iter().position(|(v, _)| *v == current.as_str()) {
        row.set_selected(pos as u32);
    } else {
        row.set_subtitle(&format!("いまは {current}"));
    }
    let settings_cb = settings.clone();
    row.connect_selected_notify(move |combo| {
        if let Some(&(val, _)) = choices.get(combo.selected() as usize) {
            let _ = settings_cb.set_string(key, val);
            combo.set_subtitle("");
        }
    });
    row
}

fn profile_group(root: &gtk::Box) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("電源モード").build();
    let Some((name, path)) = profiles_service() else {
        let row = adw::ActionRow::builder()
            .title("電源モードを切り替えられない")
            .subtitle("power-profiles-daemon が動いていない")
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
        group.add(&row);
        group.set_description(Some(
            "通常時は powersave (balance_performance)、ゲーム時は GameMode で performance に自動切替する構成のため、競合を避けて無効にしてある",
        ));
        return group;
    };

    let profiles = available_profiles(name, path);
    if profiles.is_empty() {
        group.add(&adw::ActionRow::builder().title("選べるモードがない").build());
        return group;
    }

    let labels: Vec<&str> = profiles.iter().map(|p| profile_label(p)).collect();
    let row = adw::ComboRow::builder().title("モード").build();
    row.set_model(Some(&gtk::StringList::new(&labels)));
    if let Some(cur) = active_profile(name, path) {
        if let Some(pos) = profiles.iter().position(|p| p == &cur) {
            row.set_selected(pos as u32);
        }
    }

    let root_err = root.clone();
    let profiles_cb = profiles;
    row.connect_selected_notify(move |combo| {
        let Some(chosen) = profiles_cb.get(combo.selected() as usize) else {
            return;
        };
        if active_profile(name, path).as_deref() == Some(chosen.as_str()) {
            return;
        }
        if let Some(err) = set_profile(name, path, chosen) {
            helpers::show_error_for(&root_err, "電源モードを変えられなかった", &err);
        }
    });
    group.add(&row);
    group
}

fn idle_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings(POWER_SCHEMA)?;
    let group = adw::PreferencesGroup::builder()
        .title("操作しないとき")
        .description("しばらく触らなかったときの動き")
        .build();

    let dim = adw::SwitchRow::builder()
        .title("画面を暗くする")
        .subtitle("消灯の前に一段暗くする")
        .build();
    settings
        .bind("idle-dim", &dim, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&dim);

    let timeout_row = adw::ComboRow::builder().title("スリープするまで").build();
    let labels: Vec<&str> = IDLE_TIMEOUTS.iter().map(|(_, l)| *l).collect();
    timeout_row.set_model(Some(&gtk::StringList::new(&labels)));
    let current = settings.int("sleep-inactive-ac-timeout");
    if let Some(pos) = IDLE_TIMEOUTS.iter().position(|(v, _)| *v == current) {
        timeout_row.set_selected(pos as u32);
    } else {
        let nearest = IDLE_TIMEOUTS
            .iter()
            .enumerate()
            .min_by_key(|(_, (v, _))| (*v - current).abs())
            .map(|(i, _)| i)
            .unwrap_or(0);
        timeout_row.set_selected(nearest as u32);
        timeout_row.set_subtitle(&format!("いまは {current} 秒"));
    }
    let settings_to = settings.clone();
    timeout_row.connect_selected_notify(move |combo| {
        if let Some(&(val, _)) = IDLE_TIMEOUTS.get(combo.selected() as usize) {
            let _ = settings_to.set_int("sleep-inactive-ac-timeout", val);
            combo.set_subtitle("");
        }
    });
    group.add(&timeout_row);

    group.add(&build_enum_row(
        &settings,
        "sleep-inactive-ac-type",
        "そのときの動作",
        IDLE_ACTIONS,
    ));
    Some(group)
}

fn button_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings(POWER_SCHEMA)?;
    let group = adw::PreferencesGroup::builder().title("電源ボタン").build();
    group.add(&build_enum_row(
        &settings,
        "power-button-action",
        "押したときの動作",
        BUTTON_ACTIONS,
    ));
    Some(group)
}

// ===========================================================================
// Backend 1: Internal backlight (/sys/class/backlight/*)
// ===========================================================================

#[derive(Clone, Debug)]
struct SysfsBacklight {
    name: String,
    current: u32,
    max: u32,
}

fn list_sysfs_backlights() -> Vec<SysfsBacklight> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/backlight") else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(max) = fs::read_to_string(path.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&v| v > 0)
        else {
            continue;
        };
        let current = fs::read_to_string(path.join("brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(max)
            .min(max);
        out.push(SysfsBacklight {
            name: entry.file_name().to_string_lossy().into_owned(),
            current,
            max,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn set_sysfs_backlight(name: &str, max: u32, frac: f64) {
    let target = ((max as f64) * frac.clamp(0.05, 1.0))
        .round()
        .clamp(1.0, max as f64) as u32;
    let direct = PathBuf::from("/sys/class/backlight")
        .join(name)
        .join("brightness");
    if fs::write(&direct, format!("{target}\n")).is_ok() {
        return;
    }
    if let Some(bus) = system_bus() {
        let _ = bus.call_sync(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            "org.freedesktop.login1.Session",
            "SetBrightness",
            Some(&("backlight", name, target).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        );
    }
}

// ===========================================================================
// Backend 2: External monitor DDC/CI hardware brightness (ddcutil)
// ===========================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdcDisplay {
    pub index: u32,
    pub bus: u32,
    pub name: String,
    pub current: u32,
    pub max: u32,
}

impl DdcDisplay {
    pub fn percent(&self) -> f64 {
        if self.max == 0 {
            return 100.0;
        }
        (self.current as f64 / self.max as f64 * 100.0).clamp(0.0, 100.0)
    }
}

pub fn parse_ddcutil_detect(output: &str) -> Vec<DdcDisplay> {
    let mut displays = Vec::new();
    let mut current_idx: Option<u32> = None;
    let mut current_bus: Option<u32> = None;
    let mut current_name: Option<String> = None;

    let flush = |out: &mut Vec<DdcDisplay>,
                 idx: &mut Option<u32>,
                 bus: &mut Option<u32>,
                 name: &mut Option<String>| {
        if let (Some(i), Some(b)) = (*idx, *bus) {
            let label = name
                .take()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("外部モニター {i}"));
            out.push(DdcDisplay {
                index: i,
                bus: b,
                name: label,
                current: 100,
                max: 100,
            });
        }
        *idx = None;
        *bus = None;
        *name = None;
    };

    for raw in output.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("Display ") {
            flush(&mut displays, &mut current_idx, &mut current_bus, &mut current_name);
            let idx = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u32>().ok());
            current_idx = idx;
            continue;
        }
        if line.starts_with("Invalid display") {
            flush(&mut displays, &mut current_idx, &mut current_bus, &mut current_name);
            continue;
        }
        if current_idx.is_none() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("I2C bus:") {
            let trimmed = rest.trim();
            if let Some(bus_str) = trimmed.rsplit("i2c-").next() {
                if let Ok(bus) = bus_str.trim().parse::<u32>() {
                    current_bus = Some(bus);
                }
            }
        } else if let Some(rest) = line.strip_prefix("Monitor:") {
            let parts: Vec<&str> = rest.trim().split(':').collect();
            let model = parts.get(1).copied().unwrap_or("").trim();
            let mfg = parts.first().copied().unwrap_or("").trim();
            if !model.is_empty() {
                current_name = Some(model.to_string());
            } else if !mfg.is_empty() {
                current_name = Some(mfg.to_string());
            }
        }
    }
    flush(&mut displays, &mut current_idx, &mut current_bus, &mut current_name);
    displays
}

pub fn parse_ddcutil_vcp10(output: &str) -> Option<(u32, u32)> {
    for line in output.lines() {
        let toks: Vec<&str> = line.split_whitespace().collect();
        if toks.len() >= 5 && toks[0] == "VCP" && toks[1] == "10" && toks[2] == "C" {
            let cur = toks[3].parse::<u32>().ok()?;
            let max = toks[4].parse::<u32>().ok()?;
            if max > 0 {
                return Some((cur.min(max), max));
            }
        }
    }
    None
}

fn ddcutil_in_path() -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join("ddcutil").is_file()))
        .unwrap_or(false)
}

fn has_readable_i2c_device() -> bool {
    let Ok(entries) = fs::read_dir("/dev") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(suffix) = name_str.strip_prefix("i2c-") {
            if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(meta) = entry.metadata() {
                    if meta.file_type().is_char_device() && fs::File::open(entry.path()).is_ok() {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn probe_ddc_displays() -> Vec<DdcDisplay> {
    let Ok(out) = Command::new("ddcutil")
        .args(["detect", "--terse"])
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut list = parse_ddcutil_detect(&text);
    for disp in &mut list {
        if let Ok(vcp_out) = Command::new("ddcutil")
            .args([
                "--bus",
                &disp.bus.to_string(),
                "getvcp",
                "10",
                "--terse",
            ])
            .stderr(Stdio::null())
            .output()
        {
            if vcp_out.status.success() {
                let vcp_text = String::from_utf8_lossy(&vcp_out.stdout);
                if let Some((cur, max)) = parse_ddcutil_vcp10(&vcp_text) {
                    disp.current = cur;
                    disp.max = max;
                }
            }
        }
    }
    list
}

#[derive(Default)]
struct DdcQueueInner {
    pending: HashMap<u32, u32>,
    running: bool,
}

#[derive(Clone, Default)]
struct DdcWriter {
    inner: Arc<Mutex<DdcQueueInner>>,
}

impl DdcWriter {
    fn schedule(&self, bus: u32, raw_value: u32) {
        let should_spawn = {
            let Ok(mut st) = self.inner.lock() else {
                return;
            };
            st.pending.insert(bus, raw_value);
            if st.running {
                false
            } else {
                st.running = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || loop {
            let next = {
                let Ok(mut st) = inner.lock() else {
                    return;
                };
                if let Some((&b, &v)) = st.pending.iter().next() {
                    st.pending.remove(&b);
                    Some((b, v))
                } else {
                    st.running = false;
                    None
                }
            };
            let Some((b, v)) = next else {
                break;
            };
            let _ = Command::new("ddcutil")
                .args([
                    "--bus",
                    &b.to_string(),
                    "--noverify",
                    "setvcp",
                    "10",
                    &v.to_string(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }
}

// ===========================================================================
// Backend 3: Ringo compositor software brightness (org.ringo.Shell.Brightness)
// ===========================================================================

#[derive(Clone, Debug)]
struct RingoBrightnessState {
    service: &'static str,
    global: f64,
    outputs: Vec<(String, String, f64)>,
}

fn monitor_friendly_names() -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some((_serial, monitors, _logical, _props)) = displays::get_state() {
        for (spec, _modes, props) in monitors {
            let label = props
                .get("display-name")
                .and_then(|v| v.get::<String>())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let m = spec.2.trim();
                    if !m.is_empty() {
                        Some(m.to_string())
                    } else {
                        None
                    }
                })
                .map(|m| format!("{m} ({})", spec.0))
                .unwrap_or_else(|| spec.0.clone());
            map.insert(spec.0.clone(), label);
        }
    }
    map
}

fn query_ringo_brightness() -> Option<RingoBrightnessState> {
    let bus = session_bus()?;
    for &service in RINGO_BRIGHTNESS_SERVICES {
        let Ok(res) = bus.call_sync(
            Some(service),
            RINGO_BRIGHTNESS_PATH,
            RINGO_BRIGHTNESS_IFACE,
            "GetBrightness",
            None,
            None,
            gio::DBusCallFlags::NONE,
            1500,
            gio::Cancellable::NONE,
        ) else {
            continue;
        };
        let Some((global,)) = res.get::<(f64,)>() else {
            continue;
        };
        let mut outputs = Vec::new();
        let names = monitor_friendly_names();
        if let Ok(out_res) = bus.call_sync(
            Some(service),
            RINGO_BRIGHTNESS_PATH,
            RINGO_BRIGHTNESS_IFACE,
            "GetOutputBrightness",
            None,
            None,
            gio::DBusCallFlags::NONE,
            1500,
            gio::Cancellable::NONE,
        ) {
            if let Some((map,)) = out_res.get::<(HashMap<String, f64>,)>() {
                for (conn, val) in map {
                    let label = names.get(&conn).cloned().unwrap_or_else(|| conn.clone());
                    outputs.push((conn, label, val.clamp(0.10, 1.0)));
                }
            }
        }
        outputs.sort_by(|a, b| a.0.cmp(&b.0));
        return Some(RingoBrightnessState {
            service,
            global: global.clamp(0.10, 1.0),
            outputs,
        });
    }
    None
}

fn set_ringo_global_brightness(service: &str, value: f64) {
    let Some(bus) = session_bus() else {
        return;
    };
    let v = value.clamp(0.10, 1.0);
    let _ = bus.call_sync(
        Some(service),
        RINGO_BRIGHTNESS_PATH,
        RINGO_BRIGHTNESS_IFACE,
        "SetBrightness",
        Some(&(v,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1500,
        gio::Cancellable::NONE,
    );
}

fn set_ringo_output_brightness(service: &str, output: &str, value: f64) {
    let Some(bus) = session_bus() else {
        return;
    };
    let v = value.clamp(0.10, 1.0);
    let _ = bus.call_sync(
        Some(service),
        RINGO_BRIGHTNESS_PATH,
        RINGO_BRIGHTNESS_IFACE,
        "SetOutputBrightness",
        Some(&(output, v).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        1500,
        gio::Cancellable::NONE,
    );
}

fn reset_ringo_brightness(service: &str) {
    let Some(bus) = session_bus() else {
        return;
    };
    let _ = bus.call_sync(
        Some(service),
        RINGO_BRIGHTNESS_PATH,
        RINGO_BRIGHTNESS_IFACE,
        "ResetBrightness",
        None,
        None,
        gio::DBusCallFlags::NONE,
        1500,
        gio::Cancellable::NONE,
    );
}

// ===========================================================================
// UPower Battery Telemetry
// ===========================================================================

#[derive(Clone, Debug)]
struct BatteryDeviceInfo {
    icon_name: String,
    name: String,
    vendor: String,
    dev_type: u32,
    is_primary: bool,
    percentage: f64,
    battery_level: u32,
    state: u32,
    warning_level: u32,
    capacity: f64,
    energy: f64,
    energy_full: f64,
    energy_full_design: f64,
    energy_rate: f64,
    voltage: f64,
    time_to_empty: i64,
    time_to_full: i64,
    charge_cycles: i32,
    technology: u32,
}

#[derive(Clone, Debug, Default)]
struct UPowerSnapshot {
    available: bool,
    on_battery: bool,
    lid_is_present: bool,
    lid_is_closed: bool,
    primary: Vec<BatteryDeviceInfo>,
    peripherals: Vec<BatteryDeviceInfo>,
}

pub fn upower_device_type_label(dev_type: u32) -> &'static str {
    match dev_type {
        1 => "AC 電源",
        2 => "本体バッテリー",
        3 => "UPS",
        4 => "モニター",
        5 => "マウス",
        6 => "キーボード",
        7 => "PDA",
        8 => "スマートフォン",
        9 => "メディアプレーヤー",
        10 => "タブレット",
        11 => "コンピューター",
        12 => "ゲームコントローラー",
        13 => "ペン",
        14 => "トラックパッド",
        15 => "モデム",
        16 => "ネットワーク",
        17 => "ヘッドセット",
        18 => "スピーカー",
        19 => "ヘッドホン",
        20 => "ビデオ機器",
        21 => "オーディオ機器",
        22 => "リモコン",
        23 => "プリンター",
        24 => "スキャナー",
        25 => "カメラ",
        26 => "ウェアラブル",
        27 => "トイ",
        28 => "Bluetooth 機器",
        _ => "周辺機器",
    }
}

fn upower_device_fallback_icon(dev_type: u32, charging: bool) -> &'static str {
    match dev_type {
        2 => {
            if charging {
                "battery-good-charging-symbolic"
            } else {
                "battery-good-symbolic"
            }
        }
        3 => "uninterruptible-power-supply-symbolic",
        5 => "input-mouse-symbolic",
        6 => "input-keyboard-symbolic",
        12 => "input-gaming-symbolic",
        14 => "input-touchpad-symbolic",
        17 | 19 => "audio-headphones-symbolic",
        18 => "audio-speakers-symbolic",
        _ => "battery-good-symbolic",
    }
}

pub fn upower_state_label(state: u32) -> &'static str {
    match state {
        1 => "充電中",
        2 => "放電中",
        3 => "空",
        4 => "満充電",
        5 => "充電待ち",
        6 => "放電待ち",
        _ => "不明",
    }
}

pub fn upower_technology_label(tech: u32) -> Option<&'static str> {
    match tech {
        1 => Some("リチウムイオン"),
        2 => Some("リチウムポリマー"),
        3 => Some("リン酸鉄リチウム"),
        4 => Some("鉛蓄電池"),
        5 => Some("ニッケルカドミウム"),
        6 => Some("ニッケル水素"),
        _ => None,
    }
}

pub fn upower_battery_level_label(level: u32) -> Option<&'static str> {
    match level {
        3 => Some("低下"),
        4 => Some("残りわずか"),
        6 => Some("中"),
        7 => Some("高"),
        8 => Some("満充電"),
        _ => None,
    }
}

fn upower_warning_label(warning: u32) -> Option<&'static str> {
    match warning {
        3 => Some("残量低下"),
        4 => Some("残量危険"),
        5 => Some("すぐ充電が必要"),
        _ => None,
    }
}

pub fn format_duration_ja(seconds: i64) -> Option<String> {
    if seconds <= 0 {
        return None;
    }
    let total_min = (seconds + 30) / 60;
    let hours = total_min / 60;
    let mins = total_min % 60;
    if hours > 0 && mins > 0 {
        Some(format!("約 {hours} 時間 {mins} 分"))
    } else if hours > 0 {
        Some(format!("約 {hours} 時間"))
    } else if mins > 0 {
        Some(format!("約 {mins} 分"))
    } else {
        Some("1 分未満".to_string())
    }
}

fn get_upower_bool(bus: &gio::DBusConnection, prop: &str) -> bool {
    bus.call_sync(
        Some(UPOWER_BUS),
        UPOWER_PATH,
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&(UPOWER_BUS, prop).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    )
    .ok()
    .and_then(|res| res.get::<(glib::Variant,)>())
    .and_then(|(v,)| v.get::<bool>())
    .unwrap_or(false)
}

fn query_upower_snapshot() -> UPowerSnapshot {
    let Some(bus) = system_bus() else {
        return UPowerSnapshot::default();
    };
    let Ok(devs_res) = bus.call_sync(
        Some(UPOWER_BUS),
        UPOWER_PATH,
        UPOWER_BUS,
        "EnumerateDevices",
        None,
        None,
        gio::DBusCallFlags::NONE,
        3000,
        gio::Cancellable::NONE,
    ) else {
        return UPowerSnapshot::default();
    };
    let Some((paths,)) = devs_res.get::<(Vec<glib::Variant>,)>() else {
        return UPowerSnapshot::default();
    };

    let mut snap = UPowerSnapshot {
        available: true,
        on_battery: get_upower_bool(&bus, "OnBattery"),
        lid_is_present: get_upower_bool(&bus, "LidIsPresent"),
        lid_is_closed: get_upower_bool(&bus, "LidIsClosed"),
        primary: Vec::new(),
        peripherals: Vec::new(),
    };

    for path_v in paths {
        let Some(path) = path_v.str() else {
            continue;
        };
        if path.ends_with("/DisplayDevice") {
            continue;
        }
        let Ok(all_res) = bus.call_sync(
            Some(UPOWER_BUS),
            path,
            "org.freedesktop.DBus.Properties",
            "GetAll",
            Some(&(UPOWER_DEVICE_IFACE,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            2500,
            gio::Cancellable::NONE,
        ) else {
            continue;
        };
        let Some((props,)) = all_res.get::<(HashMap<String, glib::Variant>,)>() else {
            continue;
        };
        let get_bool = |k: &str, d: bool| props.get(k).and_then(|v| v.get::<bool>()).unwrap_or(d);
        let get_u32 = |k: &str| props.get(k).and_then(|v| v.get::<u32>()).unwrap_or(0);
        let get_i32 = |k: &str, d: i32| props.get(k).and_then(|v| v.get::<i32>()).unwrap_or(d);
        let get_i64 = |k: &str| props.get(k).and_then(|v| v.get::<i64>()).unwrap_or(0);
        let get_f64 = |k: &str| props.get(k).and_then(|v| v.get::<f64>()).unwrap_or(0.0);
        let get_str = |k: &str| {
            props
                .get(k)
                .and_then(|v| v.get::<String>())
                .unwrap_or_default()
                .trim()
                .to_string()
        };

        let dev_type = get_u32("Type");
        let is_present = get_bool("IsPresent", true);
        if dev_type == 1 || !is_present {
            continue;
        }
        let power_supply = get_bool("PowerSupply", false);
        let is_primary = power_supply || dev_type == 2 || dev_type == 3;
        let state = get_u32("State");
        let charging = matches!(state, 1 | 4 | 5);
        let model = get_str("Model");
        let vendor = get_str("Vendor");
        let name = if !model.is_empty() {
            model
        } else if !vendor.is_empty() {
            format!("{vendor} {}", upower_device_type_label(dev_type))
        } else {
            upower_device_type_label(dev_type).to_string()
        };
        let icon_name = {
            let ic = get_str("IconName");
            if !ic.is_empty() {
                ic
            } else {
                upower_device_fallback_icon(dev_type, charging).to_string()
            }
        };

        let info = BatteryDeviceInfo {
            icon_name,
            name,
            vendor,
            dev_type,
            is_primary,
            percentage: get_f64("Percentage").clamp(0.0, 100.0),
            battery_level: get_u32("BatteryLevel"),
            state,
            warning_level: get_u32("WarningLevel"),
            capacity: get_f64("Capacity"),
            energy: get_f64("Energy"),
            energy_full: get_f64("EnergyFull"),
            energy_full_design: get_f64("EnergyFullDesign"),
            energy_rate: get_f64("EnergyRate"),
            voltage: get_f64("Voltage"),
            time_to_empty: get_i64("TimeToEmpty"),
            time_to_full: get_i64("TimeToFull"),
            charge_cycles: get_i32("ChargeCycles", -1),
            technology: get_u32("Technology"),
        };
        if info.is_primary {
            snap.primary.push(info);
        } else {
            snap.peripherals.push(info);
        }
    }

    snap.primary.sort_by(|a, b| a.dev_type.cmp(&b.dev_type).then(a.name.cmp(&b.name)));
    snap.peripherals.sort_by(|a, b| a.name.cmp(&b.name));
    snap
}

// ===========================================================================
// UI Builders for `電源の詳細設定`
// ===========================================================================

fn make_battery_suffix(percentage: f64, state: u32, battery_level: u32) -> gtk::Box {
    let box_w = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    box_w.set_valign(gtk::Align::Center);

    let show_bar = percentage > 0.0 || battery_level <= 1;
    if show_bar {
        let bar = gtk::ProgressBar::new();
        bar.set_fraction((percentage / 100.0).clamp(0.0, 1.0));
        bar.set_valign(gtk::Align::Center);
        bar.add_css_class("power-battery-bar");
        if matches!(state, 1 | 4 | 5) {
            bar.add_css_class("is-charging");
        } else if percentage <= 15.0 {
            bar.add_css_class("level-low");
        } else if percentage <= 30.0 {
            bar.add_css_class("level-medium");
        } else {
            bar.add_css_class("level-high");
        }
        box_w.append(&bar);

        let pct = gtk::Label::new(Some(&format!("{:.0}%", percentage.round())));
        pct.add_css_class("settings-volume-pct");
        pct.set_xalign(1.0);
        box_w.append(&pct);
    } else if let Some(lbl_text) = upower_battery_level_label(battery_level) {
        let lbl = helpers::dim_value_label(lbl_text, false, false, None);
        box_w.append(&lbl);
    } else {
        let lbl = helpers::dim_value_label("不明", false, false, None);
        box_w.append(&lbl);
    }

    box_w
}

fn make_brightness_row<F>(
    title: &str,
    subtitle: &str,
    min_pct: f64,
    initial_pct: f64,
    on_change: F,
) -> (adw::ActionRow, gtk::Scale, gtk::Label)
where
    F: Fn(f64) + 'static,
{
    let row = adw::ActionRow::builder().title(title).build();
    if !subtitle.is_empty() {
        row.set_subtitle(subtitle);
    }
    let icon = gtk::Image::from_icon_name("display-brightness-symbolic");
    icon.add_css_class("settings-volume-icon");
    row.add_prefix(&icon);

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min_pct, 100.0, 1.0);
    helpers::disable_scale_scroll(&scale);
    scale.set_draw_value(false);
    scale.set_digits(0);
    scale.set_hexpand(false);
    scale.set_valign(gtk::Align::Center);
    scale.set_value(initial_pct.clamp(min_pct, 100.0));
    scale.add_css_class("power-brightness-scale");

    let pct = gtk::Label::new(Some(&format!("{:.0}%", initial_pct.clamp(min_pct, 100.0).round())));
    pct.add_css_class("settings-volume-pct");
    pct.set_xalign(1.0);

    let pct_cb = pct.clone();
    scale.connect_value_changed(move |s| {
        let val = s.value().clamp(min_pct, 100.0);
        pct_cb.set_label(&format!("{:.0}%", val.round()));
        on_change(val);
    });

    let controls = app_common::make_box(false, 8, "settings-range-controls");
    controls.set_valign(gtk::Align::Center);
    controls.append(&scale);
    controls.append(&pct);
    row.add_suffix(&controls);

    (row, scale, pct)
}

fn add_detail_row(group: &adw::PreferencesGroup, title: &str, value: &str) {
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&helpers::dim_value_label(value, true, false, None));
    group.add(&row);
}

fn build_battery_groups(snap: &UPowerSnapshot) -> Vec<adw::PreferencesGroup> {
    let mut groups = Vec::new();
    let summary = adw::PreferencesGroup::builder()
        .title("バッテリーの状態")
        .description("電源ソースとバッテリーの健全性・接続機器の残量")
        .build();

    if !snap.available {
        let row = adw::ActionRow::builder()
            .title("電源情報を取得できない")
            .subtitle("UPower サービスに応答がない")
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        summary.add(&row);
        groups.push(summary);
        return groups;
    }

    let source_row = adw::ActionRow::builder().title("電源ソース").build();
    if snap.on_battery {
        source_row.set_subtitle("バッテリー駆動中");
        source_row.add_prefix(&gtk::Image::from_icon_name("battery-good-symbolic"));
    } else {
        source_row.set_subtitle(if snap.primary.is_empty() {
            "AC 電源接続中（本体バッテリー非搭載のデスクトップ）"
        } else {
            "AC 電源接続中"
        });
        source_row.add_prefix(&gtk::Image::from_icon_name("ac-adapter-symbolic"));
    }
    summary.add(&source_row);

    if snap.lid_is_present {
        let lid_row = adw::ActionRow::builder().title("カバーの状態").build();
        lid_row.add_suffix(&helpers::dim_value_label(
            if snap.lid_is_closed { "閉じています" } else { "開いています" },
            false,
            false,
            None,
        ));
        summary.add(&lid_row);
    }

    for dev in &snap.primary {
        let mut sub_parts = vec![upower_state_label(dev.state).to_string()];
        if dev.state == 2 {
            if let Some(dur) = format_duration_ja(dev.time_to_empty) {
                sub_parts.push(format!("残り {dur}"));
            }
        } else if dev.state == 1 {
            if let Some(dur) = format_duration_ja(dev.time_to_full) {
                sub_parts.push(format!("満充電まで {dur}"));
            }
        }
        if let Some(warn) = upower_warning_label(dev.warning_level) {
            sub_parts.push(warn.to_string());
        }

        let header = adw::ActionRow::builder()
            .title(&dev.name)
            .subtitle(sub_parts.join("・"))
            .build();
        header.add_prefix(&gtk::Image::from_icon_name(&dev.icon_name));
        header.add_suffix(&make_battery_suffix(dev.percentage, dev.state, dev.battery_level));
        summary.add(&header);

        if dev.capacity > 0.0 {
            add_detail_row(
                &summary,
                "最大容量（健全性）",
                &format!("{:.1}%", dev.capacity),
            );
        }
        if dev.energy_rate > 0.0 {
            let rate_title = if dev.state == 1 {
                "充電電力"
            } else if dev.state == 2 {
                "消費電力"
            } else {
                "現在の電力"
            };
            add_detail_row(&summary, rate_title, &format!("{:.1} W", dev.energy_rate));
        }
        if dev.energy_full > 0.0 {
            let energy_text = if dev.energy_full_design > 0.0 {
                format!(
                    "{:.1} / {:.1} Wh（設計 {:.1} Wh）",
                    dev.energy, dev.energy_full, dev.energy_full_design
                )
            } else {
                format!("{:.1} / {:.1} Wh", dev.energy, dev.energy_full)
            };
            add_detail_row(&summary, "電力量", &energy_text);
        }
        if dev.voltage > 0.0 {
            add_detail_row(&summary, "電圧", &format!("{:.2} V", dev.voltage));
        }
        if dev.charge_cycles >= 0 {
            add_detail_row(
                &summary,
                "充放電回数",
                &format!("{} 回", dev.charge_cycles),
            );
        }
        if let Some(tech) = upower_technology_label(dev.technology) {
            add_detail_row(&summary, "バッテリー種類", tech);
        }
    }

    groups.push(summary);

    let periph_group = adw::PreferencesGroup::builder()
        .title("周辺機器のバッテリー")
        .build();
    if snap.peripherals.is_empty() {
        if snap.primary.is_empty() {
            let row = adw::ActionRow::builder()
                .title("バッテリーを搭載した機器は検出されませんでした")
                .subtitle("ワイヤレスマウスやトラックパッドを接続すると残量が表示されます")
                .build();
            periph_group.add(&row);
            groups.push(periph_group);
        }
    } else {
        for dev in &snap.peripherals {
            let mut sub_parts = vec![
                upower_device_type_label(dev.dev_type).to_string(),
                upower_state_label(dev.state).to_string(),
            ];
            if !dev.vendor.is_empty() && !dev.name.contains(&dev.vendor) {
                sub_parts.insert(0, dev.vendor.clone());
            }
            if let Some(warn) = upower_warning_label(dev.warning_level) {
                sub_parts.push(warn.to_string());
            }
            let row = adw::ActionRow::builder()
                .title(&dev.name)
                .subtitle(sub_parts.join("・"))
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(&dev.icon_name));
            row.add_suffix(&make_battery_suffix(dev.percentage, dev.state, dev.battery_level));
            periph_group.add(&row);
        }
        groups.push(periph_group);
    }

    groups
}

struct AdvancedPowerState {
    container: gtk::Box,
    page_holder: RefCell<Option<adw::PreferencesPage>>,
    ddc_writer: DdcWriter,
    ddc_probe_gen: Cell<u64>,
    refresh_pending: Cell<bool>,
}

impl AdvancedPowerState {
    fn rebuild(self: &Rc<Self>) {
        if let Some(old) = self.page_holder.borrow_mut().take() {
            self.container.remove(&old);
        }

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        // --- 画面の明るさ section ---
        let mut any_brightness = false;
        let backlights = list_sysfs_backlights();
        if !backlights.is_empty() {
            any_brightness = true;
            let bl_group = adw::PreferencesGroup::builder()
                .title("画面の明るさ")
                .description("内蔵ディスプレイのバックライト輝度")
                .build();
            for bl in backlights {
                let pct = (bl.current as f64 / bl.max as f64 * 100.0).clamp(5.0, 100.0);
                let dev_name = bl.name.clone();
                let max_v = bl.max;
                let (row, _, _) = make_brightness_row(
                    "内蔵ディスプレイ",
                    &format!("バックライト ({dev_name})"),
                    5.0,
                    pct,
                    move |val| {
                        set_sysfs_backlight(&dev_name, max_v, val / 100.0);
                    },
                );
                bl_group.add(&row);
            }
            page.add(&bl_group);
        }

        // External monitor DDC/CI hardware brightness (populated asynchronously).
        let can_probe_ddc = ddcutil_in_path() && has_readable_i2c_device();
        let ddc_group_slot: Rc<RefCell<Option<adw::PreferencesGroup>>> = Rc::new(RefCell::new(None));
        if can_probe_ddc {
            any_brightness = true;
            let ddc_group = adw::PreferencesGroup::builder()
                .title("外部モニター（ハードウェア輝度）")
                .description("DDC/CI でモニター本体の明るさを直接調整します")
                .build();
            let loading = adw::ActionRow::builder()
                .title("外部モニター（DDC/CI）を検出中…")
                .subtitle("対応モニターの I2C バスを確認しています")
                .build();
            let spinner = gtk::Spinner::new();
            spinner.start();
            loading.add_suffix(&spinner);
            ddc_group.add(&loading);
            page.add(&ddc_group);
            *ddc_group_slot.borrow_mut() = Some(ddc_group);

            let gen = self.ddc_probe_gen.get().wrapping_add(1);
            self.ddc_probe_gen.set(gen);
            let self_weak = Rc::downgrade(self);
            let group_weak = ddc_group_slot.borrow().as_ref().map(|g| g.downgrade());
            let loading_weak = loading.downgrade();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(probe_ddc_displays());
            });
            glib::timeout_add_local(Duration::from_millis(50), move || {
                let detected = match rx.try_recv() {
                    Ok(v) => v,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        return glib::ControlFlow::Continue;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        return glib::ControlFlow::Break;
                    }
                };
                let Some(st) = self_weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if st.ddc_probe_gen.get() != gen {
                    return glib::ControlFlow::Break;
                }
                let Some(group) = group_weak.as_ref().and_then(|w| w.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                if let Some(old_row) = loading_weak.upgrade() {
                    group.remove(&old_row);
                }
                if detected.is_empty() {
                    let empty = adw::ActionRow::builder()
                        .title("DDC/CI 対応モニターが見つかりませんでした")
                        .subtitle("モニター側の OSD 設定で DDC/CI が有効になっているか確認してください")
                        .build();
                    empty.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
                    group.add(&empty);
                    return glib::ControlFlow::Break;
                }
                for disp in detected {
                    let writer = st.ddc_writer.clone();
                    let bus = disp.bus;
                    let max_v = disp.max;
                    let debounce_src: Rc<RefCell<Option<glib::SourceId>>> =
                        Rc::new(RefCell::new(None));
                    let (row, _, _) = make_brightness_row(
                        &disp.name,
                        &format!("DDC/CI ハードウェア輝度 (I2C バス {bus})"),
                        0.0,
                        disp.percent(),
                        move |pct_val| {
                            let raw = ((pct_val / 100.0) * max_v as f64)
                                .round()
                                .clamp(0.0, max_v as f64) as u32;
                            if let Some(src) = debounce_src.borrow_mut().take() {
                                src.remove();
                            }
                            let writer_cb = writer.clone();
                            let slot_cb = Rc::clone(&debounce_src);
                            let id = glib::timeout_add_local_once(
                                Duration::from_millis(150),
                                move || {
                                    *slot_cb.borrow_mut() = None;
                                    writer_cb.schedule(bus, raw);
                                },
                            );
                            *debounce_src.borrow_mut() = Some(id);
                        },
                    );
                    group.add(&row);
                }
                glib::ControlFlow::Break
            });
        }

        // Compositor software brightness via `org.ringo.Shell.Brightness`.
        if let Some(ringo_br) = query_ringo_brightness() {
            any_brightness = true;
            let sw_group = adw::PreferencesGroup::builder()
                .title(if backlights_or_ddc_present(can_probe_ddc) {
                    "ソフトウェア調光"
                } else {
                    "画面の明るさ"
                })
                .description("Ringo コンポジタによる即時・モニター別の明るさ調整（再起動後も維持）")
                .build();

            let reset_btn = gtk::Button::with_label("100% に戻す");
            reset_btn.add_css_class("wallpaper-add-button");
            reset_btn.set_valign(gtk::Align::Center);
            sw_group.set_header_suffix(Some(&reset_btn));

            let syncing = Rc::new(Cell::new(false));
            let per_out_scales: Rc<RefCell<Vec<(gtk::Scale, gtk::Label)>>> =
                Rc::new(RefCell::new(Vec::new()));

            let svc_global = ringo_br.service;
            let sync_global = Rc::clone(&syncing);
            let out_scales_global = Rc::clone(&per_out_scales);
            let (global_row, global_scale, global_pct) = make_brightness_row(
                if ringo_br.outputs.len() > 1 {
                    "すべての画面"
                } else {
                    "画面の明るさ"
                },
                if ringo_br.outputs.len() > 1 {
                    "接続中の全モニターを一括調整"
                } else {
                    "ソフトウェア調光"
                },
                10.0,
                ringo_br.global * 100.0,
                move |pct_val| {
                    if sync_global.get() {
                        return;
                    }
                    sync_global.set(true);
                    set_ringo_global_brightness(svc_global, pct_val / 100.0);
                    for (sc, lb) in out_scales_global.borrow().iter() {
                        sc.set_value(pct_val);
                        lb.set_label(&format!("{:.0}%", pct_val.round()));
                    }
                    sync_global.set(false);
                },
            );
            sw_group.add(&global_row);

            if ringo_br.outputs.len() > 1 {
                for (conn, label, val) in &ringo_br.outputs {
                    let svc_out = ringo_br.service;
                    let conn_out = conn.clone();
                    let sync_out = Rc::clone(&syncing);
                    let (out_row, out_scale, out_pct) = make_brightness_row(
                        label,
                        "この画面だけ個別に調光",
                        10.0,
                        val * 100.0,
                        move |pct_val| {
                            if sync_out.get() {
                                return;
                            }
                            set_ringo_output_brightness(svc_out, &conn_out, pct_val / 100.0);
                        },
                    );
                    per_out_scales.borrow_mut().push((out_scale, out_pct));
                    sw_group.add(&out_row);
                }
            }

            let svc_reset = ringo_br.service;
            let sync_reset = Rc::clone(&syncing);
            let gs_reset = global_scale;
            let gp_reset = global_pct;
            let outs_reset = Rc::clone(&per_out_scales);
            reset_btn.connect_clicked(move |_| {
                sync_reset.set(true);
                reset_ringo_brightness(svc_reset);
                gs_reset.set_value(100.0);
                gp_reset.set_label("100%");
                for (sc, lb) in outs_reset.borrow().iter() {
                    sc.set_value(100.0);
                    lb.set_label("100%");
                }
                sync_reset.set(false);
            });

            page.add(&sw_group);
        }

        if !any_brightness {
            let fallback = adw::PreferencesGroup::builder()
                .title("画面の明るさ")
                .build();
            let row = adw::ActionRow::builder()
                .title("現在利用できる輝度調整バックエンドがありません")
                .subtitle(
                    "Ringo コンポジタ (ringo-shell) のソフトウェア調光に応答がなく、対応バックライトも見つかりません。\nモニター側の OSD 設定で DDC/CI を有効にすると I2C 経由の直接調光にも対応します。",
                )
                .build();
            row.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
            fallback.add(&row);
            page.add(&fallback);
        }

        // --- バッテリーの状態 section ---
        let snap = query_upower_snapshot();
        for g in build_battery_groups(&snap) {
            page.add(&g);
        }

        self.container.append(&page);
        *self.page_holder.borrow_mut() = Some(page);
    }

    fn schedule_refresh(self: &Rc<Self>) {
        if self.refresh_pending.replace(true) {
            return;
        }
        let self_weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            if let Some(st) = self_weak.upgrade() {
                st.refresh_pending.set(false);
                st.rebuild();
            }
        });
    }
}

fn backlights_or_ddc_present(can_probe_ddc: bool) -> bool {
    !list_sysfs_backlights().is_empty() || can_probe_ddc
}

fn build_advanced_page(nav_view: &adw::NavigationView) -> (adw::NavigationPage, Rc<AdvancedPowerState>) {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);
    outer.set_hexpand(true);

    let bar = app_common::make_box(false, 8, "settings-subpage-bar");

    let back_btn = gtk::Button::new();
    back_btn.add_css_class("flat");
    back_btn.add_css_class("settings-subpage-back");
    let back_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let back_icon = gtk::Image::from_icon_name("go-previous-symbolic");
    back_icon.set_pixel_size(14);
    let back_lbl = gtk::Label::new(Some("省エネルギー"));
    back_box.append(&back_icon);
    back_box.append(&back_lbl);
    back_btn.set_child(Some(&back_box));
    let nav_pop = nav_view.clone();
    back_btn.connect_clicked(move |_| {
        nav_pop.pop();
    });
    bar.append(&back_btn);

    let title = gtk::Label::new(Some("電源の詳細設定"));
    title.add_css_class("settings-subpage-title");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    bar.append(&title);

    let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh_btn.add_css_class("flat");
    refresh_btn.set_tooltip_text(Some("画面とバッテリーの状態を再読み込み"));
    bar.append(&refresh_btn);

    outer.append(&bar);

    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    container.set_vexpand(true);
    container.set_hexpand(true);
    outer.append(&container);

    let state = Rc::new(AdvancedPowerState {
        container,
        page_holder: RefCell::new(None),
        ddc_writer: DdcWriter::default(),
        ddc_probe_gen: Cell::new(0),
        refresh_pending: Cell::new(false),
    });

    let st_refresh = Rc::clone(&state);
    refresh_btn.connect_clicked(move |_| {
        st_refresh.rebuild();
    });

    let page = adw::NavigationPage::builder()
        .tag("power-advanced")
        .title("電源の詳細設定")
        .child(&outer)
        .build();

    (page, state)
}

pub fn build_power_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_vexpand(true);
    root.set_hexpand(true);

    let nav_view = adw::NavigationView::new();
    nav_view.set_vexpand(true);
    nav_view.set_hexpand(true);

    let main_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_box.set_vexpand(true);
    let page_holder: Rc<RefCell<Option<adw::PreferencesPage>>> = Rc::new(RefCell::new(None));

    let (adv_page, adv_state) = build_advanced_page(&nav_view);

    let rebuild_main = clone!(
        #[weak]
        root,
        #[strong]
        main_box,
        #[strong]
        page_holder,
        #[strong]
        nav_view,
        #[strong]
        adv_page,
        #[strong]
        adv_state,
        move || {
            if let Some(old) = page_holder.borrow_mut().take() {
                main_box.remove(&old);
            }
            let page = adw::PreferencesPage::new();
            page.set_vexpand(true);
            page.add(&profile_group(&root));
            if let Some(g) = idle_group() {
                page.add(&g);
            }
            if let Some(g) = button_group() {
                page.add(&g);
            }

            let adv_group = adw::PreferencesGroup::new();
            let adv_row = adw::ActionRow::builder()
                .title("電源の詳細設定")
                .subtitle("画面の明るさ、バッテリーの状態")
                .activatable(true)
                .build();
            let chevron = gtk::Image::from_icon_name("go-next-symbolic");
            chevron.set_pixel_size(14);
            chevron.add_css_class("settings-chevron");
            adv_row.add_suffix(&chevron);
            let nav_push = nav_view.clone();
            let adv_push = adv_page.clone();
            let st_push = Rc::clone(&adv_state);
            adv_row.connect_activated(move |_| {
                st_push.rebuild();
                if nav_push.find_page("power-advanced").is_none() {
                    nav_push.push(&adv_push);
                } else {
                    nav_push.push_by_tag("power-advanced");
                }
            });
            adv_group.add(&adv_row);
            page.add(&adv_group);

            main_box.append(&page);
            *page_holder.borrow_mut() = Some(page);
        }
    );

    rebuild_main();

    let main_page = adw::NavigationPage::builder()
        .tag("power-main")
        .title("省エネルギー")
        .child(&main_box)
        .build();
    nav_view.add(&main_page);
    root.append(&nav_view);

    let watchers = Rc::new(RefCell::new(Vec::new()));
    let upower_subs: Rc<RefCell<Vec<gio::SignalSubscriptionId>>> =
        Rc::new(RefCell::new(Vec::new()));

    if let Some(bus) = system_bus() {
        for &(name, _) in PROFILE_SERVICES {
            let r1 = rebuild_main.clone();
            let r2 = rebuild_main.clone();
            let id = gio::bus_watch_name(
                gio::BusType::System,
                name,
                gio::BusNameWatcherFlags::NONE,
                move |_, _, _| {
                    let r = r1.clone();
                    glib::idle_add_local_once(move || r());
                },
                move |_, _| {
                    let r = r2.clone();
                    glib::idle_add_local_once(move || r());
                },
            );
            watchers.borrow_mut().push(id);
        }

        // Subscribe to UPower device additions/removals and property changes for live battery updates.
        for member in ["DeviceAdded", "DeviceRemoved"] {
            let st_weak = Rc::downgrade(&adv_state);
            let nav_weak = nav_view.downgrade();
            let sub_id = bus.signal_subscribe(
                Some(UPOWER_BUS),
                Some(UPOWER_BUS),
                Some(member),
                Some(UPOWER_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                move |_, _, _, _, _, _| {
                    let is_visible = nav_weak
                        .upgrade()
                        .and_then(|nv| nv.visible_page_tag())
                        .is_some_and(|tag| tag == "power-advanced");
                    if is_visible {
                        if let Some(st) = st_weak.upgrade() {
                            st.schedule_refresh();
                        }
                    }
                },
            );
            upower_subs.borrow_mut().push(sub_id);
        }

        let st_weak = Rc::downgrade(&adv_state);
        let nav_weak = nav_view.downgrade();
        let props_sub = bus.signal_subscribe(
            Some(UPOWER_BUS),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| {
                let is_visible = nav_weak
                    .upgrade()
                    .and_then(|nv| nv.visible_page_tag())
                    .is_some_and(|tag| tag == "power-advanced");
                if is_visible {
                    if let Some(st) = st_weak.upgrade() {
                        st.schedule_refresh();
                    }
                }
            },
        );
        upower_subs.borrow_mut().push(props_sub);
    }

    let subs_cleanup = Rc::clone(&upower_subs);
    root.connect_unrealize(move |_| {
        for id in watchers.borrow_mut().drain(..) {
            gio::bus_unwatch_name(id);
        }
        if let Some(bus) = system_bus() {
            for sub in subs_cleanup.borrow_mut().drain(..) {
                bus.signal_unsubscribe(sub);
            }
        }
    });

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ddcutil_detect_and_skips_invalid() {
        let sample = "\
Display 1
   I2C bus:  /dev/i2c-3
   DRM connector:           card1-DP-2
   Monitor:                 ACR:VG271 P:0x85208c88

Invalid display
   I2C bus:  /dev/i2c-4
   DRM connector:           card1-DP-1

Display 2
   I2C bus:  /dev/i2c-5
   DRM connector:           card1-HDMI-A-1
   Monitor:                 IOD:LCD-GC242HX:0x01010101
";
        let list = parse_ddcutil_detect(sample);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].index, 1);
        assert_eq!(list[0].bus, 3);
        assert_eq!(list[0].name, "VG271 P");
        assert_eq!(list[1].index, 2);
        assert_eq!(list[1].bus, 5);
        assert_eq!(list[1].name, "LCD-GC242HX");
    }

    #[test]
    fn parses_ddcutil_vcp10_values() {
        assert_eq!(parse_ddcutil_vcp10("VCP 10 C 75 100\n"), Some((75, 100)));
        assert_eq!(parse_ddcutil_vcp10("VCP 10 C 128 255\n"), Some((128, 255)));
        let disp = DdcDisplay {
            index: 1,
            bus: 3,
            name: "VG271 P".to_string(),
            current: 128,
            max: 255,
        };
        assert!((disp.percent() - 50.196).abs() < 0.01);
        assert_eq!(parse_ddcutil_vcp10("VCP 10 ERR\n"), None);
        assert_eq!(parse_ddcutil_vcp10("VCP 10 C 50 0\n"), None);
    }

    #[test]
    fn formats_upower_labels_and_durations() {
        assert_eq!(format_duration_ja(0), None);
        assert_eq!(format_duration_ja(20).as_deref(), Some("1 分未満"));
        assert_eq!(format_duration_ja(1800).as_deref(), Some("約 30 分"));
        assert_eq!(format_duration_ja(7200).as_deref(), Some("約 2 時間"));
        assert_eq!(format_duration_ja(5400).as_deref(), Some("約 1 時間 30 分"));

        assert_eq!(upower_state_label(1), "充電中");
        assert_eq!(upower_state_label(2), "放電中");
        assert_eq!(upower_state_label(4), "満充電");
        assert_eq!(upower_device_type_label(2), "本体バッテリー");
        assert_eq!(upower_device_type_label(14), "トラックパッド");
        assert_eq!(upower_device_type_label(5), "マウス");
        assert_eq!(upower_technology_label(1), Some("リチウムイオン"));
        assert_eq!(upower_technology_label(0), None);
        assert_eq!(upower_battery_level_label(7), Some("高"));
        assert_eq!(upower_battery_level_label(1), None);
    }
}
