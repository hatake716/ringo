use std::f64::consts::PI;

use crate::types::{DockPosition, Rect, RectF};

pub const PULSAR_MAGNIFY_ZOOM: f64 = 2.0;
pub const PULSAR_MAGNIFY_EXTENT: f64 = 7.0;
pub const PULSAR_MAGNIFY_CONVEXITY: f64 = 1.0;
pub const PULSAR_MAGNIFY_SETTLE_MS: f64 = 80.0;
pub const PULSAR_MAGNIFY_TIME_CONSTANTS: f64 = 2.0;
pub const PULSAR_MAGNIFY_EPSILON: f64 = 0.01;
pub const PULSAR_MAGNIFY_LAUNCH_PIN_MS: u32 = 10_000;
pub const PULSAR_MAGNIFY_LEAVE_MARGIN: f64 = 32.0;
pub const PULSAR_MAGNIFY_PERP_ENTER: f64 = 2.0;
pub const PULSAR_MAGNIFY_PERP_LEAVE: f64 = 4.0;
pub const PULSAR_MAGNIFY_LAUNCH_GRACE_FRAMES: u32 = 30;
pub const PULSAR_MAGNIFY_CLICK_SLOP: f64 = 8.0;
pub const PULSAR_MAGNIFY_LONG_PRESS_MS: u32 = 500;
pub const PULSAR_MAGNIFY_DRAG_SETTLE_MS: u32 = 150;
pub const PULSAR_MAGNIFY_DRAG_THRESHOLD: f64 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MagnifyItemInput {
    pub center: f64,
    pub length: f64,
    pub magnifies: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MagnifyItemOutput {
    pub level: f64,
    pub translation: f64,
}

/// Golden Gate cosine-bell magnification curve with cursor locking and monitor
/// workarea clamping (prevents left/right clipping on edge icons).
#[allow(clippy::too_many_arguments)]
pub fn compute_pulsar_magnification(
    items: &[MagnifyItemInput],
    cursor: f64,
    icon_size: f64,
    zoom: f64,
    extent: f64,
    convexity: f64,
    work_start: f64,
    work_end: f64,
) -> Vec<MagnifyItemOutput> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    if !cursor.is_finite()
        || !icon_size.is_finite()
        || !zoom.is_finite()
        || !extent.is_finite()
        || !convexity.is_finite()
        || items
            .iter()
            .any(|i| !i.center.is_finite() || !i.length.is_finite())
    {
        return vec![MagnifyItemOutput::default(); n];
    }
    let radius = icon_size * extent / 2.0;
    let mut levels = Vec::with_capacity(n);
    let mut growths = Vec::with_capacity(n);

    for item in items {
        let dist = (cursor - item.center).abs();
        let level = if item.magnifies && radius > 0.0 && dist < radius {
            (((dist * PI / radius).cos() + 1.0) / 2.0).powf(convexity)
        } else {
            0.0
        };
        let growth = icon_size * (zoom - 1.0) * level;
        levels.push(level);
        growths.push(growth);
    }

    let mut shifted = Vec::with_capacity(n);
    shifted.push(items[0].center);
    for i in 1..n {
        let prev_s = shifted[i - 1];
        let next_s = prev_s
            + (items[i].center - items[i - 1].center)
            + (growths[i - 1] + growths[i]) / 2.0;
        shifted.push(next_s);
    }

    let mapped_cursor = if cursor <= items[0].center {
        shifted[0] - (items[0].center - cursor)
    } else {
        let mut mapped = None;
        for i in 1..n {
            if cursor <= items[i].center {
                let span = items[i].center - items[i - 1].center;
                let progress = if span > 0.0 {
                    (cursor - items[i - 1].center) / span
                } else {
                    0.0
                };
                mapped = Some(shifted[i - 1] + progress * (shifted[i] - shifted[i - 1]));
                break;
            }
        }
        mapped.unwrap_or_else(|| shifted[n - 1] + (cursor - items[n - 1].center))
    };

    let raw_offset = cursor - mapped_cursor;
    let offset = if work_end.is_finite() && work_start.is_finite() && work_end > work_start {
        let row_start = shifted[0] - (items[0].length + growths[0]) / 2.0;
        let row_end = shifted[n - 1] + (items[n - 1].length + growths[n - 1]) / 2.0;
        let min_off = work_start - row_start;
        let max_off = work_end - row_end;
        if !min_off.is_finite() || !max_off.is_finite() || min_off > max_off {
            raw_offset
        } else {
            raw_offset.clamp(min_off, max_off)
        }
    } else {
        raw_offset
    };

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let tr = shifted[i] + offset - items[i].center;
        out.push(MagnifyItemOutput {
            level: if levels[i].is_finite() { levels[i] } else { 0.0 },
            translation: if tr.is_finite() { tr } else { 0.0 },
        });
    }
    out
}

/// First-order exponential smoothing factor (`tau = 80ms / 2 = 0.04s`):
/// `1 - exp(-dt / 0.04)`.
pub fn magnify_smoothing_factor(dt_us: i64) -> f64 {
    if dt_us <= 0 {
        return 0.0;
    }
    let time_constant = (PULSAR_MAGNIFY_SETTLE_MS / PULSAR_MAGNIFY_TIME_CONSTANTS) / 1000.0;
    let dt_s = (dt_us as f64) / 1_000_000.0;
    1.0 - (-dt_s / time_constant).exp()
}

/// Steps `current` toward `target` by `factor`, returning `(next, settled)`.
pub fn ease_step(current: f64, target: f64, factor: f64) -> (f64, bool) {
    let next = current + (target - current) * factor;
    if (target - next).abs() < PULSAR_MAGNIFY_EPSILON {
        (target, true)
    } else {
        (next, false)
    }
}

/// Displaced clone retention check (`|tx| > 0.5 || level > 0.001`).
pub fn is_displaced(applied_translation: f64, level: f64) -> bool {
    applied_translation.abs() > 0.5 || level > 0.001
}

/// Hover region containment test matching `_pulsarMagnifyContains`.
#[allow(clippy::too_many_arguments)]
pub fn magnify_contains(
    position: DockPosition,
    box_rect: RectF,
    icon_near: f64,
    icon_far: f64,
    icon_size: f64,
    zoom: f64,
    mag_active: bool,
    pointer_x: f64,
    pointer_y: f64,
) -> bool {
    if !icon_near.is_finite()
        || !icon_far.is_finite()
        || box_rect.right <= box_rect.left
        || box_rect.bottom <= box_rect.top
    {
        return false;
    }

    let perp = if mag_active {
        PULSAR_MAGNIFY_PERP_LEAVE
    } else {
        PULSAR_MAGNIFY_PERP_ENTER
    };
    let growth = icon_size * (zoom - 1.0);
    let air = if mag_active { growth } else { 0.0 };
    let axis_margin = icon_size / 2.0
        + if mag_active {
            PULSAR_MAGNIFY_LEAVE_MARGIN
        } else {
            0.0
        };

    let (left, right, top, bottom) = if position.is_horizontal() {
        let l = box_rect.left - axis_margin - growth;
        let r = box_rect.right + axis_margin + growth;
        let mut t = icon_near - perp;
        let mut b = icon_far + perp;
        if position == DockPosition::Bottom {
            t -= air;
        } else {
            b += air;
        }
        (l, r, t, b)
    } else {
        let t = box_rect.top - axis_margin - growth;
        let b = box_rect.bottom + axis_margin + growth;
        let mut l = icon_near - perp;
        let mut r = icon_far + perp;
        if position == DockPosition::Right {
            l -= air;
        } else {
            r += air;
        }
        (l, r, t, b)
    };

    pointer_x >= left && pointer_x < right && pointer_y >= top && pointer_y < bottom
}

/// Screen rect of a magnified clone anchored on the bar-side pivot.
pub fn magnify_picture_rect(
    position: DockPosition,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    zoom: f64,
    level: f64,
) -> RectF {
    let scale = 1.0 + (zoom - 1.0) * level;
    let cx = x + width / 2.0;
    let cy = y + height / 2.0;

    let mut top = cy - (height * scale) / 2.0;
    let mut bottom = cy + (height * scale) / 2.0;
    let mut left = cx - (width * scale) / 2.0;
    let mut right = cx + (width * scale) / 2.0;

    match position {
        DockPosition::Bottom => {
            bottom = y + height;
            top = bottom - (height * scale);
        }
        DockPosition::Top => {
            top = y;
            bottom = top + (height * scale);
        }
        DockPosition::Left => {
            left = x;
            right = left + (width * scale);
        }
        DockPosition::Right => {
            right = x + width;
            left = right - (width * scale);
        }
    }

    RectF {
        left,
        top,
        right,
        bottom,
    }
}

/// Positions a hover label above/beside the magnified item and clamps to `monitor`.
#[allow(clippy::too_many_arguments)]
pub fn magnified_label_position(
    position: DockPosition,
    item_x: f64,
    item_y: f64,
    item_w: f64,
    item_h: f64,
    label_w: f64,
    label_h: f64,
    zoom: f64,
    level: f64,
    monitor: Option<Rect>,
) -> (f64, f64) {
    const GAP: f64 = 6.0;
    let pic = magnify_picture_rect(position, item_x, item_y, item_w, item_h, zoom, level);
    let cx = item_x + item_w / 2.0;
    let cy = item_y + item_h / 2.0;

    let (mut lx, mut ly) = match position {
        DockPosition::Bottom => (cx - label_w / 2.0, pic.top - label_h - GAP),
        DockPosition::Top => (cx - label_w / 2.0, pic.bottom + GAP),
        DockPosition::Left => (pic.left - label_w - GAP, cy - label_h / 2.0),
        DockPosition::Right => (pic.right + GAP, cy - label_h / 2.0),
    };

    if let Some(m) = monitor {
        let min_x = m.x as f64;
        let max_x = (m.x + m.width) as f64 - label_w;
        let min_y = m.y as f64;
        let max_y = (m.y + m.height) as f64 - label_h;
        if max_x >= min_x {
            lx = lx.clamp(min_x, max_x);
        }
        if max_y >= min_y {
            ly = ly.clamp(min_y, max_y);
        }
    }

    (lx, ly)
}

/// Urgent icon wiggle angle in degrees (matches `IconAnimator` timeline `progress in [0, 1)`).
pub fn urgent_wiggle_deg(progress: f64) -> f64 {
    if progress < 1.0 / 6.0 {
        15.0 * (progress * 24.0 * PI).sin()
    } else {
        0.0
    }
}

/// Parabolic launch/icon-animator bounce offset (3 bounces per timeline cycle).
pub fn parabolic_bounce_offset(progress: f64, height: f64) -> f64 {
    let bounce_progress = (progress * 3.0).rem_euclid(1.0);
    -height.abs() * 4.0 * bounce_progress * (1.0 - bounce_progress)
}

/// Smooth parabolic launch hop + squash/stretch state for an icon launch cycle.
/// Period: press 90ms, then loop (rise 1050ms + fall 1350ms + recover 260ms = 2660ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchBouncePose {
    pub translation_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
}

pub fn eval_launch_bounce(elapsed_ms: f64, icon_size: f64, use_press: bool, bounce_enabled: bool) -> LaunchBouncePose {
    let base_height = (icon_size.max(16.0)) * 0.55;
    let t = if use_press {
        if elapsed_ms < 90.0 {
            let p = (elapsed_ms / 90.0).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - p) * (1.0 - p);
            let s = 1.0 + (0.88 - 1.0) * ease;
            return LaunchBouncePose {
                translation_y: 0.0,
                scale_x: s,
                scale_y: s,
            };
        }
        elapsed_ms - 90.0
    } else {
        elapsed_ms
    };

    if !bounce_enabled {
        return LaunchBouncePose {
            translation_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
        };
    }

    const RISE: f64 = 1050.0;
    const FALL: f64 = 1350.0;
    const RECOVER: f64 = 260.0;
    const CYCLE: f64 = RISE + FALL + RECOVER;
    let phase = t.rem_euclid(CYCLE);

    if phase < RISE {
        let p = phase / RISE;
        let ease = 1.0 - (1.0 - p) * (1.0 - p);
        LaunchBouncePose {
            translation_y: -base_height * ease,
            scale_x: 1.0 + (0.96 - 1.0) * ease,
            scale_y: 1.0 + (1.05 - 1.0) * ease,
        }
    } else if phase < RISE + FALL {
        let p = (phase - RISE) / FALL;
        let ease = p * p;
        LaunchBouncePose {
            translation_y: -base_height * (1.0 - ease),
            scale_x: 0.96 + (1.04 - 0.96) * ease,
            scale_y: 1.05 + (0.95 - 1.05) * ease,
        }
    } else {
        let p = (phase - RISE - FALL) / RECOVER;
        let ease = 1.0 - (1.0 - p) * (1.0 - p);
        LaunchBouncePose {
            translation_y: 0.0,
            scale_x: 1.04 + (1.0 - 1.04) * ease,
            scale_y: 0.95 + (1.0 - 0.95) * ease,
        }
    }
}

/// Picks the slot index whose resting center is closest to `cursor_main`.
pub fn compute_drag_target_index(
    resting_centers: &[f64],
    cursor_main: f64,
    fallback_idx: usize,
) -> usize {
    if resting_centers.is_empty() {
        return 0;
    }
    let fallback = fallback_idx.min(resting_centers.len() - 1);
    if !cursor_main.is_finite() {
        return fallback;
    }
    let mut best_idx = fallback;
    let mut best_dist = f64::INFINITY;
    for (i, &c) in resting_centers.iter().enumerate() {
        if !c.is_finite() {
            continue;
        }
        let d = (cursor_main - c).abs();
        if d < best_dist {
            best_dist = d;
            best_idx = i;
        }
    }
    best_idx
}

/// Computes per-slot visual translations when dragging slot `from_idx` to `to_idx`.
/// Neighboring slots between `from_idx` and `to_idx` shift by one slot to make room.
pub fn compute_drag_slot_translations(
    resting_centers: &[f64],
    from_idx: usize,
    to_idx: usize,
) -> Vec<f64> {
    let n = resting_centers.len();
    let mut out = vec![0.0; n];
    if n < 2 || from_idx >= n || to_idx >= n || from_idx == to_idx {
        return out;
    }
    if from_idx < to_idx {
        for i in (from_idx + 1)..=to_idx.min(n - 1) {
            let d = resting_centers[i - 1] - resting_centers[i];
            if d.is_finite() {
                out[i] = d;
            }
        }
    } else {
        for i in to_idx..from_idx.min(n) {
            let d = resting_centers[i + 1] - resting_centers[i];
            if d.is_finite() {
                out[i] = d;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_bell_peaks_at_cursor_and_clamps_left_edge() {
        // Cursor near the very left edge of a tight workarea [100, 500].
        let items = [
            MagnifyItemInput { center: 124.0, length: 48.0, magnifies: true },
            MagnifyItemInput { center: 180.0, length: 48.0, magnifies: true },
            MagnifyItemInput { center: 236.0, length: 48.0, magnifies: true },
        ];
        let out = compute_pulsar_magnification(&items, 110.0, 48.0, 2.0, 7.0, 1.0, 100.0, 500.0);
        assert_eq!(out.len(), 3);
        assert!(out[0].level > out[1].level);
        // Left edge of the first magnified icon must not clip below work_start (100.0).
        let growth0 = 48.0 * (2.0 - 1.0) * out[0].level;
        let left_edge = items[0].center + out[0].translation - (items[0].length + growth0) / 2.0;
        assert!(left_edge >= 100.0 - 1e-6, "left_edge={left_edge} clipped!");
    }

    #[test]
    fn non_magnifying_separator_travels_with_zero_level() {
        let items = [
            MagnifyItemInput { center: 100.0, length: 48.0, magnifies: true },
            MagnifyItemInput { center: 130.0, length: 8.0, magnifies: false },
            MagnifyItemInput { center: 160.0, length: 48.0, magnifies: true },
        ];
        let out = compute_pulsar_magnification(&items, 130.0, 48.0, 2.0, 7.0, 1.0, 0.0, 1920.0);
        assert_eq!(out[1].level, 0.0);
        assert!(out[0].level > 0.5 && out[2].level > 0.5);
        assert!(out[0].translation < -1.0);
        assert!(out[2].translation > 1.0);
    }

    #[test]
    fn smoothing_factor_matches_40ms_tau() {
        assert_eq!(magnify_smoothing_factor(0), 0.0);
        let f_40ms = magnify_smoothing_factor(40_000);
        assert!((f_40ms - (1.0 - (-1.0_f64).exp())).abs() < 1e-9);
        let (val, settled) = ease_step(0.995, 1.0, 0.5);
        assert_eq!(val, 1.0);
        assert!(settled);
    }

    #[test]
    fn displaced_clone_rules() {
        assert!(is_displaced(0.6, 0.0));
        assert!(is_displaced(0.0, 0.002));
        assert!(!is_displaced(0.4, 0.0005));
    }

    #[test]
    fn launch_bounce_and_urgent_wiggle_curves() {
        assert_eq!(urgent_wiggle_deg(0.0), 0.0);
        assert!(urgent_wiggle_deg(1.0 / 48.0) > 10.0);
        assert_eq!(urgent_wiggle_deg(0.5), 0.0);

        let mid = parabolic_bounce_offset(1.0 / 6.0, 18.0);
        assert!((mid + 18.0).abs() < 1e-9);

        let press = eval_launch_bounce(89.9, 48.0, true, true);
        assert!((press.scale_x - 0.88).abs() < 1e-3);
        let apex = eval_launch_bounce(90.0 + 1050.0, 48.0, true, true);
        assert!(apex.translation_y < -20.0);
    }

    #[test]
    fn hover_containment_hysteresis() {
        let box_rect = RectF { left: 400.0, top: 1010.0, right: 800.0, bottom: 1080.0 };
        // Above icon top by 20px: cold misses, active hits.
        assert!(!magnify_contains(
            DockPosition::Bottom,
            box_rect,
            1020.0,
            1068.0,
            48.0,
            2.0,
            false,
            600.0,
            1000.0,
        ));
        assert!(magnify_contains(
            DockPosition::Bottom,
            box_rect,
            1020.0,
            1068.0,
            48.0,
            2.0,
            true,
            600.0,
            1000.0,
        ));
    }

    #[test]
    fn picture_rect_preserves_square_aspect_and_anchors_edge() {
        for pos in [
            DockPosition::Bottom,
            DockPosition::Top,
            DockPosition::Left,
            DockPosition::Right,
        ] {
            let r = magnify_picture_rect(pos, 100.0, 200.0, 32.0, 32.0, 2.0, 1.0);
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            assert!((w - 64.0).abs() < 1e-9, "{pos:?} width={w}");
            assert!((h - 64.0).abs() < 1e-9, "{pos:?} height={h}");
        }
    }

    #[test]
    fn compute_magnification_ignores_nan_inputs() {
        let items = [
            MagnifyItemInput { center: f64::NAN, length: 32.0, magnifies: true },
            MagnifyItemInput { center: 100.0, length: 32.0, magnifies: true },
        ];
        let out = compute_pulsar_magnification(&items, 100.0, 32.0, 2.0, 7.0, 1.0, 0.0, 1920.0);
        assert_eq!(out, vec![MagnifyItemOutput::default(); 2]);
    }

    #[test]
    fn drag_target_index_and_slot_translations() {
        let centers = [100.0, 160.0, 220.0, 280.0];
        assert_eq!(compute_drag_target_index(&centers, 215.0, 0), 2);
        assert_eq!(compute_drag_target_index(&centers, 999.0, 0), 3);
        assert_eq!(compute_drag_target_index(&centers, f64::NAN, 1), 1);

        // Dragging slot 0 forward to slot 2 shifts slots 1 and 2 left.
        assert_eq!(
            compute_drag_slot_translations(&centers, 0, 2),
            vec![0.0, -60.0, -60.0, 0.0]
        );
        // Dragging slot 3 backward to slot 1 shifts slots 1 and 2 right.
        assert_eq!(
            compute_drag_slot_translations(&centers, 3, 1),
            vec![0.0, 60.0, 60.0, 0.0]
        );
        // Same slot produces no shift.
        assert_eq!(
            compute_drag_slot_translations(&centers, 2, 2),
            vec![0.0, 0.0, 0.0, 0.0]
        );

        // RTL ordering (right-to-left centers decreasing).
        let rtl_centers = [280.0, 220.0, 160.0, 100.0];
        assert_eq!(compute_drag_target_index(&rtl_centers, 165.0, 0), 2);
        assert_eq!(
            compute_drag_slot_translations(&rtl_centers, 0, 2),
            vec![0.0, 60.0, 60.0, 0.0]
        );
    }
}
