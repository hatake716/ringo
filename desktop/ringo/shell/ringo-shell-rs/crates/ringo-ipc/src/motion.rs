//! Canonical macOS / macOS 26 Liquid Glass motion curves, timing constants, and
//! anchor-pivot helpers shared by `ringo-comp` (compositor) and `ringo-ui` (chrome).
//!
//! Durations and curves are synchronized with Ringo's proven macOS motion policy:
//! - App window open: 220ms `ease_out_quint`, scale `0.96 -> 1.0` from center
//! - App window close: 140ms `ease_in_quad`, scale `1.0 -> 0.97` toward center
//! - Spotlight open: 180ms `ease_out_quint`, scale `0.95 -> 1.0`, `-8px -> 0`
//! - Minimize / Unminimize (Magic Lamp / Genie): 420ms `ease_in_out_cubic`
//! - Tile / Maximize / Restore geometry glide: 260ms `ease_out_quint`
//! - Spaces (Workspace switch): 420ms `ease_out_quint`
//! - Menus / System Tray / Control Center / Notch bloom:
//!   - Geometry: 280ms `ease_out_back` (~0.8% overshoot, scale `0.92 -> 1.0`)
//!   - Opacity: 160ms `ease_out_quad` (strictly monotonic `[0, 1]`, never overshoots!)
//!   - Dismiss: 150ms `ease_in_cubic`, scale `1.0 -> 0.97`, opacity `1 -> 0`
//! - Notification Center & Banners: 280ms `ease_out_expo` slide-in / 150ms `ease_in_cubic` slide-out

use std::time::Duration;

// ---- App window timings ----
pub const WINDOW_OPEN_MS: u64 = 220;
pub const WINDOW_CLOSE_MS: u64 = 140;
pub const SPOTLIGHT_OPEN_MS: u64 = 180;
pub const SPOTLIGHT_CLOSE_MS: u64 = 120;
pub const WINDOW_MINIMIZE_MS: u64 = 420;
pub const WINDOW_GEOMETRY_MS: u64 = 260;

// ---- Hyprland-style tiling window mode timings ----
pub const HYPR_WINDOW_OPEN_MS: u64 = 320;
pub const HYPR_WINDOW_OPEN_FADE_MS: u64 = 170;
pub const HYPR_WINDOW_OPEN_SCALE: f32 = 0.82;
pub const HYPR_WINDOW_CLOSE_MS: u64 = 220;
pub const HYPR_WINDOW_CLOSE_SCALE: f32 = 0.84;
pub const HYPR_WINDOW_MOVE_MS: u64 = 340;

// ---- iPhone / iOS SpringBoard App Launcher morph timings ----
pub const LAUNCHER_OPEN_MS: u64 = 380;
pub const LAUNCHER_OPEN_FADE_MS: u64 = 95;
pub const LAUNCHER_CLOSE_MS: u64 = 320;
pub const LAUNCHER_CLOSE_FADE_START: f32 = 0.68;

// ---- iPhone / iOS SpringBoard App Launcher icon reorder physics ----
pub const IOS_ICON_REFLOW_OMEGA: f32 = 19.5;
pub const IOS_ICON_DROP_POS_OMEGA: f32 = 25.0;
pub const IOS_ICON_DROP_POS_DAMPING: f32 = 0.86;
pub const IOS_ICON_SCALE_OMEGA: f32 = 28.0;
pub const IOS_ICON_SCALE_DAMPING: f32 = 0.72;
pub const IOS_ICON_DRAG_SCALE: f32 = 1.18;
pub const IOS_ICON_PRESS_SCALE: f32 = 0.92;
pub const IOS_ICON_DRAG_LIFT_Y: f32 = -4.0;
pub const IOS_ICON_DRAG_OPACITY: f32 = 0.92;
pub const IOS_ICON_JIGGLE_MAX_DEG: f32 = 1.75;
pub const IOS_ICON_JIGGLE_PIXEL_MAX_DEG: f32 = 1.35;
pub const IOS_ICON_REORDER_DWELL_MS: u64 = 75;
pub const IOS_ICON_HOLD_LIFT_MS: u64 = 420;
pub const IOS_ICON_EDGE_FLIP_MS: u64 = 450;

// ---- iPhone / iOS SpringBoard App Launcher page scroll physics ----
pub const IOS_PAGE_SCROLL_OMEGA: f32 = 15.5;
pub const IOS_PAGE_SCROLL_DAMPING: f32 = 1.0;
pub const IOS_PAGE_SWIPE_SETTLE_OMEGA: f32 = 16.5;
pub const IOS_PAGE_SWIPE_SETTLE_DAMPING: f32 = 0.96;
pub const IOS_PAGE_BOUNCE_OMEGA: f32 = 19.0;
pub const IOS_PAGE_BOUNCE_DAMPING: f32 = 0.92;
pub const IOS_PAGE_RUBBER_MAX: f64 = 0.28;
pub const IOS_PAGE_FLICK_LOOKAHEAD_S: f64 = 0.14;
pub const IOS_PAGE_FLICK_MIN_VEL: f64 = 0.75;

pub const WINDOW_OPEN_SCALE: f32 = 0.96;
pub const WINDOW_CLOSE_SCALE: f32 = 0.97;
pub const SPOTLIGHT_OPEN_SCALE: f32 = 0.95;
pub const SPOTLIGHT_OPEN_OFFSET_Y: f32 = -8.0;

// ---- Spaces & Mission Control overlays ----
pub const SPACES_SWITCH_MS: u64 = 420;
pub const OVERVIEW_OPEN_MS: u64 = 260;
pub const OVERVIEW_CLOSE_MS: u64 = 180;
pub const ALL_WORKSPACES_OPEN_MS: u64 = 420;
pub const ALL_WORKSPACES_CLOSE_MS: u64 = 360;
pub const ALL_WORKSPACES_OPEN_OMEGA: f32 = 20.0;
pub const ALL_WORKSPACES_CLOSE_OMEGA: f32 = 23.0;
pub const APP_GRID_OPEN_MS: u64 = 240;
pub const APP_GRID_CLOSE_MS: u64 = 160;
pub const SWITCHER_OPEN_MS: u64 = 160;
pub const SWITCHER_CLOSE_MS: u64 = 130;

// ---- Menus, System Tray, Control Center, and Notch (macOS 26 Liquid Glass bloom) ----
pub const MENU_OPEN_MS: u64 = 280;
pub const MENU_FADE_MS: u64 = 160;
pub const MENU_CLOSE_MS: u64 = 150;
pub const MENU_OPEN_SCALE: f32 = 0.92;
pub const MENU_CLOSE_SCALE: f32 = 0.97;
pub const MENU_OPEN_OFFSET_PX: f32 = 6.0;

// ---- Notification Center & Banners (macOS right-edge slide) ----
pub const SLIDE_IN_MS: u64 = 280;
pub const SLIDE_OUT_MS: u64 = 150;
pub const SLIDE_MARGIN_PX: f32 = 24.0;

// ---- OSD, Dialogs, Panel & Dock Auto-Hide ----
pub const OSD_OPEN_MS: u64 = 200;
pub const OSD_CLOSE_MS: u64 = 180;
pub const OSD_OPEN_SCALE: f32 = 0.92;
pub const OSD_CLOSE_SCALE: f32 = 0.96;
pub const OSD_OPEN_OFFSET_Y: f32 = 10.0;

pub const DIALOG_OPEN_MS: u64 = 220;
pub const DIALOG_CLOSE_MS: u64 = 140;
pub const DIALOG_OPEN_SCALE: f32 = 0.94;
pub const DIALOG_CLOSE_SCALE: f32 = 0.97;

pub const PANEL_SHOW_MS: u64 = 240;
pub const PANEL_HIDE_MS: u64 = 180;
pub const DOCK_SHOW_MS: u64 = 260;
pub const DOCK_HIDE_MS: u64 = 200;

/// Duration constructors for ergonomic compositor/UI usage.
pub const WINDOW_OPEN_DURATION: Duration = Duration::from_millis(WINDOW_OPEN_MS);
pub const WINDOW_CLOSE_DURATION: Duration = Duration::from_millis(WINDOW_CLOSE_MS);
pub const SPOTLIGHT_OPEN_DURATION: Duration = Duration::from_millis(SPOTLIGHT_OPEN_MS);
pub const SPOTLIGHT_CLOSE_DURATION: Duration = Duration::from_millis(SPOTLIGHT_CLOSE_MS);
pub const WINDOW_MINIMIZE_DURATION: Duration = Duration::from_millis(WINDOW_MINIMIZE_MS);
pub const WINDOW_GEOMETRY_DURATION: Duration = Duration::from_millis(WINDOW_GEOMETRY_MS);
pub const HYPR_WINDOW_OPEN_DURATION: Duration = Duration::from_millis(HYPR_WINDOW_OPEN_MS);
pub const HYPR_WINDOW_CLOSE_DURATION: Duration = Duration::from_millis(HYPR_WINDOW_CLOSE_MS);
pub const HYPR_WINDOW_MOVE_DURATION: Duration = Duration::from_millis(HYPR_WINDOW_MOVE_MS);
pub const LAUNCHER_OPEN_DURATION: Duration = Duration::from_millis(LAUNCHER_OPEN_MS);
pub const LAUNCHER_CLOSE_DURATION: Duration = Duration::from_millis(LAUNCHER_CLOSE_MS);
pub const SPACES_SWITCH_DURATION: Duration = Duration::from_millis(SPACES_SWITCH_MS);
pub const OVERVIEW_OPEN_DURATION: Duration = Duration::from_millis(OVERVIEW_OPEN_MS);
pub const OVERVIEW_CLOSE_DURATION: Duration = Duration::from_millis(OVERVIEW_CLOSE_MS);
pub const ALL_WORKSPACES_OPEN_DURATION: Duration = Duration::from_millis(ALL_WORKSPACES_OPEN_MS);
pub const ALL_WORKSPACES_CLOSE_DURATION: Duration = Duration::from_millis(ALL_WORKSPACES_CLOSE_MS);
pub const MENU_OPEN_DURATION: Duration = Duration::from_millis(MENU_OPEN_MS);
pub const MENU_FADE_DURATION: Duration = Duration::from_millis(MENU_FADE_MS);
pub const MENU_CLOSE_DURATION: Duration = Duration::from_millis(MENU_CLOSE_MS);
pub const SLIDE_IN_DURATION: Duration = Duration::from_millis(SLIDE_IN_MS);
pub const SLIDE_OUT_DURATION: Duration = Duration::from_millis(SLIDE_OUT_MS);
pub const OSD_OPEN_DURATION: Duration = Duration::from_millis(OSD_OPEN_MS);
pub const OSD_CLOSE_DURATION: Duration = Duration::from_millis(OSD_CLOSE_MS);
pub const DIALOG_OPEN_DURATION: Duration = Duration::from_millis(DIALOG_OPEN_MS);
pub const DIALOG_CLOSE_DURATION: Duration = Duration::from_millis(DIALOG_CLOSE_MS);
pub const PANEL_SHOW_DURATION: Duration = Duration::from_millis(PANEL_SHOW_MS);
pub const PANEL_HIDE_DURATION: Duration = Duration::from_millis(PANEL_HIDE_MS);
pub const DOCK_SHOW_DURATION: Duration = Duration::from_millis(DOCK_SHOW_MS);
pub const DOCK_HIDE_DURATION: Duration = Duration::from_millis(DOCK_HIDE_MS);

/// Linear interpolation helper.
#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Standard quadratic ease-in (`t^2`), used for crisp macOS window close.
#[inline]
pub fn ease_in_quad(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    u * u
}

/// Standard quadratic ease-out (`1 - (1 - t)^2`), strictly monotonic for opacity fades.
#[inline]
pub fn ease_out_quad(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    1.0 - (1.0 - u) * (1.0 - u)
}

/// Cubic ease-in (`t^3`), used for menu/tray/notch/notification dismissal.
#[inline]
pub fn ease_in_cubic(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    u * u * u
}

/// Cubic ease-out (`1 - (1 - t)^3`).
#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Cubic ease-in-out, used for macOS Magic Lamp (Genie) minimize/unminimize.
#[inline]
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    if u < 0.5 {
        4.0 * u * u * u
    } else {
        1.0 - (-2.0 * u + 2.0).powi(3) * 0.5
    }
}

/// Quintic ease-out (`1 - (1 - t)^5`): fast macOS launch with a long, serene deceleration.
/// Used for app window open, tile/maximize glide, Spaces switch, and Mission Control.
#[inline]
pub fn ease_out_quint(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    let inv2 = inv * inv;
    1.0 - inv2 * inv2 * inv
}

/// Exponential ease-out (`1 - 2^(-10t)`), used for macOS Notification Center & banner slide-in.
#[inline]
pub fn ease_out_expo(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    if u >= 1.0 {
        1.0
    } else if u <= 0.0 {
        0.0
    } else {
        1.0 - 2.0_f32.powf(-10.0 * u)
    }
}

/// Clutter-compatible `EASE_OUT_BACK` (`s = 1.70158`): ~10% overshoot of the delta
/// (for `0.92 -> 1.0`, scale peaks softly at `~1.008`, matching macOS 26 Liquid Glass bloom).
/// NEVER apply this curve to opacity — use `ease_out_quad` separately for opacity.
#[inline]
pub fn ease_out_back(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    const S: f32 = 1.70158;
    let p = u - 1.0;
    1.0 + p * p * ((S + 1.0) * p + S)
}

/// Evaluates a CSS/Hyprland cubic-bezier `(x1, y1, x2, y2)` at normalized time `t` in `[0, 1]`.
/// Solves `B_x(u) = t` via Newton-Raphson with bisection fallback, then returns `B_y(u)`,
/// preserving gentle overshoot when `y1` or `y2` exceeds `1.0`.
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }

    // Precompute Horner-form cubic polynomial coefficients once (avoids repeated Bernstein expansion).
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;

    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;

    let sample_x = |u: f32| -> f32 { ((ax * u + bx) * u + cx) * u };
    let sample_dx = |u: f32| -> f32 { (3.0 * ax * u + 2.0 * bx) * u + cx };
    let sample_y = |u: f32| -> f32 { ((ay * u + by) * u + cy) * u };

    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut u = t;

    for _ in 0..8 {
        let x = sample_x(u) - t;
        if x.abs() < 1e-5 {
            return sample_y(u);
        }
        if x < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let dx = sample_dx(u);
        if dx.abs() < 1e-5 {
            break;
        }
        let next = u - x / dx;
        if next <= lo || next >= hi {
            u = 0.5 * (lo + hi);
        } else {
            u = next;
        }
    }

    for _ in 0..12 {
        let x = sample_x(u) - t;
        if x.abs() < 1e-5 {
            break;
        }
        if x < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }

    sample_y(u)
}

/// Hyprland-style snappy pop-in curve with subtle overshoot (`bezier = 0.05, 0.9, 0.1, 1.02`).
#[inline]
pub fn hypr_ease_open(t: f32) -> f32 {
    cubic_bezier(0.05, 0.9, 0.1, 1.02, t)
}

/// Hyprland-style smooth tiling move/resize glide (`bezier = 0.05, 0.9, 0.1, 1.01`).
#[inline]
pub fn hypr_ease_move(t: f32) -> f32 {
    cubic_bezier(0.05, 0.9, 0.1, 1.01, t)
}

/// Hyprland-style crisp pop-out curve for closing tiled windows (`bezier = 0.2, 0.0, 0.3, 1.0`).
#[inline]
pub fn hypr_ease_close(t: f32) -> f32 {
    cubic_bezier(0.2, 0.0, 0.3, 1.0, t)
}

/// iOS SpringBoard app-launch expansion curve: snappy upward velocity with long, fluid settle.
#[inline]
pub fn ios_spring_open(t: f32) -> f32 {
    cubic_bezier(0.24, 0.90, 0.22, 1.0, t)
}

/// iOS SpringBoard app-close retraction curve: immediate magnetic pull back toward the icon.
#[inline]
pub fn ios_spring_close(t: f32) -> f32 {
    cubic_bezier(0.28, 0.86, 0.24, 1.0, t)
}

/// Dynamic squircle corner radius during iOS launcher icon-to-window morphing.
/// Morphs smoothly from an iOS icon squircle (`24%` of min dimension) at `open_progress = 0.0`
/// to `final_radius` at `open_progress = 1.0`.
#[inline]
pub fn ios_morph_corner_radius(
    cur_w: f32,
    cur_h: f32,
    final_radius: f32,
    open_progress: f32,
) -> f32 {
    let p = open_progress.clamp(0.0, 1.0);
    let min_dim = cur_w.min(cur_h).max(1.0);
    let icon_r = min_dim * 0.24;
    lerp(icon_r, final_radius.max(0.0), p.powf(0.65)).clamp(0.0, min_dim * 0.46)
}

/// Edge from which a popover/menu blooms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorEdge {
    Top,
    Bottom,
    Left,
    Right,
}

/// Computes normalized `(pivot_x, pivot_y)` in `[0, 1]^2` matching `motion-policy.js::menuPivot`.
#[inline]
pub fn menu_pivot(side: AnchorEdge, width: f32, height: f32, origin: f32) -> (f32, f32) {
    let horizontal = matches!(side, AnchorEdge::Top | AnchorEdge::Bottom);
    let length = if horizontal { width } else { height };
    let fraction = if origin.is_finite() && length.is_finite() && length > 0.0 {
        (origin / length).clamp(0.05, 0.95)
    } else {
        0.5
    };
    match side {
        AnchorEdge::Top => (fraction, 0.0),
        AnchorEdge::Bottom => (fraction, 1.0),
        AnchorEdge::Left => (0.0, fraction),
        AnchorEdge::Right => (1.0, fraction),
    }
}

/// Critically damped exponential smoothing factor for continuous 60-144Hz UI animations
/// (e.g., Dock icon magnification). `tau_s` is the response time constant in seconds.
#[inline]
pub fn smooth_damp_alpha(dt_s: f64, tau_s: f64) -> f64 {
    if dt_s <= 0.0 || tau_s <= 1e-6 {
        return 1.0;
    }
    (1.0 - (-dt_s / tau_s).exp()).clamp(0.0, 1.0)
}

/// Advances a critically damped spring (`zeta = 1.0`, natural angular frequency `omega` rad/s)
/// analytically over `dt_s` seconds, preserving C^1 position & velocity across mid-flight retargeting.
#[inline]
pub fn step_critically_damped_spring(
    pos: f32,
    vel: f32,
    target: f32,
    omega: f32,
    dt_s: f32,
) -> (f32, f32) {
    if dt_s <= 0.0 || !dt_s.is_finite() {
        return (pos, vel);
    }
    let w = omega.max(0.001);
    let offset = pos - target;
    let decay = (-w * dt_s).exp();
    let c2 = vel + w * offset;
    let next_pos = target + (offset + c2 * dt_s) * decay;
    let next_vel = (vel - w * c2 * dt_s) * decay;
    (next_pos, next_vel)
}

/// Advances a general damped harmonic spring (`omega` rad/s, damping ratio `damping_ratio` > 0)
/// analytically over `dt_s` seconds:
/// - `damping_ratio < 1.0`: underdamped (snappy spring with natural overshoot, e.g. iOS icon pop)
/// - `damping_ratio == 1.0`: critically damped (`step_critically_damped_spring`)
/// - `damping_ratio > 1.0`: overdamped (monotonic settle)
///
/// Preserves C^1 position & velocity across variable frame rates and mid-flight retargeting.
#[inline]
pub fn step_damped_spring(
    pos: f32,
    vel: f32,
    target: f32,
    omega: f32,
    damping_ratio: f32,
    dt_s: f32,
) -> (f32, f32) {
    if dt_s <= 0.0 || !dt_s.is_finite() {
        return (pos, vel);
    }
    let w = omega.max(0.001);
    let zeta = damping_ratio.max(0.05);
    if (zeta - 1.0).abs() <= 1e-4 {
        return step_critically_damped_spring(pos, vel, target, w, dt_s);
    }
    if zeta < 1.0 {
        let wd = w * (1.0 - zeta * zeta).sqrt();
        let decay = (-zeta * w * dt_s).exp();
        let (s, c) = (wd * dt_s).sin_cos();
        let a = pos - target;
        let b = (vel + zeta * w * a) / wd;
        let next_pos = target + decay * (a * c + b * s);
        let next_vel = decay * ((b * wd - a * zeta * w) * c - (a * wd + b * zeta * w) * s);
        (next_pos, next_vel)
    } else {
        let g = w * (zeta * zeta - 1.0).sqrt();
        let r1 = -zeta * w + g;
        let r2 = -zeta * w - g;
        let x0 = pos - target;
        let c1 = (vel - r2 * x0) / (2.0 * g);
        let c2 = (r1 * x0 - vel) / (2.0 * g);
        let e1 = (r1 * dt_s).exp();
        let e2 = (r2 * dt_s).exp();
        let next_pos = target + c1 * e1 + c2 * e2;
        let next_vel = c1 * r1 * e1 + c2 * r2 * e2;
        (next_pos, next_vel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_endpoints_are_exact() {
        for f in [
            ease_in_quad,
            ease_out_quad,
            ease_in_cubic,
            ease_out_cubic,
            ease_in_out_cubic,
            ease_out_quint,
            ease_out_expo,
            ease_out_back,
        ] {
            assert!((f(0.0) - 0.0).abs() < 1e-5, "f(0) must be 0");
            assert!((f(1.0) - 1.0).abs() < 1e-5, "f(1) must be 1");
        }
    }

    #[test]
    fn ease_out_back_overshoots_subtly_for_liquid_glass_bloom() {
        let peak = (0..=100)
            .map(|i| ease_out_back(i as f32 / 100.0))
            .fold(0.0_f32, f32::max);
        let max_scale = lerp(MENU_OPEN_SCALE, 1.0, peak);
        assert!(max_scale > 1.005 && max_scale < 1.015, "peak bloom scale={max_scale}");
    }

    #[test]
    fn opacity_curve_never_overshoots() {
        for i in 0..=100 {
            let v = ease_out_quad(i as f32 / 100.0);
            assert!((0.0..=1.0).contains(&v), "opacity curve out of range: {v}");
        }
    }

    #[test]
    fn menu_pivot_clamps_within_bounds() {
        let (px, py) = menu_pivot(AnchorEdge::Top, 200.0, 300.0, 100.0);
        assert!((px - 0.5).abs() < 1e-5 && py == 0.0);
        let (px_b, py_b) = menu_pivot(AnchorEdge::Bottom, 200.0, 300.0, 40.0);
        assert!((px_b - 0.2).abs() < 1e-5 && py_b == 1.0);
    }

    #[test]
    fn hypr_bezier_curves_match_contract() {
        for f in [hypr_ease_open, hypr_ease_move, hypr_ease_close] {
            assert!((f(0.0) - 0.0).abs() < 1e-5);
            assert!((f(1.0) - 1.0).abs() < 1e-5);
        }

        let open_peak = (0..=100)
            .map(|i| hypr_ease_open(i as f32 / 100.0))
            .fold(0.0_f32, f32::max);
        assert!(open_peak > 1.001 && open_peak < 1.04, "open_peak={open_peak}");

        let move_peak = (0..=100)
            .map(|i| hypr_ease_move(i as f32 / 100.0))
            .fold(0.0_f32, f32::max);
        assert!(move_peak > 1.0005 && move_peak < 1.025, "move_peak={move_peak}");

        for i in 0..=100 {
            let v = hypr_ease_close(i as f32 / 100.0);
            assert!((0.0..=1.0).contains(&v), "close curve out of bounds: {v}");
        }
    }

    #[test]
    fn critically_damped_spring_is_monotonic_framerate_invariant_and_c1_continuous() {
        // 1. Monotonic [0, 1] convergence with zero overshoot.
        let mut pos = 0.0_f32;
        let mut vel = 0.0_f32;
        for step in 0..40 {
            let (np, nv) =
                step_critically_damped_spring(pos, vel, 1.0, ALL_WORKSPACES_OPEN_OMEGA, 0.016);
            assert!(
                np >= pos - 1e-6 && np <= 1.0 + 1e-6,
                "step {step} overshot or regressed: {pos} -> {np}"
            );
            pos = np;
            vel = nv;
        }
        assert!((pos - 1.0).abs() < 0.001, "final pos={pos}");

        // 2. Frame-rate invariance: 8 x 16ms == 1 x 128ms.
        let mut p_fine = 0.0_f32;
        let mut v_fine = 0.0_f32;
        for _ in 0..8 {
            (p_fine, v_fine) =
                step_critically_damped_spring(p_fine, v_fine, 1.0, ALL_WORKSPACES_OPEN_OMEGA, 0.016);
        }
        let (p_coarse, v_coarse) =
            step_critically_damped_spring(0.0, 0.0, 1.0, ALL_WORKSPACES_OPEN_OMEGA, 0.128);
        assert!(
            (p_fine - p_coarse).abs() < 1e-4 && (v_fine - v_coarse).abs() < 1e-4,
            "fine=({p_fine}, {v_fine}) vs coarse=({p_coarse}, {v_coarse})"
        );

        // 3. Mid-flight reversal preserves position and velocity continuity (C^1).
        let (p_rev, v_rev) =
            step_critically_damped_spring(0.0, 0.0, 1.0, ALL_WORKSPACES_OPEN_OMEGA, 0.080);
        let (p_zero_dt, v_zero_dt) =
            step_critically_damped_spring(p_rev, v_rev, 0.0, ALL_WORKSPACES_CLOSE_OMEGA, 0.0);
        assert!((p_zero_dt - p_rev).abs() < 1e-6 && (v_zero_dt - v_rev).abs() < 1e-6);
        let (p_next, _) =
            step_critically_damped_spring(p_rev, v_rev, 0.0, ALL_WORKSPACES_CLOSE_OMEGA, 0.016);
        assert!(p_next < 1.0 && p_next >= 0.0, "reversal frame {p_next}");
    }

    #[test]
    fn ios_launcher_curves_and_morph_radius_match_contract() {
        for f in [ios_spring_open, ios_spring_close] {
            assert!((f(0.0) - 0.0).abs() < 1e-5);
            assert!((f(1.0) - 1.0).abs() < 1e-5);
            for i in 0..=100 {
                let v = f(i as f32 / 100.0);
                assert!((0.0..=1.0).contains(&v), "iOS spring out of [0,1]: {v}");
            }
        }
        assert!(
            ios_spring_open(0.25) > 0.55,
            "iOS open must accelerate rapidly: got {}",
            ios_spring_open(0.25)
        );
        assert!(
            ios_spring_close(0.25) > 0.50,
            "iOS close must pull magnetically early: got {}",
            ios_spring_close(0.25)
        );

        let r_icon = ios_morph_corner_radius(54.0, 54.0, 20.0, 0.0);
        assert!((r_icon - 54.0 * 0.24).abs() < 1e-4, "r_icon={r_icon}");

        let r_mid = ios_morph_corner_radius(600.0, 420.0, 20.0, 0.5);
        assert!(
            r_mid > r_icon && r_mid > 20.0,
            "mid-flight card must have elevated super-rounded radius: got {r_mid}"
        );

        let r_end = ios_morph_corner_radius(1200.0, 800.0, 20.0, 1.0);
        assert!((r_end - 20.0).abs() < 1e-4, "r_end={r_end}");

        let r_zero = ios_morph_corner_radius(1920.0, 1080.0, 0.0, 1.0);
        assert!(r_zero.abs() < 1e-4, "r_zero={r_zero}");
    }

    #[test]
    fn damped_spring_supports_underdamped_critical_and_overdamped_regimes() {
        // 1. Underdamped spring overshoots target then settles smoothly.
        let mut pos = 1.0_f32;
        let mut vel = 0.0_f32;
        let mut peak = pos;
        for _ in 0..80 {
            let (np, nv) = step_damped_spring(
                pos,
                vel,
                IOS_ICON_DRAG_SCALE,
                IOS_ICON_SCALE_OMEGA,
                IOS_ICON_SCALE_DAMPING,
                0.016,
            );
            peak = peak.max(np);
            pos = np;
            vel = nv;
        }
        assert!(
            peak > IOS_ICON_DRAG_SCALE && peak < 1.24,
            "underdamped icon pop peak={peak}"
        );
        assert!((pos - IOS_ICON_DRAG_SCALE).abs() < 0.002, "final pos={pos}");

        // 2. Frame-rate invariance across 8 x 16ms vs 1 x 128ms (underdamped & overdamped).
        for zeta in [IOS_ICON_SCALE_DAMPING, 1.0, 1.35] {
            let mut p_fine = 0.0_f32;
            let mut v_fine = 2.0_f32;
            for _ in 0..8 {
                (p_fine, v_fine) =
                    step_damped_spring(p_fine, v_fine, 100.0, 22.0, zeta, 0.016);
            }
            let (p_coarse, v_coarse) =
                step_damped_spring(0.0, 2.0, 100.0, 22.0, zeta, 0.128);
            assert!(
                (p_fine - p_coarse).abs() < 1e-3 && (v_fine - v_coarse).abs() < 1e-2,
                "zeta={zeta}: fine=({p_fine}, {v_fine}) vs coarse=({p_coarse}, {v_coarse})"
            );
        }

        // 3. Critical equivalence with step_critically_damped_spring.
        let c1 = step_damped_spring(12.0, -4.0, 48.0, 20.0, 1.0, 0.032);
        let c2 = step_critically_damped_spring(12.0, -4.0, 48.0, 20.0, 0.032);
        assert!((c1.0 - c2.0).abs() < 1e-5 && (c1.1 - c2.1).abs() < 1e-5);

        // 4. Overdamped spring is strictly monotonic toward target from rest.
        let mut op = 0.0_f32;
        let mut ov = 0.0_f32;
        for step in 0..60 {
            let (np, nv) = step_damped_spring(op, ov, 1.0, 18.0, 1.4, 0.016);
            assert!(
                np >= op - 1e-6 && np <= 1.0 + 1e-6,
                "overdamped step {step} regressed or overshot: {op} -> {np}"
            );
            op = np;
            ov = nv;
        }
        assert!((op - 1.0).abs() < 0.01);

        // 5. C^1 continuity on mid-flight retargeting.
        let (pr, vr) = step_damped_spring(0.0, 0.0, 100.0, 24.0, 0.72, 0.048);
        let (p0, v0) = step_damped_spring(pr, vr, 20.0, 24.0, 0.86, 0.0);
        assert!((p0 - pr).abs() < 1e-6 && (v0 - vr).abs() < 1e-6);
    }

    #[test]
    fn ios_page_scroll_and_bounce_springs_match_contract() {
        // 1. Page scroll spring glides monotonically 0 -> 1 with zero overshoot and settles by ~500ms.
        let mut pos = 0.0_f32;
        let mut vel = 0.0_f32;
        for step in 0..32 {
            let (np, nv) = step_damped_spring(
                pos,
                vel,
                1.0,
                IOS_PAGE_SCROLL_OMEGA,
                IOS_PAGE_SCROLL_DAMPING,
                0.016,
            );
            assert!(
                np >= pos - 1e-6 && np <= 1.0 + 1e-6,
                "page scroll step {step} regressed or overshot: {pos} -> {np}"
            );
            pos = np;
            vel = nv;
        }
        assert!(
            (pos - 1.0).abs() < 0.005,
            "page scroll did not settle within ~512ms: pos={pos}"
        );

        // 2. Edge rubber-band bounce spring deflects cleanly on an impulse from 0.0 and returns to 0.0.
        let mut b_pos = 0.0_f32;
        let mut b_vel = 2.0_f32;
        let mut peak = 0.0_f32;
        for _ in 0..45 {
            let (np, nv) = step_damped_spring(
                b_pos,
                b_vel,
                0.0,
                IOS_PAGE_BOUNCE_OMEGA,
                IOS_PAGE_BOUNCE_DAMPING,
                0.016,
            );
            peak = peak.max(np.abs());
            b_pos = np;
            b_vel = nv;
        }
        assert!(peak > 0.03, "bounce impulse must deflect noticeably: peak={peak}");
        assert!(
            b_pos.abs() < 0.005 && b_vel.abs() < 0.05,
            "bounce did not settle back to 0.0: pos={b_pos}, vel={b_vel}"
        );
    }
}
