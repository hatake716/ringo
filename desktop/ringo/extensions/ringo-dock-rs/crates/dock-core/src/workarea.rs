use crate::types::Rect;

pub const RESIZING_TOP_PRESERVE_MS: u32 = 500;

/// Overhang reservation matching `pulsar-dock-workarea.js` (`WINDOW_GAP = 8 * scale`):
/// reserves a compact gap above the resting dock bar without permanently pushing
/// windows away by the hover magnification height.
pub fn compute_overhang(
    scale_factor: f64,
    _dock_magnification: bool,
    _magnification_factor: f64,
    _icon_size: i32,
) -> f64 {
    let scale = scale_factor.max(1.0);
    8.0 * scale
}

/// Computes the invisible `#pulsar-dock-workarea` strut geometry and overhang gap
/// for a bottom-edge fixed dock.
pub fn compute_workarea_strut(
    monitor: Rect,
    box_height: f64,
    scale_factor: f64,
    dock_magnification: bool,
    magnification_factor: f64,
    icon_size: i32,
) -> Option<(Rect, f64)> {
    if monitor.width <= 0 || monitor.height <= 1 || box_height <= 0.0 {
        return None;
    }
    let overhang = compute_overhang(
        scale_factor,
        dock_magnification,
        magnification_factor,
        icon_size,
    );
    let height = ((box_height + overhang).ceil() as i32).min(monitor.height - 1).max(1);
    let top = monitor.y + monitor.height - height;
    Some((Rect::new(monitor.x, top, monitor.width, height), overhang))
}

/// Computes the adjusted frame `(x, y, width, height)` for a floating window
/// colliding with a bottom dock workarea strut. Returns `None` if no adjustment is needed.
pub fn compute_floating_fit(
    work_area: Rect,
    frame: Rect,
    strut_y: i32,
    allows_move: bool,
    allows_resize: bool,
    min_height_opt: Option<i32>,
    preserve_top_edge: bool,
) -> Option<Rect> {
    if !allows_move || frame.width <= 0 || frame.height <= 0 {
        return None;
    }
    let bottom = (work_area.y + work_area.height).min(strut_y);
    if frame.y + frame.height <= bottom {
        return None;
    }

    let mut height = frame.height;
    if allows_resize {
        let min_height = min_height_opt.unwrap_or(1).max(1);
        let top = if preserve_top_edge { frame.y } else { work_area.y };
        let max_h = (bottom - work_area.y.max(top)).max(min_height);
        height = height.min(max_h);
    }
    let y = work_area.y.max(bottom - height);
    if y == frame.y && height == frame.height {
        return None;
    }
    Some(Rect::new(frame.x, y, frame.width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overhang_floor_and_magnify_scaling() {
        assert_eq!(compute_overhang(1.0, false, 2.0, 48), 8.0);
        assert_eq!(compute_overhang(1.0, true, 1.5, 48), 8.0);
        assert_eq!(compute_overhang(2.0, true, 2.0, 48), 16.0);
    }

    #[test]
    fn strut_positions_at_monitor_bottom() {
        let mon = Rect::new(0, 0, 1920, 1080);
        let (strut, gap) = compute_workarea_strut(mon, 60.0, 1.0, true, 2.0, 48).unwrap();
        assert_eq!(gap, 8.0);
        assert_eq!(strut.height, 68);
        assert_eq!(strut.y, 1080 - 68);
        assert_eq!(strut.width, 1920);
    }

    #[test]
    fn floating_fit_preserves_size_or_top_edge_on_south_resize() {
        let wa = Rect::new(0, 32, 1920, 1048);
        // Window overlapping dock strut at y=989: fits by moving up first when small.
        let small = Rect::new(100, 600, 800, 450);
        let fit_small = compute_floating_fit(wa, small, 989, true, true, Some(200), false).unwrap();
        assert_eq!(fit_small, Rect::new(100, 989 - 450, 800, 450));

        // Tall window after south resize: preserves top edge (frame.y = 100) and shrinks height.
        let tall = Rect::new(100, 100, 800, 950);
        let fit_tall = compute_floating_fit(wa, tall, 989, true, true, Some(200), true).unwrap();
        assert_eq!(fit_tall, Rect::new(100, 100, 800, 889));
    }
}
