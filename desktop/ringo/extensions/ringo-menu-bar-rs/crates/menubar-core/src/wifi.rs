//! Wi-Fi AP deduplication, sorting, icon calculation, security classification,
//! and structural signature helpers.

use std::collections::BTreeMap;

use crate::i18n::{self, Lang};
use crate::snapshot::{MenuRow, ToggleMenuSnapshot, WifiIconPatch};

pub const NM_DEVICE_TYPE_WIFI: u32 = 2;
pub const NM_CONNECTIVITY_FULL: u32 = 4;

pub const NM_AP_FLAGS_PRIVACY: u32 = 0x0000_0001;
pub const NM_AP_SEC_PAIR_WEP40: u32 = 0x0000_0001;
pub const NM_AP_SEC_PAIR_WEP104: u32 = 0x0000_0002;
pub const NM_AP_SEC_PAIR_TKIP: u32 = 0x0000_0004;
pub const NM_AP_SEC_PAIR_CCMP: u32 = 0x0000_0008;
pub const NM_AP_SEC_GROUP_WEP40: u32 = 0x0000_0010;
pub const NM_AP_SEC_GROUP_WEP104: u32 = 0x0000_0020;
pub const NM_AP_SEC_GROUP_TKIP: u32 = 0x0000_0040;
pub const NM_AP_SEC_GROUP_CCMP: u32 = 0x0000_0080;
pub const NM_AP_SEC_KEY_MGMT_PSK: u32 = 0x0000_0100;
pub const NM_AP_SEC_KEY_MGMT_802_1X: u32 = 0x0000_0200;
pub const NM_AP_SEC_KEY_MGMT_SAE: u32 = 0x0000_0400;
pub const NM_AP_SEC_KEY_MGMT_OWE: u32 = 0x0000_0800;
pub const NM_AP_SEC_KEY_MGMT_OWE_TM: u32 = 0x0000_1000;
pub const NM_AP_SEC_KEY_MGMT_EAP_SUITE_B_192: u32 = 0x0000_2000;

pub const MAX_SECTION_NETWORKS: usize = 6;

/// Security characteristics of a Wi-Fi access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApSecurity {
    pub secure: bool,
    pub enterprise: bool,
}

/// Raw AP observation collected from NetworkManager over D-Bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawAccessPoint {
    pub ssid: Vec<u8>,
    pub ap_path: String,
    pub device_path: String,
    pub strength: u8,
    pub flags: u32,
    pub wpa_flags: u32,
    pub rsn_flags: u32,
    pub active: bool,
    pub known: bool,
    pub connection_path: Option<String>,
}

/// Deduplicated Wi-Fi network entry ready for sorting and rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub name: String,
    pub strength: u8,
    pub secure: bool,
    pub enterprise: bool,
    pub active: bool,
    pub known: bool,
    pub icon_name: &'static str,
    pub device_path: String,
    pub ap_path: String,
    pub connection_path: Option<String>,
}

/// Classify AP security flags into `secure` (encrypted/lock icon) and `enterprise` (802.1X).
pub fn classify_security(flags: u32, wpa_flags: u32, rsn_flags: u32) -> ApSecurity {
    let all = wpa_flags | rsn_flags;
    let ciphers = NM_AP_SEC_PAIR_WEP40
        | NM_AP_SEC_PAIR_WEP104
        | NM_AP_SEC_PAIR_TKIP
        | NM_AP_SEC_PAIR_CCMP
        | NM_AP_SEC_GROUP_WEP40
        | NM_AP_SEC_GROUP_WEP104
        | NM_AP_SEC_GROUP_TKIP
        | NM_AP_SEC_GROUP_CCMP;

    if (rsn_flags & NM_AP_SEC_KEY_MGMT_EAP_SUITE_B_192) != 0 {
        return ApSecurity {
            secure: true,
            enterprise: true,
        };
    }

    let owe_only = (flags & NM_AP_FLAGS_PRIVACY) == 0
        && (rsn_flags & (NM_AP_SEC_KEY_MGMT_OWE | NM_AP_SEC_KEY_MGMT_OWE_TM)) != 0
        && (all & (NM_AP_SEC_KEY_MGMT_PSK | NM_AP_SEC_KEY_MGMT_SAE | NM_AP_SEC_KEY_MGMT_802_1X))
            == 0;
    if owe_only {
        return ApSecurity {
            secure: false,
            enterprise: false,
        };
    }

    if (rsn_flags & NM_AP_SEC_KEY_MGMT_SAE) != 0 {
        return ApSecurity {
            secure: true,
            enterprise: false,
        };
    }
    if (rsn_flags & NM_AP_SEC_KEY_MGMT_802_1X) != 0 {
        return ApSecurity {
            secure: true,
            enterprise: true,
        };
    }
    if (rsn_flags & NM_AP_SEC_KEY_MGMT_PSK) != 0 {
        return ApSecurity {
            secure: true,
            enterprise: false,
        };
    }
    if (wpa_flags & NM_AP_SEC_KEY_MGMT_802_1X) != 0 {
        return ApSecurity {
            secure: true,
            enterprise: true,
        };
    }
    if (wpa_flags & NM_AP_SEC_KEY_MGMT_PSK) != 0 {
        return ApSecurity {
            secure: true,
            enterprise: false,
        };
    }

    let wep_or_legacy = (flags & NM_AP_FLAGS_PRIVACY) != 0 || (all & ciphers) != 0;
    ApSecurity {
        secure: wep_or_legacy,
        enterprise: false,
    }
}

/// Decode raw SSID bytes to a non-empty UTF-8 display string.
pub fn decode_ssid(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.iter().all(|&b| b == 0) {
        return None;
    }
    let trimmed = match bytes.iter().position(|&b| b == 0) {
        Some(pos) => &bytes[..pos],
        None => bytes,
    };
    if trimmed.is_empty() {
        return None;
    }
    let s = String::from_utf8_lossy(trimmed).into_owned();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Signal strength icon name matching `bar.js` thresholds (`<20`, `<40`, `<50`, `<80`, `>=80`).
pub fn signal_icon_for(strength: u8) -> &'static str {
    let quality = if strength < 20 {
        "none"
    } else if strength < 40 {
        "weak"
    } else if strength < 50 {
        "ok"
    } else if strength < 80 {
        "good"
    } else {
        "excellent"
    };
    match quality {
        "none" => "network-wireless-signal-none-symbolic",
        "weak" => "network-wireless-signal-weak-symbolic",
        "ok" => "network-wireless-signal-ok-symbolic",
        "good" => "network-wireless-signal-good-symbolic",
        _ => "network-wireless-signal-excellent-symbolic",
    }
}

/// Top-bar Wi-Fi icon name matching `bar.js` (`enabled`, device state `40..=90`, connectivity `4`).
pub fn bar_icon_for(
    enabled: bool,
    device_state: Option<u32>,
    active_ap_strength: Option<u8>,
    connectivity: u32,
) -> &'static str {
    if !enabled {
        return "network-wireless-disabled-symbolic";
    }
    let Some(state) = device_state else {
        return "network-wireless-signal-none-symbolic";
    };
    if (40..=90).contains(&state) {
        return "network-wireless-acquiring-symbolic";
    }
    let Some(strength) = active_ap_strength else {
        return "network-wireless-signal-none-symbolic";
    };
    if connectivity != NM_CONNECTIVITY_FULL {
        return "network-wireless-no-route-symbolic";
    }
    signal_icon_for(strength)
}

/// Deduplicate raw APs by UTF-8 SSID (keeping active or strongest AP and ORing
/// `active`/`known`/`secure`), then sort `active desc, known desc, strength desc, name asc`.
pub fn dedup_and_sort_networks(aps: Vec<RawAccessPoint>) -> Vec<WifiNetwork> {
    let mut groups: BTreeMap<String, WifiNetwork> = BTreeMap::new();

    for ap in aps {
        let Some(name) = decode_ssid(&ap.ssid) else {
            continue;
        };
        let sec = classify_security(ap.flags, ap.wpa_flags, ap.rsn_flags);
        let known = ap.active || ap.known;

        match groups.get_mut(&name) {
            None => {
                groups.insert(
                    name.clone(),
                    WifiNetwork {
                        name,
                        strength: ap.strength,
                        secure: sec.secure,
                        enterprise: sec.enterprise,
                        active: ap.active,
                        known,
                        icon_name: signal_icon_for(ap.strength),
                        device_path: ap.device_path,
                        ap_path: ap.ap_path,
                        connection_path: ap.connection_path,
                    },
                );
            }
            Some(existing) => {
                let was_active = existing.active;
                existing.active |= ap.active;
                existing.known |= known;
                existing.secure |= sec.secure;

                let better = (!was_active && ap.active)
                    || (was_active == ap.active && ap.strength > existing.strength);
                if better {
                    existing.strength = ap.strength;
                    existing.icon_name = signal_icon_for(ap.strength);
                    existing.enterprise = sec.enterprise;
                    existing.device_path = ap.device_path;
                    existing.ap_path = ap.ap_path;
                    if ap.connection_path.is_some() {
                        existing.connection_path = ap.connection_path;
                    }
                } else if existing.connection_path.is_none() && ap.connection_path.is_some() {
                    existing.connection_path = ap.connection_path;
                }
            }
        }
    }

    let mut list: Vec<WifiNetwork> = groups.into_values().collect();
    list.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.known.cmp(&a.known))
            .then_with(|| b.strength.cmp(&a.strength))
            .then_with(|| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            })
    });
    list
}

/// Split sorted networks into up to 6 Known (`known || active`) and up to 6 Other.
pub fn split_networks(networks: &[WifiNetwork]) -> (Vec<&WifiNetwork>, Vec<&WifiNetwork>) {
    let known = networks
        .iter()
        .filter(|n| n.known || n.active)
        .take(MAX_SECTION_NETWORKS)
        .collect();
    let other = networks
        .iter()
        .filter(|n| !(n.known || n.active))
        .take(MAX_SECTION_NETWORKS)
        .collect();
    (known, other)
}

/// Structural signature excluding signal strength / icon names so strength-only
/// refreshes update icons in-place without rebuilding menu rows or losing hover.
pub fn wifi_structural_signature(
    enabled: bool,
    hardware_enabled: bool,
    known: &[&WifiNetwork],
    other: &[&WifiNetwork],
) -> String {
    let known_sig: Vec<String> = known
        .iter()
        .map(|n| {
            format!(
                "{}\u{0001}{}\u{0001}{}",
                n.name,
                u8::from(n.active),
                u8::from(n.secure)
            )
        })
        .collect();
    let other_sig: Vec<String> = other
        .iter()
        .map(|n| format!("{}\u{0001}{}", n.name, u8::from(n.secure)))
        .collect();
    format!(
        "{}\u{0003}{}\u{0003}{}\u{0003}{}",
        enabled,
        hardware_enabled,
        known_sig.join("\u{0002}"),
        other_sig.join("\u{0002}")
    )
}

/// Build the full Wi-Fi popup menu snapshot and in-place icon patch vector.
pub fn build_wifi_menu_snapshot(
    lang: Lang,
    enabled: bool,
    hardware_enabled: bool,
    networks: &[WifiNetwork],
) -> (ToggleMenuSnapshot, String, Vec<WifiIconPatch>) {
    let active_list: &[WifiNetwork] = if enabled { networks } else { &[] };
    let (known, other) = split_networks(active_list);
    let sig = wifi_structural_signature(enabled, hardware_enabled, &known, &other);

    let mut rows = Vec::new();
    let mut icon_patches = Vec::new();

    if enabled {
        if active_list.is_empty() {
            rows.push(MenuRow::Empty {
                text: i18n::searching_networks(lang).to_string(),
            });
        } else {
            if !known.is_empty() {
                rows.push(MenuRow::Heading {
                    text: i18n::known_networks(lang).to_string(),
                });
                for net in &known {
                    rows.push(wifi_row(lang, net));
                    icon_patches.push(WifiIconPatch {
                        key: net.name.clone(),
                        icon: net.icon_name.to_string(),
                    });
                }
            }
            if !other.is_empty() {
                let heading = if known.is_empty() {
                    i18n::networks(lang)
                } else {
                    i18n::other_networks(lang)
                };
                rows.push(MenuRow::Heading {
                    text: heading.to_string(),
                });
                for net in &other {
                    rows.push(wifi_row(lang, net));
                    icon_patches.push(WifiIconPatch {
                        key: net.name.clone(),
                        icon: net.icon_name.to_string(),
                    });
                }
            }
        }
    }

    let snapshot = ToggleMenuSnapshot {
        toggle_label: i18n::wifi_title(lang).to_string(),
        enabled,
        sensitive: hardware_enabled,
        status: if hardware_enabled {
            None
        } else {
            Some(i18n::unavailable(lang).to_string())
        },
        settings_label: i18n::wifi_settings(lang).to_string(),
        rows,
    };

    (snapshot, sig, icon_patches)
}

fn wifi_row(lang: Lang, net: &WifiNetwork) -> MenuRow {
    MenuRow::Item {
        id: format!("ap:{}", net.ap_path),
        key: net.name.clone(),
        label: net.name.clone(),
        icon: net.icon_name.to_string(),
        active: net.active,
        secure: net.secure,
        note: None,
        accessible_name: if net.active {
            i18n::wifi_disconnect(lang, &net.name)
        } else {
            i18n::wifi_connect(lang, &net.name)
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_ap(
        ssid: &[u8],
        path: &str,
        strength: u8,
        active: bool,
        known: bool,
        rsn_flags: u32,
    ) -> RawAccessPoint {
        RawAccessPoint {
            ssid: ssid.to_vec(),
            ap_path: path.to_string(),
            device_path: "/org/freedesktop/NetworkManager/Devices/1".to_string(),
            strength,
            flags: if rsn_flags != 0 { NM_AP_FLAGS_PRIVACY } else { 0 },
            wpa_flags: 0,
            rsn_flags,
            active,
            known,
            connection_path: known.then(|| format!("/org/freedesktop/NetworkManager/Settings/{path}")),
        }
    }

    #[test]
    fn dedup_keeps_active_or_strongest_and_ors_flags() {
        let aps = vec![
            raw_ap(b"Office", "ap1", 92, false, false, 0),
            raw_ap(b"Office", "ap2", 58, true, false, NM_AP_SEC_KEY_MGMT_PSK),
            raw_ap(b"Guest", "ap3", 45, false, false, 0),
            raw_ap(b"Guest", "ap4", 82, false, true, NM_AP_SEC_KEY_MGMT_SAE),
            raw_ap(b"", "ap_hidden", 99, false, false, 0),
        ];

        let list = dedup_and_sort_networks(aps);
        assert_eq!(list.len(), 2);

        // Office is active so ap2 wins despite lower strength, and secure/known OR'd
        assert_eq!(list[0].name, "Office");
        assert!(list[0].active);
        assert!(list[0].known);
        assert!(list[0].secure);
        assert_eq!(list[0].strength, 58);
        assert_eq!(list[0].ap_path, "ap2");

        // Guest is known (OR'd) and keeps strongest ap4 (82%)
        assert_eq!(list[1].name, "Guest");
        assert!(!list[1].active);
        assert!(list[1].known);
        assert!(list[1].secure);
        assert_eq!(list[1].strength, 82);
        assert_eq!(list[1].ap_path, "ap4");
    }

    #[test]
    fn sorting_and_known_other_split_respect_limits() {
        let mut aps = Vec::new();
        for i in 0..8 {
            aps.push(raw_ap(
                format!("Known-{i}").as_bytes(),
                &format!("k{i}"),
                50 + i as u8,
                i == 2,
                true,
                NM_AP_SEC_KEY_MGMT_PSK,
            ));
            aps.push(raw_ap(
                format!("Other-{i}").as_bytes(),
                &format!("o{i}"),
                40 + i as u8,
                false,
                false,
                0,
            ));
        }

        let sorted = dedup_and_sort_networks(aps);
        assert_eq!(sorted[0].name, "Known-2");
        assert_eq!(sorted[1].name, "Known-7");

        let (known, other) = split_networks(&sorted);
        assert_eq!(known.len(), 6);
        assert_eq!(other.len(), 6);
        assert_eq!(known[0].name, "Known-2");
        assert_eq!(other[0].name, "Other-7");
    }

    #[test]
    fn signal_and_bar_icon_thresholds() {
        assert_eq!(signal_icon_for(0), "network-wireless-signal-none-symbolic");
        assert_eq!(signal_icon_for(19), "network-wireless-signal-none-symbolic");
        assert_eq!(signal_icon_for(20), "network-wireless-signal-weak-symbolic");
        assert_eq!(signal_icon_for(39), "network-wireless-signal-weak-symbolic");
        assert_eq!(signal_icon_for(40), "network-wireless-signal-ok-symbolic");
        assert_eq!(signal_icon_for(49), "network-wireless-signal-ok-symbolic");
        assert_eq!(signal_icon_for(50), "network-wireless-signal-good-symbolic");
        assert_eq!(signal_icon_for(79), "network-wireless-signal-good-symbolic");
        assert_eq!(signal_icon_for(80), "network-wireless-signal-excellent-symbolic");
        assert_eq!(signal_icon_for(100), "network-wireless-signal-excellent-symbolic");

        assert_eq!(
            bar_icon_for(false, Some(100), Some(90), 4),
            "network-wireless-disabled-symbolic"
        );
        assert_eq!(
            bar_icon_for(true, Some(50), None, 4),
            "network-wireless-acquiring-symbolic"
        );
        assert_eq!(
            bar_icon_for(true, Some(90), Some(80), 4),
            "network-wireless-acquiring-symbolic"
        );
        assert_eq!(
            bar_icon_for(true, Some(100), None, 4),
            "network-wireless-signal-none-symbolic"
        );
        assert_eq!(
            bar_icon_for(true, Some(100), Some(85), 3),
            "network-wireless-no-route-symbolic"
        );
        assert_eq!(
            bar_icon_for(true, Some(100), Some(85), 4),
            "network-wireless-signal-excellent-symbolic"
        );
    }

    #[test]
    fn structural_signature_ignores_strength_only_updates() {
        let nets1 = dedup_and_sort_networks(vec![
            raw_ap(b"Home", "ap1", 85, true, true, NM_AP_SEC_KEY_MGMT_PSK),
            raw_ap(b"Cafe", "ap2", 42, false, false, 0),
        ]);
        let nets2 = dedup_and_sort_networks(vec![
            raw_ap(b"Home", "ap1", 60, true, true, NM_AP_SEC_KEY_MGMT_PSK),
            raw_ap(b"Cafe", "ap2", 15, false, false, 0),
        ]);

        let (_, sig1, patch1) = build_wifi_menu_snapshot(Lang::Ja, true, true, &nets1);
        let (_, sig2, patch2) = build_wifi_menu_snapshot(Lang::Ja, true, true, &nets2);

        assert_eq!(sig1, sig2);
        assert_ne!(patch1[0].icon, patch2[0].icon);
        assert_ne!(patch1[1].icon, patch2[1].icon);
    }

    #[test]
    fn security_classification_handles_open_owe_psk_and_enterprise() {
        assert_eq!(
            classify_security(0, 0, 0),
            ApSecurity {
                secure: false,
                enterprise: false
            }
        );
        assert_eq!(
            classify_security(0, 0, NM_AP_SEC_KEY_MGMT_OWE),
            ApSecurity {
                secure: false,
                enterprise: false
            }
        );
        assert_eq!(
            classify_security(NM_AP_FLAGS_PRIVACY, 0, NM_AP_SEC_KEY_MGMT_PSK),
            ApSecurity {
                secure: true,
                enterprise: false
            }
        );
        assert_eq!(
            classify_security(NM_AP_FLAGS_PRIVACY, 0, NM_AP_SEC_KEY_MGMT_802_1X),
            ApSecurity {
                secure: true,
                enterprise: true
            }
        );
    }

    #[test]
    fn wifi_menu_snapshot_handles_disabled_empty_and_other_only() {
        let (off_snap, _, off_patches) = build_wifi_menu_snapshot(Lang::Ja, false, false, &[]);
        assert!(!off_snap.enabled);
        assert!(!off_snap.sensitive);
        assert_eq!(off_snap.status.as_deref(), Some("利用できません"));
        assert!(off_snap.rows.is_empty());
        assert!(off_patches.is_empty());

        let (empty_snap, _, _) = build_wifi_menu_snapshot(Lang::Ja, true, true, &[]);
        assert_eq!(
            empty_snap.rows,
            vec![MenuRow::Empty {
                text: "ネットワークを検索中…".to_string()
            }]
        );

        let nets = dedup_and_sort_networks(vec![raw_ap(b"Cafe", "ap1", 60, false, false, 0)]);
        let (other_snap, _, _) = build_wifi_menu_snapshot(Lang::Ja, true, true, &nets);
        assert!(matches!(
            &other_snap.rows[0],
            MenuRow::Heading { text } if text == "ネットワーク"
        ));
    }
}
