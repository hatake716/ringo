use crate::types::{DockPosition, DockSettings, Rect};
use serde::Serialize;

pub const DEFAULT_REVEAL_EDGE_PX: i32 = 2;
pub const DEFAULT_LEAVE_MARGIN_PX: i32 = 24;
pub const DEFAULT_LIGHT_PRESSURE_THRESHOLD: f64 = 12.0;
pub const DEFAULT_PRESSURE_TIMEOUT_MS: u32 = 1000;
pub const DEFAULT_AUTOHIDE_LEAVE_MS: u64 = 150;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BarrierSpec {
    pub monitor_index: i32,
    pub position: i32,
    pub threshold: f64,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutohideInput {
    pub fixed: bool,
    pub overview_visible: bool,
    pub intellihide_enabled: bool,
    pub intellihide_overlap: bool,
    pub autohide_enabled: bool,
    pub popup_open: bool,
    pub downloads_fan_open: bool,
    pub dragging: bool,
    pub key_focus_inside: bool,
    pub temp_reveal_active: bool,
    pub pointer_near_dock: bool,
    pub pointer_in_reveal_band: bool,
}

pub fn is_dock_fixed(settings: &DockSettings, mon_in_fs: bool) -> bool {
    if settings.autohide_in_fullscreen && mon_in_fs {
        return false;
    }
    if !(settings.autohide || settings.intellihide) {
        return true;
    }
    settings.dock_fixed || settings.host_fixed_here(mon_in_fs)
}

pub fn barrier_threshold_for_settings(settings: &DockSettings) -> f64 {
    if settings.require_pressure_to_show {
        if settings.pressure_threshold.is_finite() {
            settings.pressure_threshold.clamp(1.0, 1000.0)
        } else {
            100.0
        }
    } else {
        DEFAULT_LIGHT_PRESSURE_THRESHOLD
    }
}

pub fn effective_hide_delay_ms(settings: &DockSettings) -> u64 {
    if settings.hide_delay.is_finite() {
        (settings.hide_delay.clamp(0.05, 2.0) * 1000.0).round() as u64
    } else {
        DEFAULT_AUTOHIDE_LEAVE_MS
    }
}

pub fn effective_anim_duration_ms(
    settings: &DockSettings,
    cur_slide: f64,
    target_slide: f64,
) -> u32 {
    if !settings.animation_time.is_finite() {
        return 0;
    }
    let base = settings.animation_time.clamp(0.0, 2.0) * 1000.0;
    if base <= 0.0 {
        return 0;
    }
    let delta = if cur_slide.is_finite() && target_slide.is_finite() {
        (target_slide - cur_slide).abs().clamp(0.0, 1.0)
    } else {
        1.0
    };
    (base * delta).round().max(1.0) as u32
}

pub fn point_on_monitor_span(mon: Rect, pos: DockPosition, x: f64, y: f64) -> bool {
    if !x.is_finite() || !y.is_finite() || mon.width <= 0 || mon.height <= 0 {
        return false;
    }
    if pos.is_horizontal() {
        x >= f64::from(mon.x) && x < f64::from(mon.x2())
    } else {
        y >= f64::from(mon.y) && y < f64::from(mon.y2())
    }
}

pub fn point_in_reveal_band(
    mon: Rect,
    pos: DockPosition,
    edge_px: i32,
    x: f64,
    y: f64,
) -> bool {
    if !point_on_monitor_span(mon, pos, x, y) {
        return false;
    }
    let edge = edge_px.max(1);
    match pos {
        DockPosition::Bottom => y >= f64::from(mon.y2() - edge) && y <= f64::from(mon.y2()),
        DockPosition::Top => y >= f64::from(mon.y) && y <= f64::from(mon.y + edge),
        DockPosition::Left => x >= f64::from(mon.x) && x <= f64::from(mon.x + edge),
        DockPosition::Right => x >= f64::from(mon.x2() - edge) && x <= f64::from(mon.x2()),
    }
}

pub fn point_near_dock(
    mon: Rect,
    dock_rect: Rect,
    pos: DockPosition,
    leave_margin: f64,
    magnify_overhang: f64,
    x: f64,
    y: f64,
) -> bool {
    if !point_on_monitor_span(mon, pos, x, y) || dock_rect.width <= 0 || dock_rect.height <= 0 {
        return false;
    }
    let lm = if leave_margin.is_finite() {
        leave_margin.max(0.0)
    } else {
        0.0
    };
    let mo = if magnify_overhang.is_finite() {
        magnify_overhang.max(0.0)
    } else {
        0.0
    };
    let inward = lm + mo;
    let along_pad = if mo > 0.0 { mo * 0.5 } else { 0.0 };

    match pos {
        DockPosition::Bottom => {
            let min_x = (f64::from(dock_rect.x) - along_pad).max(f64::from(mon.x));
            let max_x = (f64::from(dock_rect.x2()) + along_pad).min(f64::from(mon.x2()));
            let min_y = f64::from(dock_rect.y) - inward;
            let max_y = f64::from(mon.y2());
            x >= min_x && x <= max_x && y >= min_y && y <= max_y
        }
        DockPosition::Top => {
            let min_x = (f64::from(dock_rect.x) - along_pad).max(f64::from(mon.x));
            let max_x = (f64::from(dock_rect.x2()) + along_pad).min(f64::from(mon.x2()));
            let min_y = f64::from(mon.y);
            let max_y = f64::from(dock_rect.y2()) + inward;
            x >= min_x && x <= max_x && y >= min_y && y <= max_y
        }
        DockPosition::Left => {
            let min_y = (f64::from(dock_rect.y) - along_pad).max(f64::from(mon.y));
            let max_y = (f64::from(dock_rect.y2()) + along_pad).min(f64::from(mon.y2()));
            let min_x = f64::from(mon.x);
            let max_x = f64::from(dock_rect.x2()) + inward;
            x >= min_x && x <= max_x && y >= min_y && y <= max_y
        }
        DockPosition::Right => {
            let min_y = (f64::from(dock_rect.y) - along_pad).max(f64::from(mon.y));
            let max_y = (f64::from(dock_rect.y2()) + along_pad).min(f64::from(mon.y2()));
            let min_x = f64::from(dock_rect.x) - inward;
            let max_x = f64::from(mon.x2());
            x >= min_x && x <= max_x && y >= min_y && y <= max_y
        }
    }
}

pub fn should_show_dock(i: &AutohideInput) -> bool {
    if i.overview_visible || i.fixed {
        return true;
    }
    if i.popup_open
        || i.downloads_fan_open
        || i.dragging
        || i.key_focus_inside
        || i.temp_reveal_active
        || i.pointer_near_dock
        || i.pointer_in_reveal_band
    {
        return true;
    }
    if i.intellihide_enabled {
        !i.intellihide_overlap
    } else {
        !i.autohide_enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_fixed_respects_fullscreen_and_autohide_flags() {
        let mut s = DockSettings::default();
        s.autohide = true;
        s.intellihide = false;
        s.dock_fixed = false;
        s.host_dock_autohide = true;
        s.autohide_in_fullscreen = true;
        assert!(!is_dock_fixed(&s, false));
        assert!(!is_dock_fixed(&s, true));

        // Fixed on desktop, auto-hiding in fullscreen
        s.dock_fixed = true;
        s.host_dock_autohide = false;
        assert!(is_dock_fixed(&s, false));
        assert!(!is_dock_fixed(&s, true));

        // Even if dock_fixed=false and host_dock_autohide=false, host_fixed_here makes it fixed unless fullscreen
        s.dock_fixed = false;
        assert!(is_dock_fixed(&s, false));
        assert!(!is_dock_fixed(&s, true));

        // If autohide_in_fullscreen=false and dock_fixed=true, stays fixed even in fullscreen
        s.dock_fixed = true;
        s.autohide_in_fullscreen = false;
        assert!(is_dock_fixed(&s, true));

        // Neither autohide nor intellihide -> fixed when not fullscreen-autohide
        s.autohide = false;
        s.intellihide = false;
        assert!(is_dock_fixed(&s, false));
    }

    #[test]
    fn reveal_band_all_edges_and_l_shaped_dual_monitors() {
        let left_mon = Rect::new(0, 0, 1080, 1920);
        let right_mon = Rect::new(1080, 400, 2560, 1440);

        // Bottom on right_mon (y2 = 1840)
        assert!(point_in_reveal_band(right_mon, DockPosition::Bottom, 2, 2000.0, 1839.0));
        assert!(point_in_reveal_band(right_mon, DockPosition::Bottom, 2, 1080.0, 1840.0));
        assert!(!point_in_reveal_band(right_mon, DockPosition::Bottom, 2, 2000.0, 1837.9));
        // L-shaped: point on left_mon at right_mon's bottom Y is outside right_mon X span
        assert!(!point_in_reveal_band(right_mon, DockPosition::Bottom, 2, 1079.9, 1840.0));
        assert!(!point_in_reveal_band(right_mon, DockPosition::Bottom, 2, 3640.0, 1840.0));

        // Top on left_mon
        assert!(point_in_reveal_band(left_mon, DockPosition::Top, 2, 500.0, 0.0));
        assert!(point_in_reveal_band(left_mon, DockPosition::Top, 2, 500.0, 2.0));
        assert!(!point_in_reveal_band(left_mon, DockPosition::Top, 2, 500.0, 2.1));

        // Left on left_mon
        assert!(point_in_reveal_band(left_mon, DockPosition::Left, 2, 0.0, 900.0));
        assert!(point_in_reveal_band(left_mon, DockPosition::Left, 2, 2.0, 900.0));
        assert!(!point_in_reveal_band(left_mon, DockPosition::Left, 2, 2.1, 900.0));

        // Right on right_mon (x2 = 3640)
        assert!(point_in_reveal_band(right_mon, DockPosition::Right, 2, 3638.0, 1000.0));
        assert!(point_in_reveal_band(right_mon, DockPosition::Right, 2, 3640.0, 1000.0));
        assert!(!point_in_reveal_band(right_mon, DockPosition::Right, 2, 3637.9, 1000.0));
        assert!(!point_in_reveal_band(right_mon, DockPosition::Right, 2, 3640.0, 399.9));
    }

    #[test]
    fn near_dock_all_edges_and_magnify_overhang() {
        let mon = Rect::new(1080, 400, 2560, 1440);
        // Centered bottom dock: width 800, height 68 -> x=1960..2760, y=1772..1840
        let bottom_dock = Rect::new(1960, 1772, 800, 68);
        assert!(point_near_dock(mon, bottom_dock, DockPosition::Bottom, 24.0, 0.0, 2200.0, 1750.0));
        // Off-dock side at bottom edge does NOT match near_dock
        assert!(!point_near_dock(mon, bottom_dock, DockPosition::Bottom, 24.0, 0.0, 1200.0, 1839.0));
        // Without magnify overhang, y=1710 is outside (1772 - 24 = 1748)
        assert!(!point_near_dock(mon, bottom_dock, DockPosition::Bottom, 24.0, 0.0, 2200.0, 1710.0));
        // With magnify overhang=48.0 (e.g. 2x zoom on 48px icon), y=1710 >= 1772 - 72 = 1700 stays inside
        assert!(point_near_dock(mon, bottom_dock, DockPosition::Bottom, 24.0, 48.0, 2200.0, 1710.0));

        let top_dock = Rect::new(1960, 400, 800, 68);
        assert!(point_near_dock(mon, top_dock, DockPosition::Top, 24.0, 0.0, 2200.0, 492.0));
        assert!(!point_near_dock(mon, top_dock, DockPosition::Top, 24.0, 0.0, 2200.0, 492.1));

        let left_dock = Rect::new(1080, 800, 68, 600);
        assert!(point_near_dock(mon, left_dock, DockPosition::Left, 24.0, 0.0, 1172.0, 1000.0));
        assert!(!point_near_dock(mon, left_dock, DockPosition::Left, 24.0, 0.0, 1172.1, 1000.0));

        let right_dock = Rect::new(3572, 800, 68, 600);
        assert!(point_near_dock(mon, right_dock, DockPosition::Right, 24.0, 0.0, 3548.0, 1000.0));
        assert!(!point_near_dock(mon, right_dock, DockPosition::Right, 24.0, 0.0, 3547.9, 1000.0));
    }

    #[test]
    fn should_show_dock_truth_table() {
        let base = AutohideInput {
            fixed: false,
            overview_visible: false,
            intellihide_enabled: false,
            intellihide_overlap: false,
            autohide_enabled: true,
            popup_open: false,
            downloads_fan_open: false,
            dragging: false,
            key_focus_inside: false,
            temp_reveal_active: false,
            pointer_near_dock: false,
            pointer_in_reveal_band: false,
        };
        assert!(!should_show_dock(&base));
        assert!(should_show_dock(&AutohideInput { overview_visible: true, ..base }));
        assert!(should_show_dock(&AutohideInput { fixed: true, ..base }));
        assert!(should_show_dock(&AutohideInput { popup_open: true, ..base }));
        assert!(should_show_dock(&AutohideInput { downloads_fan_open: true, ..base }));
        assert!(should_show_dock(&AutohideInput { dragging: true, ..base }));
        assert!(should_show_dock(&AutohideInput { key_focus_inside: true, ..base }));
        assert!(should_show_dock(&AutohideInput { temp_reveal_active: true, ..base }));
        assert!(should_show_dock(&AutohideInput { pointer_near_dock: true, ..base }));
        assert!(should_show_dock(&AutohideInput { pointer_in_reveal_band: true, ..base }));

        let intelli = AutohideInput {
            intellihide_enabled: true,
            intellihide_overlap: false,
            ..base
        };
        assert!(should_show_dock(&intelli));
        assert!(!should_show_dock(&AutohideInput { intellihide_overlap: true, ..intelli }));
    }

    #[test]
    fn barrier_threshold_and_anim_duration() {
        let mut s = DockSettings::default();
        s.require_pressure_to_show = false;
        assert_eq!(barrier_threshold_for_settings(&s), DEFAULT_LIGHT_PRESSURE_THRESHOLD);

        s.require_pressure_to_show = true;
        s.pressure_threshold = 80.0;
        assert_eq!(barrier_threshold_for_settings(&s), 80.0);
        s.pressure_threshold = f64::NAN;
        assert_eq!(barrier_threshold_for_settings(&s), 100.0);

        s.animation_time = 0.2;
        assert_eq!(effective_anim_duration_ms(&s, 0.0, 1.0), 200);
        assert_eq!(effective_anim_duration_ms(&s, 0.5, 1.0), 100);
        s.animation_time = 0.0;
        assert_eq!(effective_anim_duration_ms(&s, 0.0, 1.0), 0);
    }
}
