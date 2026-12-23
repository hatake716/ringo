//! Bluetooth device filtering, icon normalization, sorting, and snapshot formatting.

use crate::i18n::{self, Lang};
use crate::snapshot::{MenuRow, ToggleMenuSnapshot};

/// Raw BlueZ `Device1` + `Battery1` observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBluetoothDevice {
    pub path: String,
    /// Advertised `Device1.Name` (empty when absent).
    pub name: String,
    pub alias: String,
    pub address: String,
    pub icon: String,
    pub connected: bool,
    pub paired: bool,
    pub battery: Option<u8>,
}

/// Normalized, sorted Bluetooth device entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub path: String,
    pub name: String,
    pub icon: String,
    pub connected: bool,
    pub paired: bool,
    pub battery: Option<u8>,
}

/// Normalize BlueZ `Icon` names (`""` or `"bluetooth"` -> `"bluetooth-active-symbolic"`,
/// otherwise ensure `"-symbolic"` suffix).
pub fn normalize_bluetooth_icon(icon: &str) -> String {
    if icon.is_empty() || icon == "bluetooth" {
        return "bluetooth-active-symbolic".to_string();
    }
    if icon.ends_with("-symbolic") {
        icon.to_string()
    } else {
        format!("{icon}-symbolic")
    }
}

/// Filter unnamed transient devices (`!paired && !connected && name.is_empty()`),
/// normalize icon & display name, and sort `connected desc, paired desc, name asc`.
pub fn build_device_list(raw: Vec<RawBluetoothDevice>) -> Vec<BluetoothDevice> {
    let mut devices: Vec<BluetoothDevice> = raw
        .into_iter()
        .filter(|d| d.paired || d.connected || !d.name.trim().is_empty())
        .map(|d| {
            let fallback_tail = d.path.rsplit('/').next().unwrap_or("device");
            let name = [d.alias.as_str(), d.name.as_str(), d.address.as_str(), fallback_tail]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("device")
                .to_string();
            BluetoothDevice {
                path: d.path,
                name,
                icon: normalize_bluetooth_icon(&d.icon),
                connected: d.connected,
                paired: d.paired,
                battery: d.battery,
            }
        })
        .collect();

    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            })
    });
    devices
}

/// Compute structural + state signature for Bluetooth popup menu diffing.
pub fn bluetooth_signature(
    available: bool,
    powered: bool,
    discovering: bool,
    devices: &[BluetoothDevice],
) -> String {
    let list = if powered { devices } else { &[] };
    let rows: Vec<String> = list
        .iter()
        .map(|d| {
            format!(
                "{}\u{0001}{}\u{0001}{}\u{0001}{}\u{0001}{}\u{0001}{}",
                d.path,
                d.name,
                d.icon,
                u8::from(d.connected),
                u8::from(d.paired),
                d.battery.map(|b| b.to_string()).unwrap_or_default()
            )
        })
        .collect();
    format!(
        "{}\u{0003}{}\u{0003}{}\u{0003}{}",
        available,
        powered,
        discovering,
        rows.join("\u{0002}")
    )
}

/// Build the Bluetooth popup menu snapshot and its signature.
pub fn build_bluetooth_menu_snapshot(
    lang: Lang,
    available: bool,
    powered: bool,
    discovering: bool,
    devices: &[BluetoothDevice],
) -> (ToggleMenuSnapshot, String) {
    let active_devices: &[BluetoothDevice] = if powered { devices } else { &[] };
    let sig = bluetooth_signature(available, powered, discovering, active_devices);

    let mut rows = Vec::new();
    if powered {
        let saved: Vec<&BluetoothDevice> = active_devices
            .iter()
            .filter(|d| d.paired || d.connected)
            .collect();
        let discovered: Vec<&BluetoothDevice> = active_devices
            .iter()
            .filter(|d| !d.paired && !d.connected)
            .collect();

        if !saved.is_empty() {
            rows.push(MenuRow::Heading {
                text: i18n::saved_devices(lang).to_string(),
            });
            for dev in &saved {
                rows.push(bt_row(lang, dev));
            }
        }
        if !discovered.is_empty() {
            rows.push(MenuRow::Heading {
                text: i18n::nearby_devices(lang).to_string(),
            });
            for dev in &discovered {
                rows.push(bt_row(lang, dev));
            }
        } else if saved.is_empty() {
            rows.push(MenuRow::Empty {
                text: if discovering {
                    i18n::searching_devices(lang).to_string()
                } else {
                    i18n::no_devices_found(lang).to_string()
                },
            });
        }
    }

    let snapshot = ToggleMenuSnapshot {
        toggle_label: i18n::bluetooth_title(lang).to_string(),
        enabled: powered,
        sensitive: available,
        status: if available {
            None
        } else {
            Some(i18n::unavailable(lang).to_string())
        },
        settings_label: i18n::bluetooth_settings(lang).to_string(),
        rows,
    };
    (snapshot, sig)
}

fn bt_row(lang: Lang, dev: &BluetoothDevice) -> MenuRow {
    MenuRow::Item {
        id: format!("dev:{}", dev.path),
        key: dev.path.clone(),
        label: dev.name.clone(),
        icon: dev.icon.clone(),
        active: dev.connected,
        secure: false,
        note: dev.battery.map(|b| format!("{b}%")),
        accessible_name: if dev.connected {
            i18n::bluetooth_disconnect(lang, &dev.name)
        } else {
            i18n::bluetooth_connect(lang, &dev.name)
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_normalization_rules() {
        assert_eq!(normalize_bluetooth_icon(""), "bluetooth-active-symbolic");
        assert_eq!(
            normalize_bluetooth_icon("bluetooth"),
            "bluetooth-active-symbolic"
        );
        assert_eq!(
            normalize_bluetooth_icon("audio-headphones"),
            "audio-headphones-symbolic"
        );
        assert_eq!(
            normalize_bluetooth_icon("input-mouse-symbolic"),
            "input-mouse-symbolic"
        );
    }

    #[test]
    fn filters_unnamed_transient_and_sorts_correctly() {
        let raw = vec![
            RawBluetoothDevice {
                path: "/org/bluez/hci0/dev_AA".into(),
                name: String::new(),
                alias: "AA-BB-CC-DD-EE-FF".into(),
                address: "AA:BB:CC:DD:EE:FF".into(),
                icon: String::new(),
                connected: false,
                paired: false,
                battery: None,
            },
            RawBluetoothDevice {
                path: "/org/bluez/hci0/dev_11".into(),
                name: "Nearby Speaker".into(),
                alias: "Nearby Speaker".into(),
                address: "11:22:33:44:55:66".into(),
                icon: "audio-card".into(),
                connected: false,
                paired: false,
                battery: None,
            },
            RawBluetoothDevice {
                path: "/org/bluez/hci0/dev_22".into(),
                name: "Zebra Keyboard".into(),
                alias: "Zebra Keyboard".into(),
                address: "22:33:44:55:66:77".into(),
                icon: "input-keyboard".into(),
                connected: false,
                paired: true,
                battery: None,
            },
            RawBluetoothDevice {
                path: "/org/bluez/hci0/dev_33".into(),
                name: "Alpha Pods".into(),
                alias: "Alpha Pods".into(),
                address: "33:44:55:66:77:88".into(),
                icon: "audio-headphones-symbolic".into(),
                connected: true,
                paired: true,
                battery: Some(90),
            },
            RawBluetoothDevice {
                path: "/org/bluez/hci0/dev_44".into(),
                name: String::new(),
                alias: "Paired Unnamed".into(),
                address: "44:55:66:77:88:99".into(),
                icon: "bluetooth".into(),
                connected: false,
                paired: true,
                battery: None,
            },
        ];

        let list = build_device_list(raw);
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].name, "Alpha Pods");
        assert_eq!(list[0].icon, "audio-headphones-symbolic");
        assert_eq!(list[1].name, "Paired Unnamed");
        assert_eq!(list[1].icon, "bluetooth-active-symbolic");
        assert_eq!(list[2].name, "Zebra Keyboard");
        assert_eq!(list[2].icon, "input-keyboard-symbolic");
        assert_eq!(list[3].name, "Nearby Speaker");
        assert_eq!(list[3].icon, "audio-card-symbolic");
    }

    #[test]
    fn bluetooth_menu_snapshot_covers_empty_searching_and_sections() {
        let (searching, _) = build_bluetooth_menu_snapshot(Lang::Ja, true, true, true, &[]);
        assert_eq!(
            searching.rows,
            vec![MenuRow::Empty {
                text: "デバイスを検索中…".to_string()
            }]
        );

        let (none, _) = build_bluetooth_menu_snapshot(Lang::Ja, true, true, false, &[]);
        assert_eq!(
            none.rows,
            vec![MenuRow::Empty {
                text: "デバイスが見つかりません".to_string()
            }]
        );

        let devs = build_device_list(vec![
            RawBluetoothDevice {
                path: "/dev/a".into(),
                name: "Pods".into(),
                alias: "Pods".into(),
                address: "11:22".into(),
                icon: "audio-headset".into(),
                connected: true,
                paired: true,
                battery: Some(75),
            },
            RawBluetoothDevice {
                path: "/dev/b".into(),
                name: "Mouse".into(),
                alias: "Mouse".into(),
                address: "33:44".into(),
                icon: "input-mouse".into(),
                connected: false,
                paired: false,
                battery: None,
            },
        ]);
        let (snap, sig) = build_bluetooth_menu_snapshot(Lang::Ja, true, true, false, &devs);
        assert!(!sig.is_empty());
        assert_eq!(snap.rows.len(), 4);
        assert!(matches!(&snap.rows[0], MenuRow::Heading { text } if text == "登録済みのデバイス"));
        assert!(matches!(&snap.rows[1], MenuRow::Item { note: Some(n), active: true, .. } if n == "75%"));
        assert!(matches!(&snap.rows[2], MenuRow::Heading { text } if text == "近くのデバイス"));
    }
}
