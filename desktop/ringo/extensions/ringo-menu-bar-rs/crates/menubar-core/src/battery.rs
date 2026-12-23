//! UPower battery presence, icon fallback, bar width, and fill color computation.

use crate::i18n::{self, Lang};
use crate::snapshot::BatteryMenuSnapshot;

/// Raw properties read from `org.freedesktop.UPower.Device` (`DisplayDevice`).
#[derive(Debug, Clone, PartialEq)]
pub struct RawBatteryState {
    pub is_present: bool,
    pub device_type: u32,
    pub percentage: f64,
    pub state: u32,
    pub icon_name: String,
}

impl Default for RawBatteryState {
    fn default() -> Self {
        Self {
            is_present: false,
            device_type: 0,
            percentage: 100.0,
            state: 0,
            icon_name: "battery-full-symbolic".to_string(),
        }
    }
}

/// Computed battery state for the panel button and popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryComputed {
    pub has_battery: bool,
    pub percentage: u8,
    pub is_charging: bool,
    pub icon_name: String,
    pub fill_width: i32,
    pub fill_color: &'static str,
}

/// Compute battery icon with fallback thresholds at `88/63/38/13`.
pub fn battery_icon(raw_icon: &str, pct: u8) -> String {
    if !raw_icon.is_empty() && raw_icon != "battery-missing-symbolic" {
        return raw_icon.to_string();
    }
    let level = if pct >= 88 {
        100
    } else if pct >= 63 {
        75
    } else if pct >= 38 {
        50
    } else if pct >= 13 {
        25
    } else {
        0
    };
    format!("battery-level-{level}-symbolic")
}

/// Fill color: `#0a84ff` (charging), `#ff9f0a` (low `<= 20`), `#30d158` (normal).
pub fn battery_fill_color(is_charging: bool, pct: u8) -> &'static str {
    if is_charging {
        "#0a84ff"
    } else if pct <= 20 {
        "#ff9f0a"
    } else {
        "#30d158"
    }
}

/// Progress bar fill width: `max(4, round(260 * pct / 100))`.
pub fn battery_fill_width(pct: u8) -> i32 {
    let clamped = pct.min(100) as f64;
    ((260.0 * (clamped / 100.0)).round() as i32).max(4)
}

/// Evaluate raw UPower properties into display state.
pub fn compute_battery(raw: &RawBatteryState) -> BatteryComputed {
    let has_battery = raw.is_present && (raw.device_type == 2 || raw.device_type == 3);
    let pct = raw.percentage.round().clamp(0.0, 100.0) as u8;
    let is_charging = raw.state == 1 || raw.state == 5;
    let icon_name = battery_icon(&raw.icon_name, pct);
    let fill_width = battery_fill_width(pct);
    let fill_color = battery_fill_color(is_charging, pct);

    BatteryComputed {
        has_battery,
        percentage: pct,
        is_charging,
        icon_name,
        fill_width,
        fill_color,
    }
}

/// Build the Battery popup menu snapshot from computed state.
pub fn build_battery_menu_snapshot(lang: Lang, computed: &BatteryComputed) -> BatteryMenuSnapshot {
    let pct = computed.percentage;
    let status_text = if computed.is_charging {
        i18n::charging(lang)
    } else if pct == 100 {
        i18n::fully_charged(lang)
    } else {
        i18n::on_battery(lang)
    };

    BatteryMenuSnapshot {
        pct_text: format!("{pct}%"),
        status_text: status_text.to_string(),
        fill_width: computed.fill_width,
        fill_color: computed.fill_color.to_string(),
        manager_label: i18n::system_manager(lang).to_string(),
        power_label: i18n::power_settings(lang).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_presence_requires_is_present_and_type_2_or_3() {
        assert!(
            !compute_battery(&RawBatteryState {
                is_present: false,
                device_type: 2,
                ..Default::default()
            })
            .has_battery
        );
        assert!(
            !compute_battery(&RawBatteryState {
                is_present: true,
                device_type: 1,
                ..Default::default()
            })
            .has_battery
        );
        assert!(
            compute_battery(&RawBatteryState {
                is_present: true,
                device_type: 2,
                ..Default::default()
            })
            .has_battery
        );
        assert!(
            compute_battery(&RawBatteryState {
                is_present: true,
                device_type: 3,
                ..Default::default()
            })
            .has_battery
        );
    }

    #[test]
    fn battery_icon_fallback_thresholds() {
        assert_eq!(battery_icon("", 88), "battery-level-100-symbolic");
        assert_eq!(battery_icon("battery-missing-symbolic", 87), "battery-level-75-symbolic");
        assert_eq!(battery_icon("", 63), "battery-level-75-symbolic");
        assert_eq!(battery_icon("", 62), "battery-level-50-symbolic");
        assert_eq!(battery_icon("", 38), "battery-level-50-symbolic");
        assert_eq!(battery_icon("", 37), "battery-level-25-symbolic");
        assert_eq!(battery_icon("", 13), "battery-level-25-symbolic");
        assert_eq!(battery_icon("", 12), "battery-level-0-symbolic");
        assert_eq!(
            battery_icon("battery-level-80-charging-symbolic", 80),
            "battery-level-80-charging-symbolic"
        );
    }

    #[test]
    fn battery_fill_width_and_colors() {
        assert_eq!(battery_fill_width(0), 4);
        assert_eq!(battery_fill_width(1), 4);
        assert_eq!(battery_fill_width(50), 130);
        assert_eq!(battery_fill_width(100), 260);

        assert_eq!(battery_fill_color(true, 10), "#0a84ff");
        assert_eq!(battery_fill_color(false, 20), "#ff9f0a");
        assert_eq!(battery_fill_color(false, 21), "#30d158");

        let comp = compute_battery(&RawBatteryState {
            is_present: true,
            device_type: 2,
            percentage: 19.6,
            state: 5,
            icon_name: String::new(),
        });
        assert!(comp.is_charging);
        assert_eq!(comp.percentage, 20);
        assert_eq!(comp.fill_color, "#0a84ff");
        let snap = build_battery_menu_snapshot(Lang::Ja, &comp);
        assert_eq!(snap.pct_text, "20%");
        assert_eq!(snap.status_text, "充電中");
        assert_eq!(snap.manager_label, "システム管理…");
        assert_eq!(snap.power_label, "電源設定…");
    }
}
