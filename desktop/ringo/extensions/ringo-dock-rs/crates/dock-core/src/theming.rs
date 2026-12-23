use crate::color::Rgba;
use crate::types::DockPosition;

/// Available base icon sizes matching GNOME Shell Dash.
pub const BASE_ICON_SIZES: [i32; 6] = [16, 22, 24, 32, 48, 64];

/// Compute icon size that fits within available dash cross-axis / main-axis space.
/// Matches GNOME Dash `_adjustIconSize` scaling across `[16, 22, 24, 32, 48, 64]` and `default_dash_max_icon_size`.
pub fn compute_adjusted_icon_size(
    base_max: i32,
    icon_size_fixed: bool,
    num_items: usize,
    avail_main_axis: f64,
    avail_cross_axis: f64,
    item_overhead: f64,
    scale_factor: f64,
) -> i32 {
    let base_max = base_max.clamp(16, 128);
    if icon_size_fixed || num_items == 0 || avail_main_axis <= 0.0 || avail_cross_axis <= 0.0 {
        return base_max;
    }

    let sf = scale_factor.max(1.0);
    let mut icon_sizes: Vec<i32> = BASE_ICON_SIZES
        .iter()
        .copied()
        .filter(|&s| s < base_max)
        .collect();
    icon_sizes.push(base_max);

    let max_cross = (avail_cross_axis / sf - item_overhead).max(16.0);
    let max_main_per_item = ((avail_main_axis / (num_items as f64)) / sf - item_overhead).max(16.0);
    let max_fitting = max_cross.min(max_main_per_item);

    let mut chosen = *icon_sizes.first().unwrap_or(&16);
    for size in icon_sizes {
        if f64::from(size) <= max_fitting {
            chosen = size;
        }
    }
    chosen
}

/// Compute CSS gradient string for Unity-style backlit running items.
pub fn backlit_item_gradient_css(color: Rgba, position: DockPosition) -> String {
    let dir = match position {
        DockPosition::Left => "to right",
        DockPosition::Right => "to left",
        DockPosition::Top => "to bottom",
        DockPosition::Bottom => "to top",
    };
    let start = color.with_alpha_f64(0.55).to_css_rgba();
    let mid = color.adjust_luminance(0.15).with_alpha_f64(0.30).to_css_rgba();
    let end = color.with_alpha_f64(0.10).to_css_rgba();
    format!("background-gradient-direction: none; background: linear-gradient({dir}, {start}, {mid}, {end});")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjust_icon_size_scales_down_when_dock_is_crowded() {
        let chosen = compute_adjusted_icon_size(48, false, 20, 600.0, 200.0, 12.0, 1.0);
        // 600 / 20 - 12 = 18 -> largest fitting in [16, 22, ...] is 16
        assert_eq!(chosen, 16);
    }
}
