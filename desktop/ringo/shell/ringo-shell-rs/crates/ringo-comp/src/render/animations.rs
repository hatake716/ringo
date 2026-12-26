//! Fixed-duration macOS-conformant animation state machine with guaranteed cleanup
//! (zero leaked animation entries across windows, popups, layer surfaces, spaces, and overlays).

use ringo_ipc::motion::{
    ease_in_cubic, ease_in_out_cubic, ease_in_quad, ease_out_back, ease_out_expo, ease_out_quad,
    ease_out_quint, hypr_ease_close, hypr_ease_move, hypr_ease_open, lerp, AnchorEdge,
    ALL_WORKSPACES_CLOSE_DURATION, ALL_WORKSPACES_OPEN_DURATION, DIALOG_CLOSE_DURATION,
    DIALOG_CLOSE_SCALE, DIALOG_OPEN_DURATION, DIALOG_OPEN_SCALE, DOCK_HIDE_DURATION,
    DOCK_SHOW_DURATION, HYPR_WINDOW_CLOSE_DURATION, HYPR_WINDOW_CLOSE_SCALE,
    HYPR_WINDOW_MOVE_DURATION, HYPR_WINDOW_OPEN_DURATION, HYPR_WINDOW_OPEN_FADE_MS,
    HYPR_WINDOW_OPEN_SCALE, MENU_CLOSE_DURATION, MENU_CLOSE_SCALE, MENU_FADE_MS,
    MENU_OPEN_DURATION, MENU_OPEN_OFFSET_PX, MENU_OPEN_SCALE, OSD_CLOSE_DURATION, OSD_CLOSE_SCALE,
    OSD_OPEN_DURATION, OSD_OPEN_OFFSET_Y, OSD_OPEN_SCALE, OVERVIEW_CLOSE_DURATION,
    OVERVIEW_MODE_SWITCH_DURATION, OVERVIEW_OPEN_DURATION, PANEL_HIDE_DURATION,
    PANEL_SHOW_DURATION, SLIDE_IN_DURATION, SLIDE_MARGIN_PX, SLIDE_OUT_DURATION,
    SPACES_SWITCH_DURATION, SPOTLIGHT_CLOSE_DURATION, SPOTLIGHT_OPEN_DURATION,
    SPOTLIGHT_OPEN_OFFSET_Y, SPOTLIGHT_OPEN_SCALE, WINDOW_CLOSE_DURATION, WINDOW_CLOSE_SCALE,
    WINDOW_GEOMETRY_DURATION, WINDOW_MINIMIZE_DURATION, WINDOW_OPEN_DURATION, WINDOW_OPEN_SCALE,
};
use ringo_ipc::RectI32;
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const MAP_DURATION: Duration = WINDOW_OPEN_DURATION;
pub const MINIMIZE_DURATION: Duration = WINDOW_MINIMIZE_DURATION;
pub const WORKSPACE_DURATION: Duration = SPACES_SWITCH_DURATION;
pub const OVERVIEW_DURATION: Duration = OVERVIEW_OPEN_DURATION;

/// Computed per-frame 2D visual transform for a surface or cached texture snapshot.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceTransform {
    pub scale_x: f32,
    pub scale_y: f32,
    /// Normalized pivot in `[0.0, 1.0]^2` relative to the element's geometry.
    pub pivot: (f32, f32),
    /// Logical translation offset `(dx, dy)` in pixels.
    pub translate: (f32, f32),
    /// Strictly clamped opacity `[0.0, 1.0]` (never overshoots).
    pub alpha: f32,
}

impl SurfaceTransform {
    pub const IDENTITY: Self = Self {
        scale_x: 1.0,
        scale_y: 1.0,
        pivot: (0.5, 0.5),
        translate: (0.0, 0.0),
        alpha: 1.0,
    };

    #[inline]
    pub fn is_identity(&self) -> bool {
        (self.scale_x - 1.0).abs() < 1e-4
            && (self.scale_y - 1.0).abs() < 1e-4
            && self.translate.0.abs() < 0.25
            && self.translate.1.abs() < 0.25
            && (self.alpha - 1.0).abs() < 1e-4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAnimKind {
    Map,
    TilingMap,
    SpotlightMap,
    Minimize,
    Unminimize,
    Geometry { from: RectI32, to: RectI32 },
    TilingGeometry { from: RectI32, to: RectI32 },
}

#[derive(Debug, Clone)]
pub struct WindowAnimation {
    pub kind: WindowAnimKind,
    pub started: Instant,
    pub duration: Duration,
    pub dock_target: Option<RectI32>,
}

impl WindowAnimation {
    #[inline]
    pub fn raw_t(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let total = self.duration.as_secs_f32().max(0.001);
        (elapsed / total).clamp(0.0, 1.0)
    }

    pub fn progress(&self, now: Instant) -> f32 {
        let t = self.raw_t(now);
        match self.kind {
            WindowAnimKind::Map | WindowAnimKind::SpotlightMap | WindowAnimKind::Geometry { .. } => {
                ease_out_quint(t)
            }
            WindowAnimKind::TilingMap => hypr_ease_open(t),
            WindowAnimKind::TilingGeometry { .. } => hypr_ease_move(t),
            WindowAnimKind::Minimize | WindowAnimKind::Unminimize => ease_in_out_cubic(t),
        }
    }

    /// Returns the currently displayed visual rectangle for in-flight geometry animations
    /// so rapid retargeting starts seamlessly from the current interpolated position/size.
    pub fn current_visual_rect(&self, now: Instant, fallback: RectI32) -> RectI32 {
        match self.kind {
            WindowAnimKind::Geometry { from, to }
            | WindowAnimKind::TilingGeometry { from, to } => {
                let p = self.progress(now);
                RectI32::new(
                    lerp(from.x as f32, to.x as f32, p).round() as i32,
                    lerp(from.y as f32, to.y as f32, p).round() as i32,
                    lerp(from.width.max(1) as f32, to.width.max(1) as f32, p)
                        .round()
                        .max(1.0) as i32,
                    lerp(from.height.max(1) as f32, to.height.max(1) as f32, p)
                        .round()
                        .max(1.0) as i32,
                )
            }
            _ => fallback,
        }
    }

    /// Evaluates the macOS / Hyprland transform for non-shader window animations.
    pub fn sample_transform(&self, now: Instant, current_rect: RectI32) -> SurfaceTransform {
        let p = self.progress(now);
        match self.kind {
            WindowAnimKind::Map => {
                let s = lerp(WINDOW_OPEN_SCALE, 1.0, p);
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, 0.0),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            WindowAnimKind::TilingMap => {
                let elapsed_ms = now.saturating_duration_since(self.started).as_secs_f32() * 1000.0;
                let s = lerp(HYPR_WINDOW_OPEN_SCALE, 1.0, p);
                let alpha =
                    ease_out_quad((elapsed_ms / HYPR_WINDOW_OPEN_FADE_MS as f32).clamp(0.0, 1.0));
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, 0.0),
                    alpha: alpha.clamp(0.0, 1.0),
                }
            }
            WindowAnimKind::SpotlightMap => {
                let s = lerp(SPOTLIGHT_OPEN_SCALE, 1.0, p);
                let dy = lerp(SPOTLIGHT_OPEN_OFFSET_Y, 0.0, p);
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.25),
                    translate: (0.0, dy),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            WindowAnimKind::Geometry { from, to }
            | WindowAnimKind::TilingGeometry { from, to } => {
                let cur_w = current_rect.width.max(1) as f32;
                let cur_h = current_rect.height.max(1) as f32;
                let to_w = to.width.max(1) as f32;
                let to_h = to.height.max(1) as f32;
                let from_w = from.width.max(1) as f32;
                let from_h = from.height.max(1) as f32;
                let interp_w = lerp(from_w, to_w, p);
                let interp_h = lerp(from_h, to_h, p);
                let interp_x = lerp(from.x as f32, to.x as f32, p);
                let interp_y = lerp(from.y as f32, to.y as f32, p);
                let sx = (interp_w / cur_w).clamp(0.25, 4.0);
                let sy = (interp_h / cur_h).clamp(0.25, 4.0);
                let dx = interp_x - current_rect.x as f32;
                let dy = interp_y - current_rect.y as f32;
                SurfaceTransform {
                    scale_x: sx,
                    scale_y: sy,
                    pivot: (0.0, 0.0),
                    translate: (dx, dy),
                    alpha: 1.0,
                }
            }
            WindowAnimKind::Minimize | WindowAnimKind::Unminimize => SurfaceTransform::IDENTITY,
        }
    }

    /// Returns Magic Lamp (Genie) progress in `0.0..=1.0` (`0 = full window`, `1 = inside Dock`).
    pub fn magic_lamp_progress(&self, now: Instant) -> Option<f32> {
        let p = self.progress(now);
        match self.kind {
            WindowAnimKind::Minimize => Some(p),
            WindowAnimKind::Unminimize => Some((1.0 - p).clamp(0.0, 1.0)),
            _ => None,
        }
    }

    pub fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
}

/// Short-lived macOS or Hyprland closing animation rendered from a zero-copy GPU texture snapshot.
#[derive(Debug, Clone)]
pub struct ClosingWindowAnim {
    pub id: u64,
    pub rect: RectI32,
    pub output_name: String,
    pub workspace: usize,
    pub is_spotlight: bool,
    pub hyprland_tiling: bool,
    pub started: Instant,
    pub duration: Duration,
}

impl ClosingWindowAnim {
    pub fn sample_transform(&self, now: Instant) -> SurfaceTransform {
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let total = self.duration.as_secs_f32().max(0.001);
        let raw = (elapsed / total).clamp(0.0, 1.0);
        let (p, end_scale) = if self.hyprland_tiling && !self.is_spotlight {
            (hypr_ease_close(raw), HYPR_WINDOW_CLOSE_SCALE)
        } else {
            (ease_in_quad(raw), WINDOW_CLOSE_SCALE)
        };
        let s = lerp(1.0, end_scale, p);
        let dy = if self.is_spotlight { lerp(0.0, -6.0, p) } else { 0.0 };
        SurfaceTransform {
            scale_x: s,
            scale_y: s,
            pivot: if self.is_spotlight { (0.5, 0.25) } else { (0.5, 0.5) },
            translate: (0.0, dy),
            alpha: (1.0 - p).clamp(0.0, 1.0),
        }
    }

    pub fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
}

/// Opening animation for any `xdg_popup` (top-bar menu, system tray menu, dock menu, app menu).
#[derive(Debug, Clone)]
pub struct PopupAnim {
    pub surface_key: u64,
    pub anchor_edge: AnchorEdge,
    pub pivot: (f32, f32),
    pub started: Instant,
    pub duration: Duration,
}

impl PopupAnim {
    pub fn sample_transform(&self, now: Instant) -> SurfaceTransform {
        let elapsed_s = now.saturating_duration_since(self.started).as_secs_f32();
        let total_s = self.duration.as_secs_f32().max(0.001);
        let geom_t = (elapsed_s / total_s).clamp(0.0, 1.0);
        let fade_t = ((elapsed_s * 1000.0) / MENU_FADE_MS as f32).clamp(0.0, 1.0);

        let geom_p = ease_out_back(geom_t);
        let s = lerp(MENU_OPEN_SCALE, 1.0, geom_p);
        let alpha = ease_out_quad(fade_t).clamp(0.0, 1.0);
        let shift = lerp(MENU_OPEN_OFFSET_PX, 0.0, geom_p);
        let translate = match self.anchor_edge {
            AnchorEdge::Top => (0.0, -shift),
            AnchorEdge::Bottom => (0.0, shift),
            AnchorEdge::Left => (-shift, 0.0),
            AnchorEdge::Right => (shift, 0.0),
        };
        SurfaceTransform {
            scale_x: s,
            scale_y: s,
            pivot: self.pivot,
            translate,
            alpha,
        }
    }

    pub fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
}

/// Short-lived (150ms) retract animation for a dismissed `xdg_popup`.
#[derive(Debug, Clone)]
pub struct ClosingPopupAnim {
    pub surface_key: u64,
    pub output_name: String,
    pub anchor_edge: AnchorEdge,
    pub pivot: (f32, f32),
    pub rect: RectI32,
    pub started: Instant,
    pub duration: Duration,
}

impl ClosingPopupAnim {
    pub fn sample_transform(&self, now: Instant) -> SurfaceTransform {
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let total = self.duration.as_secs_f32().max(0.001);
        let p = ease_in_cubic((elapsed / total).clamp(0.0, 1.0));
        let s = lerp(1.0, MENU_CLOSE_SCALE, p);
        let shift = lerp(0.0, MENU_OPEN_OFFSET_PX * 0.65, p);
        let translate = match self.anchor_edge {
            AnchorEdge::Top => (0.0, -shift),
            AnchorEdge::Bottom => (0.0, shift),
            AnchorEdge::Left => (-shift, 0.0),
            AnchorEdge::Right => (shift, 0.0),
        };
        SurfaceTransform {
            scale_x: s,
            scale_y: s,
            pivot: self.pivot,
            translate,
            alpha: (1.0 - p).clamp(0.0, 1.0),
        }
    }

    pub fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
}

/// macOS motion profile per `zwlr_layer_shell_v1` namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerAnimPreset {
    None,
    ControlCenter,
    Notch,
    NotchExpand,
    NotchCollapse,
    NotificationCenter,
    NotificationBanner,
    Osd,
    Dialog,
    DesktopMenu,
    TopPanel,
    LeftBar,
    CornerFillet,
    Dock,
}

impl LayerAnimPreset {
    pub fn from_namespace(ns: &str) -> Self {
        match ns {
            "ringo-glass-control-center" => Self::ControlCenter,
            "ringo-notch" | "ringo-glass-notch" | "ringo-glass-notch-expanded" => Self::Notch,
            "ringo-notch-collapse" => Self::NotchCollapse,
            "ringo-glass-notifications" => Self::NotificationCenter,
            "ringo-glass-notification-banner" => Self::NotificationBanner,
            "ringo-glass-osd" => Self::Osd,
            "ringo-glass-dialog"
            | "ringo-desktop-view-options"
            | "ringo-widget-editor"
            | "ringo-desktop-rename"
            | "ringo-desktop-info" => Self::Dialog,
            "ringo-desktop-menu" => Self::DesktopMenu,
            "ringo-glass-panel" => Self::TopPanel,
            "ringo-glass-left-bar" => Self::LeftBar,
            "ringo-glass-corner" => Self::CornerFillet,
            "ringo-glass-dock" => Self::Dock,
            _ => Self::None,
        }
    }

    pub fn open_duration(self) -> Duration {
        match self {
            Self::ControlCenter | Self::Notch | Self::NotchExpand => MENU_OPEN_DURATION,
            Self::DesktopMenu => Duration::from_millis(200),
            Self::NotchCollapse => MENU_CLOSE_DURATION,
            Self::NotificationCenter | Self::NotificationBanner => SLIDE_IN_DURATION,
            Self::Osd => OSD_OPEN_DURATION,
            Self::Dialog => DIALOG_OPEN_DURATION,
            Self::TopPanel | Self::LeftBar | Self::CornerFillet => PANEL_SHOW_DURATION,
            Self::Dock => DOCK_SHOW_DURATION,
            Self::None => Duration::ZERO,
        }
    }

    pub fn close_duration(self) -> Duration {
        match self {
            Self::ControlCenter | Self::Notch | Self::NotchExpand | Self::NotchCollapse => {
                MENU_CLOSE_DURATION
            }
            Self::DesktopMenu => Duration::from_millis(130),
            Self::NotificationCenter | Self::NotificationBanner => SLIDE_OUT_DURATION,
            Self::Osd => OSD_CLOSE_DURATION,
            Self::Dialog => DIALOG_CLOSE_DURATION,
            Self::TopPanel | Self::LeftBar | Self::CornerFillet => PANEL_HIDE_DURATION,
            Self::Dock => DOCK_HIDE_DURATION,
            Self::None => Duration::ZERO,
        }
    }

    pub fn sample_open(self, elapsed: Duration, geo: RectI32) -> SurfaceTransform {
        let total = self.open_duration().as_secs_f32().max(0.001);
        let raw = (elapsed.as_secs_f32() / total).clamp(0.0, 1.0);
        let elapsed_ms = elapsed.as_secs_f32() * 1000.0;
        match self {
            Self::ControlCenter => {
                let g = ease_out_back(raw);
                let s = lerp(MENU_OPEN_SCALE, 1.0, g);
                let a = ease_out_quad((elapsed_ms / MENU_FADE_MS as f32).clamp(0.0, 1.0));
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.85, 0.0),
                    translate: (0.0, lerp(-MENU_OPEN_OFFSET_PX, 0.0, g)),
                    alpha: a.clamp(0.0, 1.0),
                }
            }
            Self::Notch => {
                // Initial Notch pill entrance from top edge.
                let g = ease_out_back(raw);
                let sx = lerp(0.92, 1.0, g);
                let sy = lerp(0.84, 1.0, g);
                let a = ease_out_quad((elapsed_ms / MENU_FADE_MS as f32).clamp(0.0, 1.0));
                SurfaceTransform {
                    scale_x: sx,
                    scale_y: sy,
                    pivot: (0.5, 0.0),
                    translate: (0.0, 0.0),
                    alpha: a.clamp(0.0, 1.0),
                }
            }
            Self::NotchExpand => {
                // macOS Dynamic Island / NotchNux spring expansion (280ms EASE_OUT_BACK,
                // solid obsidian surface stays opaque so it morphs continuously from the pill).
                let g = ease_out_back(raw);
                let sx = lerp(0.86, 1.0, g);
                let sy = lerp(0.76, 1.0, g);
                SurfaceTransform {
                    scale_x: sx,
                    scale_y: sy,
                    pivot: (0.5, 0.0),
                    translate: (0.0, 0.0),
                    alpha: 1.0,
                }
            }
            Self::NotchCollapse => SurfaceTransform::IDENTITY,
            Self::NotificationCenter => {
                // Exact macOS right-edge slide (`motion.js _slideIn`: 280ms EASE_OUT_EXPO).
                let p = ease_out_expo(raw);
                let dist = geo.width.max(120) as f32 + SLIDE_MARGIN_PX;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (1.0, 0.0),
                    translate: (dist * (1.0 - p), 0.0),
                    alpha: 1.0,
                }
            }
            Self::NotificationBanner => {
                let p = ease_out_expo(raw);
                let dist = geo.width.max(120) as f32 + SLIDE_MARGIN_PX;
                let a = ease_out_quad((elapsed_ms / 140.0).clamp(0.0, 1.0));
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (1.0, 0.0),
                    translate: (dist * (1.0 - p), 0.0),
                    alpha: a.clamp(0.0, 1.0),
                }
            }
            Self::Osd => {
                let p = ease_out_quint(raw);
                let s = lerp(OSD_OPEN_SCALE, 1.0, p);
                // Top-right macOS OSD drops slightly from top; bottom OSD floats slightly up.
                let dy = if geo.y < 240 {
                    lerp(-6.0, 0.0, p)
                } else {
                    lerp(OSD_OPEN_OFFSET_Y, 0.0, p)
                };
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, dy),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            Self::Dialog => {
                let p = ease_out_quint(raw);
                let s = lerp(DIALOG_OPEN_SCALE, 1.0, p);
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, lerp(-6.0, 0.0, p)),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            Self::DesktopMenu => {
                let g = ease_out_back(raw);
                let s = lerp(0.94, 1.0, g);
                let a = ease_out_quad((elapsed_ms / 130.0).clamp(0.0, 1.0));
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, lerp(-4.0, 0.0, g)),
                    alpha: a.clamp(0.0, 1.0),
                }
            }
            Self::TopPanel => {
                let p = ease_out_quint(raw);
                let h = geo.height.max(28) as f32;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.5, 0.0),
                    translate: (0.0, -h * (1.0 - p)),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            Self::LeftBar => {
                let p = ease_out_quint(raw);
                let w = geo.width.max(28) as f32;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.0, 0.5),
                    translate: (-w * (1.0 - p), 0.0),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            Self::CornerFillet => {
                let p = ease_out_quint(raw);
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.0, 0.0),
                    translate: (0.0, 0.0),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            Self::Dock => {
                let p = ease_out_quint(raw);
                let h = geo.height.max(56) as f32 + 12.0;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.5, 1.0),
                    translate: (0.0, h * (1.0 - p)),
                    alpha: p.clamp(0.0, 1.0),
                }
            }
            Self::None => SurfaceTransform::IDENTITY,
        }
    }

    pub fn sample_close(self, elapsed: Duration, geo: RectI32) -> SurfaceTransform {
        let total = self.close_duration().as_secs_f32().max(0.001);
        let raw = (elapsed.as_secs_f32() / total).clamp(0.0, 1.0);
        match self {
            Self::ControlCenter => {
                let p = ease_in_cubic(raw);
                let s = lerp(1.0, MENU_CLOSE_SCALE, p);
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.85, 0.0),
                    translate: (0.0, lerp(0.0, -4.0, p)),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::Notch | Self::NotchExpand => {
                let p = ease_in_cubic(raw);
                SurfaceTransform {
                    scale_x: lerp(1.0, 0.92, p),
                    scale_y: lerp(1.0, 0.80, p),
                    pivot: (0.5, 0.0),
                    translate: (0.0, 0.0),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::NotchCollapse => {
                // Smooth 150ms EASE_IN_CUBIC Dynamic Island retraction back into the top-center pill.
                let p = ease_in_cubic(raw);
                SurfaceTransform {
                    scale_x: lerp(1.0, 0.86, p),
                    scale_y: lerp(1.0, 0.62, p),
                    pivot: (0.5, 0.0),
                    translate: (0.0, 0.0),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::NotificationCenter => {
                // Exact macOS right-edge slide-out (`motion.js _slideOut`: 150ms EASE_IN_CUBIC).
                let p = ease_in_cubic(raw);
                let dist = geo.width.max(120) as f32 + SLIDE_MARGIN_PX;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (1.0, 0.0),
                    translate: (dist * p, 0.0),
                    alpha: 1.0,
                }
            }
            Self::NotificationBanner => {
                let p = ease_in_cubic(raw);
                let dist = geo.width.max(120) as f32 + SLIDE_MARGIN_PX;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (1.0, 0.0),
                    translate: (dist * p, 0.0),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::Osd => {
                let p = ease_in_cubic(raw);
                let s = lerp(1.0, OSD_CLOSE_SCALE, p);
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, if geo.y < 240 { lerp(0.0, -4.0, p) } else { lerp(0.0, 6.0, p) }),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::Dialog => {
                let p = ease_in_quad(raw);
                let s = lerp(1.0, DIALOG_CLOSE_SCALE, p);
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, 0.0),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::DesktopMenu => {
                let p = ease_in_cubic(raw);
                let s = lerp(1.0, 0.96, p);
                SurfaceTransform {
                    scale_x: s,
                    scale_y: s,
                    pivot: (0.5, 0.5),
                    translate: (0.0, 0.0),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::TopPanel => {
                let p = ease_in_cubic(raw);
                let h = geo.height.max(28) as f32;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.5, 0.0),
                    translate: (0.0, -h * p),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::LeftBar => {
                let p = ease_in_cubic(raw);
                let w = geo.width.max(28) as f32;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.0, 0.5),
                    translate: (-w * p, 0.0),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::CornerFillet => {
                let p = ease_in_cubic(raw);
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.0, 0.0),
                    translate: (0.0, 0.0),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::Dock => {
                let p = ease_in_cubic(raw);
                let h = geo.height.max(56) as f32 + 12.0;
                SurfaceTransform {
                    scale_x: 1.0,
                    scale_y: 1.0,
                    pivot: (0.5, 1.0),
                    translate: (0.0, h * p),
                    alpha: (1.0 - p).clamp(0.0, 1.0),
                }
            }
            Self::None => SurfaceTransform::IDENTITY,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LayerOpenAnim {
    pub key: String,
    pub preset: LayerAnimPreset,
    pub started: Instant,
    pub duration: Duration,
}

impl LayerOpenAnim {
    pub fn sample_transform(&self, now: Instant, geo: RectI32) -> SurfaceTransform {
        self.preset
            .sample_open(now.saturating_duration_since(self.started), geo)
    }

    pub fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
}

#[derive(Debug, Clone)]
pub struct ClosingLayerAnim {
    pub key: String,
    pub output_name: String,
    pub layer_is_overlay: bool,
    pub preset: LayerAnimPreset,
    pub rect: RectI32,
    pub started: Instant,
    pub duration: Duration,
}

impl ClosingLayerAnim {
    pub fn sample_transform(&self, now: Instant) -> SurfaceTransform {
        self.preset
            .sample_close(now.saturating_duration_since(self.started), self.rect)
    }

    pub fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceSlideAxis {
    Horizontal,
    Vertical { dir_y: i8 },
}

#[derive(Debug, Clone)]
pub struct WorkspaceTransition {
    pub from: usize,
    pub to: usize,
    pub axis: WorkspaceSlideAxis,
    pub started: Instant,
    pub duration: Duration,
}

#[derive(Debug, Default)]
pub struct AnimationManager {
    pub enabled: bool,
    window_anims: HashMap<u64, WindowAnimation>,
    closing_windows: HashMap<u64, ClosingWindowAnim>,
    popup_anims: HashMap<u64, PopupAnim>,
    closing_popups: HashMap<u64, ClosingPopupAnim>,
    layer_open_anims: HashMap<String, LayerOpenAnim>,
    closing_layers: HashMap<String, ClosingLayerAnim>,
    workspace_transition: Option<WorkspaceTransition>,
    overview_progress: f32,
    overview_target: f32,
    overview_last_tick: Option<Instant>,
    overview_all_workspaces_mode: bool,
    overview_mode_progress: f32,
    overview_mode_target: f32,
    overview_mode_last_tick: Option<Instant>,
    overlay_progress: f32,
    overlay_target: f32,
    overlay_last_tick: Option<Instant>,
}

impl AnimationManager {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            window_anims: HashMap::new(),
            closing_windows: HashMap::new(),
            popup_anims: HashMap::new(),
            closing_popups: HashMap::new(),
            layer_open_anims: HashMap::new(),
            closing_layers: HashMap::new(),
            workspace_transition: None,
            overview_progress: 0.0,
            overview_target: 0.0,
            overview_last_tick: None,
            overview_all_workspaces_mode: false,
            overview_mode_progress: 0.0,
            overview_mode_target: 0.0,
            overview_mode_last_tick: None,
            overlay_progress: 0.0,
            overlay_target: 0.0,
            overlay_last_tick: None,
        }
    }

    pub fn start_window(&mut self, window_id: u64, kind: WindowAnimKind, dock_target: Option<RectI32>) {
        if !self.enabled {
            self.window_anims.remove(&window_id);
            return;
        }
        let duration = match kind {
            WindowAnimKind::Map => WINDOW_OPEN_DURATION,
            WindowAnimKind::TilingMap => HYPR_WINDOW_OPEN_DURATION,
            WindowAnimKind::SpotlightMap => SPOTLIGHT_OPEN_DURATION,
            WindowAnimKind::Minimize | WindowAnimKind::Unminimize => WINDOW_MINIMIZE_DURATION,
            WindowAnimKind::Geometry { .. } => WINDOW_GEOMETRY_DURATION,
            WindowAnimKind::TilingGeometry { .. } => HYPR_WINDOW_MOVE_DURATION,
        };
        self.closing_windows.remove(&window_id);
        self.window_anims.insert(
            window_id,
            WindowAnimation {
                kind,
                started: Instant::now(),
                duration,
                dock_target,
            },
        );
    }

    pub fn start_closing_window(
        &mut self,
        window_id: u64,
        rect: RectI32,
        output_name: String,
        workspace: usize,
        is_spotlight: bool,
    ) {
        self.start_closing_window_styled(window_id, rect, output_name, workspace, is_spotlight, false);
    }

    pub fn start_closing_window_styled(
        &mut self,
        window_id: u64,
        rect: RectI32,
        output_name: String,
        workspace: usize,
        is_spotlight: bool,
        hyprland_tiling: bool,
    ) {
        self.window_anims.remove(&window_id);
        if !self.enabled || rect.width <= 0 || rect.height <= 0 {
            self.closing_windows.remove(&window_id);
            return;
        }
        // Strictly cap concurrent closing snapshots to keep GPU memory bounded.
        if self.closing_windows.len() >= 12 {
            if let Some(oldest) = self
                .closing_windows
                .iter()
                .min_by_key(|(_, a)| a.started)
                .map(|(k, _)| *k)
            {
                self.closing_windows.remove(&oldest);
            }
        }
        self.closing_windows.insert(
            window_id,
            ClosingWindowAnim {
                id: window_id,
                rect,
                output_name,
                workspace,
                is_spotlight,
                hyprland_tiling: hyprland_tiling && !is_spotlight,
                started: Instant::now(),
                duration: if is_spotlight {
                    SPOTLIGHT_CLOSE_DURATION
                } else if hyprland_tiling {
                    HYPR_WINDOW_CLOSE_DURATION
                } else {
                    WINDOW_CLOSE_DURATION
                },
            },
        );
    }

    pub fn current_window_visual_rect(&self, window_id: u64, now: Instant, fallback: RectI32) -> RectI32 {
        self.window_anims
            .get(&window_id)
            .map(|a| a.current_visual_rect(now, fallback))
            .unwrap_or(fallback)
    }

    pub fn remove_window(&mut self, window_id: u64) {
        self.window_anims.remove(&window_id);
    }

    pub fn get_window(&self, window_id: u64) -> Option<&WindowAnimation> {
        self.window_anims.get(&window_id)
    }

    pub fn is_window_minimizing(&self, window_id: u64) -> bool {
        self.window_anims
            .get(&window_id)
            .is_some_and(|a| a.kind == WindowAnimKind::Minimize)
    }

    pub fn closing_windows(&self) -> impl Iterator<Item = &ClosingWindowAnim> {
        self.closing_windows.values()
    }

    pub fn has_closing_window(&self, id: u64) -> bool {
        self.closing_windows.contains_key(&id)
    }

    pub fn start_popup_open(&mut self, surface_key: u64, anchor_edge: AnchorEdge, pivot: (f32, f32)) {
        if !self.enabled {
            self.popup_anims.remove(&surface_key);
            return;
        }
        self.closing_popups.remove(&surface_key);
        self.popup_anims.insert(
            surface_key,
            PopupAnim {
                surface_key,
                anchor_edge,
                pivot,
                started: Instant::now(),
                duration: MENU_OPEN_DURATION,
            },
        );
    }

    pub fn start_popup_close(
        &mut self,
        surface_key: u64,
        output_name: String,
        anchor_edge: AnchorEdge,
        pivot: (f32, f32),
        rect: RectI32,
    ) {
        self.popup_anims.remove(&surface_key);
        if !self.enabled || rect.width <= 0 || rect.height <= 0 {
            self.closing_popups.remove(&surface_key);
            return;
        }
        if self.closing_popups.len() >= 8 {
            if let Some(oldest) = self
                .closing_popups
                .iter()
                .min_by_key(|(_, a)| a.started)
                .map(|(k, _)| *k)
            {
                self.closing_popups.remove(&oldest);
            }
        }
        self.closing_popups.insert(
            surface_key,
            ClosingPopupAnim {
                surface_key,
                output_name,
                anchor_edge,
                pivot,
                rect,
                started: Instant::now(),
                duration: MENU_CLOSE_DURATION,
            },
        );
    }

    pub fn get_popup_open(&self, surface_key: u64) -> Option<&PopupAnim> {
        self.popup_anims.get(&surface_key)
    }

    pub fn closing_popups(&self) -> impl Iterator<Item = &ClosingPopupAnim> {
        self.closing_popups.values()
    }

    pub fn has_closing_popup(&self, surface_key: u64) -> bool {
        self.closing_popups.contains_key(&surface_key)
    }

    pub fn layer_key(output_name: &str, namespace: &str) -> String {
        format!("{output_name}::{namespace}")
    }

    pub fn start_layer_open(&mut self, output_name: &str, namespace: &str) {
        let preset = LayerAnimPreset::from_namespace(namespace);
        let key = Self::layer_key(output_name, namespace);
        self.closing_layers.remove(&key);
        if !self.enabled || preset == LayerAnimPreset::None {
            self.layer_open_anims.remove(&key);
            return;
        }
        let duration = preset.open_duration();
        self.layer_open_anims.insert(
            key.clone(),
            LayerOpenAnim {
                key,
                preset,
                started: Instant::now(),
                duration,
            },
        );
    }

    pub fn start_layer_close(
        &mut self,
        output_name: &str,
        namespace: &str,
        layer_is_overlay: bool,
        rect: RectI32,
    ) {
        let preset = LayerAnimPreset::from_namespace(namespace);
        let key = Self::layer_key(output_name, namespace);
        self.layer_open_anims.remove(&key);
        if !self.enabled || preset == LayerAnimPreset::None || rect.width <= 0 || rect.height <= 0 {
            self.closing_layers.remove(&key);
            return;
        }
        let duration = preset.close_duration();
        self.closing_layers.insert(
            key.clone(),
            ClosingLayerAnim {
                key,
                output_name: output_name.to_string(),
                layer_is_overlay,
                preset,
                rect,
                started: Instant::now(),
                duration,
            },
        );
    }

    pub fn start_notch_expand(&mut self, output_name: &str) {
        let key = Self::layer_key(output_name, "ringo-notch");
        let collapse_key = Self::layer_key(output_name, "ringo-notch-collapse");
        self.closing_layers.remove(&collapse_key);
        if !self.enabled {
            self.layer_open_anims.remove(&key);
            return;
        }
        self.layer_open_anims.insert(
            key.clone(),
            LayerOpenAnim {
                key,
                preset: LayerAnimPreset::NotchExpand,
                started: Instant::now(),
                duration: LayerAnimPreset::NotchExpand.open_duration(),
            },
        );
    }

    pub fn start_notch_collapse(&mut self, output_name: &str, prev_rect: RectI32) {
        let key = Self::layer_key(output_name, "ringo-notch");
        self.layer_open_anims.remove(&key);
        let collapse_key = Self::layer_key(output_name, "ringo-notch-collapse");
        if !self.enabled || prev_rect.width <= 0 || prev_rect.height <= 0 {
            self.closing_layers.remove(&collapse_key);
            return;
        }
        self.closing_layers.insert(
            collapse_key.clone(),
            ClosingLayerAnim {
                key: collapse_key,
                output_name: output_name.to_string(),
                layer_is_overlay: true,
                preset: LayerAnimPreset::NotchCollapse,
                rect: prev_rect,
                started: Instant::now(),
                duration: LayerAnimPreset::NotchCollapse.close_duration(),
            },
        );
    }

    pub fn get_layer_open(&self, output_name: &str, namespace: &str) -> Option<&LayerOpenAnim> {
        let key = Self::layer_key(output_name, namespace);
        self.layer_open_anims.get(&key)
    }

    pub fn closing_layers(&self) -> impl Iterator<Item = &ClosingLayerAnim> {
        self.closing_layers.values()
    }

    pub fn has_closing_layer(&self, key: &str) -> bool {
        self.closing_layers.contains_key(key)
    }

    pub fn start_workspace_switch(&mut self, from: usize, to: usize) {
        self.start_workspace_switch_2d(from, 0, to, 0);
    }

    pub fn start_workspace_switch_2d(
        &mut self,
        from: usize,
        from_row: usize,
        to: usize,
        to_row: usize,
    ) {
        if !self.enabled || from == to {
            self.workspace_transition = None;
            return;
        }
        let axis = if from_row != to_row {
            WorkspaceSlideAxis::Vertical {
                dir_y: if to_row > from_row { 1 } else { -1 },
            }
        } else {
            WorkspaceSlideAxis::Horizontal
        };
        self.workspace_transition = Some(WorkspaceTransition {
            from,
            to,
            axis,
            started: Instant::now(),
            duration: SPACES_SWITCH_DURATION,
        });
    }

    pub fn workspace_progress(&self, now: Instant) -> Option<(usize, usize, f32)> {
        let (from, to, _, p) = self.workspace_progress_2d(now)?;
        Some((from, to, p))
    }

    pub fn workspace_progress_2d(
        &self,
        now: Instant,
    ) -> Option<(usize, usize, WorkspaceSlideAxis, f32)> {
        let tr = self.workspace_transition.as_ref()?;
        let elapsed = now.saturating_duration_since(tr.started).as_secs_f32();
        let total = tr.duration.as_secs_f32().max(0.001);
        Some((
            tr.from,
            tr.to,
            tr.axis,
            ease_out_quint((elapsed / total).clamp(0.0, 1.0)),
        ))
    }

    pub fn remap_workspaces(&mut self, remap: &crate::wm::WorkspaceRemap) {
        if remap.is_identity() {
            return;
        }
        for cw in self.closing_windows.values_mut() {
            cw.workspace = remap.map_opt(cw.workspace).unwrap_or(usize::MAX);
        }
        if let Some(tr) = &mut self.workspace_transition {
            match (remap.map_opt(tr.from), remap.map_opt(tr.to)) {
                (Some(new_from), Some(new_to)) if new_from != new_to => {
                    tr.from = new_from;
                    tr.to = new_to;
                }
                _ => {
                    self.workspace_transition = None;
                }
            }
        }
    }

    pub fn clear_workspace_transition(&mut self) {
        self.workspace_transition = None;
    }

    pub fn set_overview_state(
        &mut self,
        mode: ringo_ipc::OverviewMode,
        prev_mode: ringo_ipc::OverviewMode,
    ) {
        match mode {
            ringo_ipc::OverviewMode::Closed => {
                self.set_overview_target(false);
            }
            ringo_ipc::OverviewMode::Standard => {
                self.overview_all_workspaces_mode = false;
                self.overview_mode_target = 0.0;
                if prev_mode == ringo_ipc::OverviewMode::AllWorkspaces && self.enabled {
                    self.overview_mode_last_tick = Some(Instant::now());
                } else {
                    self.overview_mode_progress = 0.0;
                    self.overview_mode_last_tick = None;
                }
                self.set_overview_target(true);
            }
            ringo_ipc::OverviewMode::AllWorkspaces => {
                self.overview_all_workspaces_mode = true;
                self.overview_mode_target = 1.0;
                if prev_mode == ringo_ipc::OverviewMode::Standard && self.enabled {
                    self.overview_mode_last_tick = Some(Instant::now());
                } else {
                    self.overview_mode_progress = 1.0;
                    self.overview_mode_last_tick = None;
                }
                self.set_overview_target(true);
            }
        }
    }

    pub fn set_overview_target(&mut self, active: bool) {
        self.overview_target = if active { 1.0 } else { 0.0 };
        if !self.enabled {
            self.overview_progress = self.overview_target;
            self.overview_last_tick = None;
        } else if (self.overview_progress - self.overview_target).abs() < 0.001 {
            self.overview_progress = self.overview_target;
            self.overview_last_tick = None;
        } else {
            self.overview_last_tick = Some(Instant::now());
        }
        self.set_overlay_target(active);
    }

    pub fn overview_progress(&self) -> f32 {
        self.overview_progress
    }

    /// Eased Mission Control progress (`ease_out_quint` opening, mirrored `1 - ease_out_quint(1 - p)`
    /// closing so dismissing lands back on the desktop with silky deceleration).
    pub fn overview_eased(&self) -> f32 {
        if self.overview_target > 0.5 {
            ease_out_quint(self.overview_progress)
        } else {
            1.0 - ease_out_quint(1.0 - self.overview_progress)
        }
    }

    /// Eased `Standard (0.0) <-> AllWorkspaces (1.0)` morph factor.
    pub fn overview_mode_eased(&self) -> f32 {
        if self.overview_mode_target > 0.5 {
            ease_out_quint(self.overview_mode_progress)
        } else {
            1.0 - ease_out_quint(1.0 - self.overview_mode_progress)
        }
    }

    pub fn overview_all_workspaces(&self) -> bool {
        self.overview_all_workspaces_mode
    }

    pub fn set_overlay_target(&mut self, active: bool) {
        self.overlay_target = if active { 1.0 } else { 0.0 };
        if !self.enabled {
            self.overlay_progress = self.overlay_target;
            self.overlay_last_tick = None;
        } else if (self.overlay_progress - self.overlay_target).abs() < 0.001 {
            self.overlay_progress = self.overlay_target;
            self.overlay_last_tick = None;
        } else {
            self.overlay_last_tick = Some(Instant::now());
        }
    }

    pub fn overlay_progress(&self) -> f32 {
        self.overlay_progress
    }

    /// Eased overlay opacity/scale progress (`ease_out_quint` opening, `ease_in_cubic` closing).
    pub fn overlay_eased(&self) -> f32 {
        if self.overlay_target > 0.5 {
            ease_out_quint(self.overlay_progress)
        } else {
            1.0 - ease_in_cubic(1.0 - self.overlay_progress)
        }
    }

    /// Advances active animations and prunes completed entries immediately.
    /// Returns `(window_id, kind)` pairs that just finished so callers can finalize minimize state.
    pub fn tick(&mut self, now: Instant) -> Vec<(u64, WindowAnimKind)> {
        let mut finished = Vec::new();
        self.window_anims.retain(|&id, anim| {
            if anim.is_done(now) {
                finished.push((id, anim.kind));
                false
            } else {
                true
            }
        });
        self.closing_windows.retain(|_, anim| !anim.is_done(now));
        self.popup_anims.retain(|_, anim| !anim.is_done(now));
        self.closing_popups.retain(|_, anim| !anim.is_done(now));
        self.layer_open_anims.retain(|_, anim| !anim.is_done(now));
        self.closing_layers.retain(|_, anim| !anim.is_done(now));

        if let Some(tr) = &self.workspace_transition {
            if now.saturating_duration_since(tr.started) >= tr.duration {
                self.workspace_transition = None;
            }
        }

        let use_all_ws_dur = self.overview_all_workspaces_mode
            && (self.overview_last_tick.is_some() || self.overview_progress > 0.001);

        if let Some(last) = self.overview_last_tick {
            let dt = now.saturating_duration_since(last).as_secs_f32();
            let dur = if self.overview_all_workspaces_mode {
                if self.overview_target > 0.5 {
                    ALL_WORKSPACES_OPEN_DURATION.as_secs_f32()
                } else {
                    ALL_WORKSPACES_CLOSE_DURATION.as_secs_f32()
                }
            } else if self.overview_target > 0.5 {
                OVERVIEW_OPEN_DURATION.as_secs_f32()
            } else {
                OVERVIEW_CLOSE_DURATION.as_secs_f32()
            };
            let step = dt / dur.max(0.001);
            if self.overview_progress < self.overview_target {
                self.overview_progress = (self.overview_progress + step).min(self.overview_target);
            } else if self.overview_progress > self.overview_target {
                self.overview_progress = (self.overview_progress - step).max(self.overview_target);
            }
            if (self.overview_progress - self.overview_target).abs() < 0.001 {
                self.overview_progress = self.overview_target;
                self.overview_last_tick = None;
            } else {
                self.overview_last_tick = Some(now);
            }
        }

        if let Some(last) = self.overview_mode_last_tick {
            let dt = now.saturating_duration_since(last).as_secs_f32();
            let dur = OVERVIEW_MODE_SWITCH_DURATION.as_secs_f32();
            let step = dt / dur.max(0.001);
            if self.overview_mode_progress < self.overview_mode_target {
                self.overview_mode_progress =
                    (self.overview_mode_progress + step).min(self.overview_mode_target);
            } else if self.overview_mode_progress > self.overview_mode_target {
                self.overview_mode_progress =
                    (self.overview_mode_progress - step).max(self.overview_mode_target);
            }
            if (self.overview_mode_progress - self.overview_mode_target).abs() < 0.001 {
                self.overview_mode_progress = self.overview_mode_target;
                self.overview_mode_last_tick = None;
            } else {
                self.overview_mode_last_tick = Some(now);
            }
        }

        if let Some(last) = self.overlay_last_tick {
            let dt = now.saturating_duration_since(last).as_secs_f32();
            let dur = if use_all_ws_dur {
                if self.overlay_target > 0.5 {
                    ALL_WORKSPACES_OPEN_DURATION.as_secs_f32()
                } else {
                    ALL_WORKSPACES_CLOSE_DURATION.as_secs_f32()
                }
            } else if self.overlay_target > 0.5 {
                OVERVIEW_OPEN_DURATION.as_secs_f32()
            } else {
                OVERVIEW_CLOSE_DURATION.as_secs_f32()
            };
            let step = dt / dur.max(0.001);
            if self.overlay_progress < self.overlay_target {
                self.overlay_progress = (self.overlay_progress + step).min(self.overlay_target);
            } else if self.overlay_progress > self.overlay_target {
                self.overlay_progress = (self.overlay_progress - step).max(self.overlay_target);
            }
            if (self.overlay_progress - self.overlay_target).abs() < 0.001 {
                self.overlay_progress = self.overlay_target;
                self.overlay_last_tick = None;
            } else {
                self.overlay_last_tick = Some(now);
            }
        }

        if self.overview_progress <= 0.001 && self.overview_target < 0.5 && self.overview_last_tick.is_none() {
            self.overview_all_workspaces_mode = false;
        }

        finished
    }

    pub fn is_animating(&self) -> bool {
        !self.window_anims.is_empty()
            || !self.closing_windows.is_empty()
            || !self.popup_anims.is_empty()
            || !self.closing_popups.is_empty()
            || !self.layer_open_anims.is_empty()
            || !self.closing_layers.is_empty()
            || self.workspace_transition.is_some()
            || self.overview_last_tick.is_some()
            || self.overview_mode_last_tick.is_some()
            || self.overlay_last_tick.is_some()
    }

    pub fn live_count(&self) -> u64 {
        let mut n = self.window_anims.len() as u64
            + self.closing_windows.len() as u64
            + self.popup_anims.len() as u64
            + self.closing_popups.len() as u64
            + self.layer_open_anims.len() as u64
            + self.closing_layers.len() as u64;
        if self.workspace_transition.is_some() {
            n += 1;
        }
        if self.overview_last_tick.is_some() {
            n += 1;
        }
        if self.overview_mode_last_tick.is_some() {
            n += 1;
        }
        if self.overlay_last_tick.is_some() {
            n += 1;
        }
        n
    }
}

pub fn ease_out_cubic(t: f32) -> f32 {
    ringo_ipc::motion::ease_out_cubic(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prunes_completed_animations_immediately() {
        let mut mgr = AnimationManager::new(true);
        mgr.start_window(10, WindowAnimKind::Map, None);
        mgr.start_closing_window(11, RectI32::new(0, 0, 400, 300), "DP-2".into(), 0, false);
        mgr.start_popup_open(99, AnchorEdge::Top, (0.5, 0.0));
        mgr.start_layer_open("DP-2", "ringo-glass-control-center");
        mgr.start_layer_close("DP-2", "ringo-glass-notifications", true, RectI32::new(0, 0, 340, 420));
        assert_eq!(mgr.live_count(), 5);

        let later = Instant::now() + WINDOW_MINIMIZE_DURATION + Duration::from_millis(50);
        let done = mgr.tick(later);
        assert_eq!(done, vec![(10, WindowAnimKind::Map)]);
        assert_eq!(mgr.live_count(), 0);
        assert!(!mgr.is_animating());
    }

    #[test]
    fn layer_presets_match_macos_contracts() {
        let geo = RectI32::new(1500, 36, 340, 420);
        let nc_start = LayerAnimPreset::NotificationCenter.sample_open(Duration::ZERO, geo);
        assert!(nc_start.translate.0 >= 360.0, "Notification Center must slide from right edge");
        assert!((nc_start.alpha - 1.0).abs() < 1e-4);

        let notch_start = LayerAnimPreset::Notch.sample_open(Duration::ZERO, geo);
        assert_eq!(notch_start.pivot, (0.5, 0.0));
        assert!(notch_start.scale_x < 0.95 && notch_start.scale_y < 0.90);

        let cc_mid = LayerAnimPreset::ControlCenter.sample_open(Duration::from_millis(140), geo);
        assert!(cc_mid.alpha >= 0.0 && cc_mid.alpha <= 1.0);
        assert_eq!(cc_mid.pivot, (0.85, 0.0));
    }

    #[test]
    fn reopen_cancels_in_flight_close_snapshot() {
        let mut mgr = AnimationManager::new(true);
        mgr.start_layer_close("DP-2", "ringo-glass-control-center", true, RectI32::new(0, 0, 320, 400));
        assert!(mgr.has_closing_layer("DP-2::ringo-glass-control-center"));
        mgr.start_layer_open("DP-2", "ringo-glass-control-center");
        assert!(!mgr.has_closing_layer("DP-2::ringo-glass-control-center"));
        assert!(mgr.get_layer_open("DP-2", "ringo-glass-control-center").is_some());
    }

    #[test]
    fn notch_expand_and_collapse_morph_cancel_cleanly() {
        let mut mgr = AnimationManager::new(true);
        let expanded_rect = RectI32::new(790, 0, 340, 180);
        mgr.start_notch_expand("DP-2");
        let open = mgr.get_layer_open("DP-2", "ringo-notch").expect("notch expand anim");
        assert_eq!(open.preset, LayerAnimPreset::NotchExpand);
        let start_tf = open.sample_transform(open.started, expanded_rect);
        assert_eq!(start_tf.pivot, (0.5, 0.0));
        assert!((start_tf.alpha - 1.0).abs() < 1e-4, "notch expand stays solid obsidian");

        mgr.start_notch_collapse("DP-2", expanded_rect);
        assert!(mgr.get_layer_open("DP-2", "ringo-notch").is_none());
        assert!(mgr.has_closing_layer("DP-2::ringo-notch-collapse"));

        // Re-expanding mid-collapse cancels the closing snapshot immediately.
        mgr.start_notch_expand("DP-2");
        assert!(!mgr.has_closing_layer("DP-2::ringo-notch-collapse"));
        assert!(mgr.get_layer_open("DP-2", "ringo-notch").is_some());
    }

    #[test]
    fn magic_lamp_reverses_for_unminimize_and_popup_alpha_never_overshoots() {
        let mut mgr = AnimationManager::new(true);
        let dock = Some(RectI32::new(900, 1020, 48, 48));
        mgr.start_window(1, WindowAnimKind::Minimize, dock);
        let a_min = mgr.get_window(1).unwrap();
        let p0 = a_min.magic_lamp_progress(a_min.started).unwrap();
        let p1 = a_min.magic_lamp_progress(a_min.started + WINDOW_MINIMIZE_DURATION).unwrap();
        assert!(p0 < 0.01 && (p1 - 1.0).abs() < 0.01);

        mgr.start_window(2, WindowAnimKind::Unminimize, dock);
        let a_unmin = mgr.get_window(2).unwrap();
        let u0 = a_unmin.magic_lamp_progress(a_unmin.started).unwrap();
        let u1 = a_unmin.magic_lamp_progress(a_unmin.started + WINDOW_MINIMIZE_DURATION).unwrap();
        assert!((u0 - 1.0).abs() < 0.01 && u1 < 0.01);

        mgr.start_popup_open(77, AnchorEdge::Top, (0.5, 0.0));
        let pop = mgr.get_popup_open(77).unwrap();
        for ms in (0..=280).step_by(10) {
            let tf = pop.sample_transform(pop.started + Duration::from_millis(ms));
            assert!(
                tf.alpha >= 0.0 && tf.alpha <= 1.0,
                "popup alpha must stay clamped [0,1] at {ms}ms, got {}",
                tf.alpha
            );
        }
    }

    #[test]
    fn hyprland_tiling_animations_and_retargeting_are_smooth() {
        let mut mgr = AnimationManager::new(true);

        // TilingMap pops in smoothly with alpha strictly bounded to [0, 1].
        mgr.start_window(100, WindowAnimKind::TilingMap, None);
        let map_anim = mgr.get_window(100).unwrap();
        let rect = RectI32::new(0, 32, 960, 1000);
        let tf0 = map_anim.sample_transform(map_anim.started, rect);
        assert!((tf0.scale_x - HYPR_WINDOW_OPEN_SCALE).abs() < 1e-4);
        assert_eq!(tf0.pivot, (0.5, 0.5));
        for ms in (0..=320).step_by(16) {
            let tf = map_anim.sample_transform(map_anim.started + Duration::from_millis(ms), rect);
            assert!(tf.alpha >= 0.0 && tf.alpha <= 1.0, "alpha out of bounds at {ms}ms: {}", tf.alpha);
        }
        let tf_end = map_anim.sample_transform(map_anim.started + HYPR_WINDOW_OPEN_DURATION, rect);
        assert!((tf_end.scale_x - 1.0).abs() < 1e-4 && (tf_end.alpha - 1.0).abs() < 1e-4);

        // Mid-flight retargeting reads the interpolated rect rather than jumping to destination.
        let r0 = RectI32::new(0, 32, 1920, 1000);
        let r1 = RectI32::new(0, 32, 960, 1000);
        mgr.start_window(101, WindowAnimKind::TilingGeometry { from: r0, to: r1 }, None);
        let started = mgr.get_window(101).unwrap().started;
        let mid = mgr.current_window_visual_rect(101, started + Duration::from_millis(80), r1);
        assert!(mid.width < r0.width && mid.width > r1.width, "mid={mid:?}");

        // Hyprland close shrinks smoothly toward HYPR_WINDOW_CLOSE_SCALE.
        mgr.start_closing_window_styled(102, r1, "DP-2".into(), 0, false, true);
        let cw = mgr.closing_windows().find(|c| c.id == 102).unwrap();
        assert!(cw.hyprland_tiling);
        assert_eq!(cw.duration, HYPR_WINDOW_CLOSE_DURATION);
        let c0 = cw.sample_transform(cw.started);
        let c1 = cw.sample_transform(cw.started + HYPR_WINDOW_CLOSE_DURATION);
        assert!((c0.scale_x - 1.0).abs() < 1e-4 && (c0.alpha - 1.0).abs() < 1e-4);
        assert!((c1.scale_x - HYPR_WINDOW_CLOSE_SCALE).abs() < 1e-4 && c1.alpha.abs() < 1e-4);
    }

    #[test]
    fn workspace_transition_2d_selects_horizontal_or_vertical_and_prunes() {
        let mut mgr = AnimationManager::new(true);
        mgr.start_workspace_switch_2d(0, 0, 1, 0);
        let (_, _, axis_h, _) = mgr.workspace_progress_2d(Instant::now()).unwrap();
        assert_eq!(axis_h, WorkspaceSlideAxis::Horizontal);

        mgr.start_workspace_switch_2d(0, 0, 2, 1);
        let (_, _, axis_down, _) = mgr.workspace_progress_2d(Instant::now()).unwrap();
        assert_eq!(axis_down, WorkspaceSlideAxis::Vertical { dir_y: 1 });

        mgr.start_workspace_switch_2d(2, 1, 0, 0);
        let (_, _, axis_up, _) = mgr.workspace_progress_2d(Instant::now()).unwrap();
        assert_eq!(axis_up, WorkspaceSlideAxis::Vertical { dir_y: -1 });

        let done = Instant::now() + WORKSPACE_DURATION + Duration::from_millis(20);
        mgr.tick(done);
        assert!(mgr.workspace_progress_2d(done).is_none());
        assert!(!mgr.is_animating());
    }

    #[test]
    fn left_bar_preset_matches_top_panel_timing() {
        let preset = LayerAnimPreset::from_namespace("ringo-glass-left-bar");
        assert_eq!(preset, LayerAnimPreset::LeftBar);
        assert_eq!(preset.open_duration(), PANEL_SHOW_DURATION);
        assert_eq!(preset.close_duration(), PANEL_HIDE_DURATION);

        let corner = LayerAnimPreset::from_namespace("ringo-glass-corner");
        assert_eq!(corner, LayerAnimPreset::CornerFillet);
        assert_eq!(corner.open_duration(), PANEL_SHOW_DURATION);
        assert_eq!(corner.close_duration(), PANEL_HIDE_DURATION);
        let t = corner.sample_open(PANEL_SHOW_DURATION / 2, RectI32::new(31, 31, 21, 21));
        assert_eq!(t.translate, (0.0, 0.0));
    }

    #[test]
    fn all_workspaces_open_close_and_mode_switch_animate_smoothly_and_clean_up() {
        use ringo_ipc::OverviewMode;

        let mut mgr = AnimationManager::new(true);
        mgr.set_overview_state(OverviewMode::AllWorkspaces, OverviewMode::Closed);
        assert!(mgr.overview_all_workspaces());
        assert!(mgr.is_animating());

        // Mid-open (~80ms) eases quickly above linear 0.25 with ease_out_quint.
        let t0 = mgr.overview_last_tick.unwrap();
        mgr.tick(t0 + Duration::from_millis(80));
        let e_open = mgr.overview_eased();
        assert!(e_open > 0.5 && e_open < 1.0, "e_open={e_open}");

        // Complete open -> zero active animations.
        mgr.tick(t0 + ALL_WORKSPACES_OPEN_DURATION + Duration::from_millis(20));
        assert!((mgr.overview_eased() - 1.0).abs() < 1e-4);
        assert!(!mgr.is_animating());
        assert_eq!(mgr.live_count(), 0);

        // Close AllWorkspaces -> fast initial snap out of grid, silky deceleration at 0.0.
        mgr.set_overview_state(OverviewMode::Closed, OverviewMode::AllWorkspaces);
        assert!(mgr.is_animating());
        let t1 = mgr.overview_last_tick.unwrap();
        mgr.tick(t1 + Duration::from_millis(60));
        let e_close = mgr.overview_eased();
        assert!(e_close > 0.0 && e_close < 0.70, "e_close={e_close}");
        mgr.tick(t1 + ALL_WORKSPACES_CLOSE_DURATION + Duration::from_millis(20));
        assert!(mgr.overview_eased().abs() < 1e-4);
        assert!(!mgr.is_animating());
        assert_eq!(mgr.live_count(), 0);
        assert!(!mgr.overview_all_workspaces());

        // Standard -> AllWorkspaces mode morph 0.0 -> 1.0 and cleanup.
        mgr.set_overview_state(OverviewMode::Standard, OverviewMode::Closed);
        let ts = mgr.overview_last_tick.unwrap();
        mgr.tick(ts + OVERVIEW_OPEN_DURATION + Duration::from_millis(20));
        assert!(!mgr.is_animating());

        mgr.set_overview_state(OverviewMode::AllWorkspaces, OverviewMode::Standard);
        assert!(mgr.is_animating());
        let tm = mgr.overview_mode_last_tick.unwrap();
        mgr.tick(tm + Duration::from_millis(80));
        let em = mgr.overview_mode_eased();
        assert!(em > 0.4 && em < 1.0, "em={em}");
        mgr.tick(tm + OVERVIEW_MODE_SWITCH_DURATION + Duration::from_millis(20));
        assert!((mgr.overview_mode_eased() - 1.0).abs() < 1e-4);
        assert!(!mgr.is_animating());
        assert_eq!(mgr.live_count(), 0);
    }
}
