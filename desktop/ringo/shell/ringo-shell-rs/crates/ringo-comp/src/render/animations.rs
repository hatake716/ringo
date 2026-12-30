//! Fixed-duration macOS-conformant animation state machine with guaranteed cleanup
//! (zero leaked animation entries across windows, popups, layer surfaces, spaces, and overlays).

use ringo_ipc::motion::{
    ease_in_cubic, ease_in_out_cubic, ease_in_quad, ease_out_back, ease_out_expo, ease_out_quad,
    ease_out_quint, hypr_ease_close, hypr_ease_move, hypr_ease_open, ios_spring_close,
    ios_spring_open, lerp, step_critically_damped_spring, AnchorEdge, ALL_WORKSPACES_CLOSE_OMEGA,
    ALL_WORKSPACES_OPEN_OMEGA, DIALOG_CLOSE_DURATION, DIALOG_CLOSE_SCALE, DIALOG_OPEN_DURATION,
    DIALOG_OPEN_SCALE, DOCK_HIDE_DURATION, DOCK_SHOW_DURATION, HYPR_WINDOW_CLOSE_DURATION,
    HYPR_WINDOW_CLOSE_SCALE, HYPR_WINDOW_MOVE_DURATION, HYPR_WINDOW_OPEN_DURATION,
    HYPR_WINDOW_OPEN_FADE_MS, HYPR_WINDOW_OPEN_SCALE, LAUNCHER_CLOSE_DURATION,
    LAUNCHER_CLOSE_FADE_START, LAUNCHER_OPEN_DURATION, LAUNCHER_OPEN_FADE_MS,
    MENU_CLOSE_DURATION, MENU_CLOSE_SCALE, MENU_FADE_MS, MENU_OPEN_DURATION, MENU_OPEN_OFFSET_PX,
    MENU_OPEN_SCALE, OSD_CLOSE_DURATION, OSD_CLOSE_SCALE, OSD_OPEN_DURATION, OSD_OPEN_OFFSET_Y,
    OSD_OPEN_SCALE, OVERVIEW_CLOSE_DURATION, OVERVIEW_OPEN_DURATION, PANEL_HIDE_DURATION,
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

#[derive(Debug, Clone, Copy)]
pub struct LauncherMorphSample {
    pub rect_f: (f32, f32, f32, f32),
    pub open_progress: f32,
    pub alpha: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAnimKind {
    Map,
    TilingMap,
    SpotlightMap,
    LauncherOpen { from: RectI32 },
    Minimize,
    Unminimize,
    Geometry { from: RectI32, to: RectI32 },
    TilingGeometry { from: RectI32, to: RectI32 },
}

#[derive(Debug, Clone)]
pub struct WindowAnimation {
    pub kind: WindowAnimKind,
    pub output_name: String,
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
            WindowAnimKind::LauncherOpen { .. } => ios_spring_open(t),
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

    /// Evaluates continuous iOS SpringBoard morph rectangle `(x, y, w, h)` in global logical space,
    /// morph progress `[0, 1]`, and rapid icon-to-window crossfade alpha for `LauncherOpen`.
    pub fn launcher_morph_sample(
        &self,
        now: Instant,
        target_rect_abs: RectI32,
    ) -> Option<LauncherMorphSample> {
        let WindowAnimKind::LauncherOpen { from } = self.kind else {
            return None;
        };
        let p = ios_spring_open(self.raw_t(now)).clamp(0.0, 1.0);
        let elapsed_ms = now.saturating_duration_since(self.started).as_secs_f32() * 1000.0;
        let alpha = ease_out_quad((elapsed_ms / LAUNCHER_OPEN_FADE_MS as f32).clamp(0.0, 1.0))
            .clamp(0.0, 1.0);
        let fw = lerp(from.width.max(16) as f32, target_rect_abs.width.max(16) as f32, p);
        let fh = lerp(from.height.max(16) as f32, target_rect_abs.height.max(16) as f32, p);
        let fx = lerp(from.x as f32, target_rect_abs.x as f32, p);
        let fy = lerp(from.y as f32, target_rect_abs.y as f32, p);
        Some(LauncherMorphSample {
            rect_f: (fx, fy, fw, fh),
            open_progress: p,
            alpha,
        })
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
            WindowAnimKind::LauncherOpen { .. } => {
                let morph = self
                    .launcher_morph_sample(now, current_rect)
                    .expect("LauncherOpen kind checked");
                let cur_w = current_rect.width.max(1) as f32;
                let cur_h = current_rect.height.max(1) as f32;
                let (fx, fy, fw, fh) = morph.rect_f;
                SurfaceTransform {
                    scale_x: (fw / cur_w).clamp(0.01, 4.0),
                    scale_y: (fh / cur_h).clamp(0.01, 4.0),
                    pivot: (0.0, 0.0),
                    translate: (fx - current_rect.x as f32, fy - current_rect.y as f32),
                    alpha: morph.alpha,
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

/// Short-lived macOS, Hyprland, or iOS SpringBoard closing animation rendered from a zero-copy GPU texture snapshot.
#[derive(Debug, Clone)]
pub struct ClosingWindowAnim {
    pub id: u64,
    pub rect: RectI32,
    pub output_name: String,
    pub workspace: usize,
    pub is_spotlight: bool,
    pub hyprland_tiling: bool,
    pub launcher_target: Option<RectI32>,
    pub started: Instant,
    pub duration: Duration,
}

impl ClosingWindowAnim {
    /// Evaluates continuous iOS SpringBoard morph rectangle `(x, y, w, h)` in output-relative logical
    /// space, `open_progress` `[1 -> 0]` for squircle tightening, and late-stage icon dissolve alpha.
    pub fn launcher_morph_sample_rel(
        &self,
        now: Instant,
        start_rect_rel: RectI32,
        end_rect_rel: RectI32,
    ) -> Option<LauncherMorphSample> {
        if self.launcher_target.is_none() || self.is_spotlight {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let total = self.duration.as_secs_f32().max(0.001);
        let raw = (elapsed / total).clamp(0.0, 1.0);
        let p = ios_spring_close(raw).clamp(0.0, 1.0);
        let fade_denom = (1.0 - LAUNCHER_CLOSE_FADE_START).max(0.01);
        let fade_t = ((raw - LAUNCHER_CLOSE_FADE_START) / fade_denom).clamp(0.0, 1.0);
        let alpha = (1.0 - ease_in_quad(fade_t)).clamp(0.0, 1.0);
        let fx = lerp(start_rect_rel.x as f32, end_rect_rel.x as f32, p);
        let fy = lerp(start_rect_rel.y as f32, end_rect_rel.y as f32, p);
        let fw = lerp(
            start_rect_rel.width.max(16) as f32,
            end_rect_rel.width.max(16) as f32,
            p,
        );
        let fh = lerp(
            start_rect_rel.height.max(16) as f32,
            end_rect_rel.height.max(16) as f32,
            p,
        );
        Some(LauncherMorphSample {
            rect_f: (fx, fy, fw, fh),
            open_progress: (1.0 - p).clamp(0.0, 1.0),
            alpha,
        })
    }

    pub fn sample_transform(&self, now: Instant) -> SurfaceTransform {
        if let Some(to) = self.launcher_target {
            if let Some(morph) = self.launcher_morph_sample_rel(now, self.rect, to) {
                let cur_w = self.rect.width.max(1) as f32;
                let cur_h = self.rect.height.max(1) as f32;
                let (fx, fy, fw, fh) = morph.rect_f;
                return SurfaceTransform {
                    scale_x: (fw / cur_w).clamp(0.01, 4.0),
                    scale_y: (fh / cur_h).clamp(0.01, 4.0),
                    pivot: (0.0, 0.0),
                    translate: (fx - self.rect.x as f32, fy - self.rect.y as f32),
                    alpha: morph.alpha,
                };
            }
        }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnimDirtyOutputs {
    None,
    Specific(std::collections::HashSet<String>),
    All,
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
    overview_velocity: f32,
    overview_target: f32,
    overview_last_tick: Option<Instant>,
    overview_awaiting_first_frame: bool,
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
            overview_velocity: 0.0,
            overview_target: 0.0,
            overview_last_tick: None,
            overview_awaiting_first_frame: false,
            overlay_progress: 0.0,
            overlay_target: 0.0,
            overlay_last_tick: None,
        }
    }

    pub fn start_window(&mut self, window_id: u64, kind: WindowAnimKind, dock_target: Option<RectI32>) {
        self.start_window_on_output(window_id, kind, dock_target, String::new());
    }

    pub fn start_window_on_output(
        &mut self,
        window_id: u64,
        kind: WindowAnimKind,
        dock_target: Option<RectI32>,
        output_name: String,
    ) {
        if !self.enabled {
            self.window_anims.remove(&window_id);
            return;
        }
        let duration = match kind {
            WindowAnimKind::Map => WINDOW_OPEN_DURATION,
            WindowAnimKind::TilingMap => HYPR_WINDOW_OPEN_DURATION,
            WindowAnimKind::SpotlightMap => SPOTLIGHT_OPEN_DURATION,
            WindowAnimKind::LauncherOpen { .. } => LAUNCHER_OPEN_DURATION,
            WindowAnimKind::Minimize | WindowAnimKind::Unminimize => WINDOW_MINIMIZE_DURATION,
            WindowAnimKind::Geometry { .. } => WINDOW_GEOMETRY_DURATION,
            WindowAnimKind::TilingGeometry { .. } => HYPR_WINDOW_MOVE_DURATION,
        };
        self.closing_windows.remove(&window_id);
        self.window_anims.insert(
            window_id,
            WindowAnimation {
                kind,
                output_name,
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
        self.start_closing_window_with_target(
            window_id,
            rect,
            output_name,
            workspace,
            is_spotlight,
            false,
            None,
        );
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
        self.start_closing_window_with_target(
            window_id,
            rect,
            output_name,
            workspace,
            is_spotlight,
            hyprland_tiling,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_closing_window_with_target(
        &mut self,
        window_id: u64,
        rect: RectI32,
        output_name: String,
        workspace: usize,
        is_spotlight: bool,
        hyprland_tiling: bool,
        launcher_target: Option<RectI32>,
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
        let target = launcher_target.filter(|r| !r.is_empty() && !is_spotlight);
        self.closing_windows.insert(
            window_id,
            ClosingWindowAnim {
                id: window_id,
                rect,
                output_name,
                workspace,
                is_spotlight,
                hyprland_tiling: hyprland_tiling && !is_spotlight && target.is_none(),
                launcher_target: target,
                started: Instant::now(),
                duration: if is_spotlight {
                    SPOTLIGHT_CLOSE_DURATION
                } else if target.is_some() {
                    LAUNCHER_CLOSE_DURATION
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

    pub fn is_window_launcher_opening(&self, window_id: u64) -> bool {
        self.window_anims
            .get(&window_id)
            .is_some_and(|a| matches!(a.kind, WindowAnimKind::LauncherOpen { .. }))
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

    pub fn set_overview_state(&mut self, mode: ringo_ipc::OverviewMode) {
        self.set_overview_target(mode != ringo_ipc::OverviewMode::Closed);
    }

    pub fn set_overview_target(&mut self, active: bool) {
        self.overview_target = if active { 1.0 } else { 0.0 };
        if !self.enabled {
            self.overview_progress = self.overview_target;
            self.overview_velocity = 0.0;
            self.overview_last_tick = None;
            self.overview_awaiting_first_frame = false;
        } else if (self.overview_progress - self.overview_target).abs() < 0.0025
            && self.overview_velocity.abs() < 0.05
        {
            self.overview_progress = self.overview_target;
            self.overview_velocity = 0.0;
            self.overview_last_tick = None;
            self.overview_awaiting_first_frame = false;
        } else {
            self.overview_awaiting_first_frame =
                active && self.overview_progress <= 0.002 && self.overview_last_tick.is_none();
            self.overview_last_tick = Some(Instant::now());
        }
    }

    pub fn overview_progress(&self) -> f32 {
        self.overview_progress
    }

    /// Current critically-damped spring position in `[0.0, 1.0]` for 全体ビュー spatial zoom.
    pub fn overview_eased(&self) -> f32 {
        self.overview_progress
    }

    pub fn is_overview_animating(&self) -> bool {
        self.overview_last_tick.is_some()
    }

    /// Aligns the spring start timestamp right after Frame 0 rasterization & GPU upload
    /// so initial CPU upload time is not deducted from Frame 1.
    pub fn mark_overview_first_frame_ready(&mut self, now: Instant) {
        if self.overview_awaiting_first_frame {
            self.overview_awaiting_first_frame = false;
            if self.overview_last_tick.is_some() && self.overview_progress < 0.05 {
                self.overview_last_tick = Some(now);
            }
        }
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

        if let Some(last) = self.overview_last_tick {
            let dt = now.saturating_duration_since(last).as_secs_f32();
            let omega = if self.overview_target > 0.5 {
                ALL_WORKSPACES_OPEN_OMEGA
            } else {
                ALL_WORKSPACES_CLOSE_OMEGA
            };
            let (next_pos, next_vel) = step_critically_damped_spring(
                self.overview_progress,
                self.overview_velocity,
                self.overview_target,
                omega,
                dt,
            );
            self.overview_progress = next_pos;
            self.overview_velocity = next_vel;
            if (self.overview_progress - self.overview_target).abs() < 0.0025
                && self.overview_velocity.abs() < 0.05
            {
                self.overview_progress = self.overview_target;
                self.overview_velocity = 0.0;
                self.overview_last_tick = None;
                self.overview_awaiting_first_frame = false;
            } else {
                self.overview_last_tick = Some(now);
            }
        }

        if let Some(last) = self.overlay_last_tick {
            let dt = now.saturating_duration_since(last).as_secs_f32();
            let dur = if self.overlay_target > 0.5 {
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
            || self.overlay_last_tick.is_some()
    }

    /// Returns which outputs must redraw for currently active animations, allowing idle
    /// secondary monitors to stay at 0 Hz during single-output popups/window/layer animations.
    pub fn dirty_outputs(&self) -> AnimDirtyOutputs {
        if self.workspace_transition.is_some()
            || self.overview_last_tick.is_some()
            || self.overlay_last_tick.is_some()
        {
            return AnimDirtyOutputs::All;
        }
        let mut outs = std::collections::HashSet::new();
        for anim in self.window_anims.values() {
            if anim.output_name.is_empty() {
                return AnimDirtyOutputs::All;
            }
            outs.insert(anim.output_name.clone());
        }
        for cw in self.closing_windows.values() {
            if cw.output_name.is_empty() {
                return AnimDirtyOutputs::All;
            }
            outs.insert(cw.output_name.clone());
        }
        for cp in self.closing_popups.values() {
            if cp.output_name.is_empty() {
                return AnimDirtyOutputs::All;
            }
            outs.insert(cp.output_name.clone());
        }
        for cl in self.closing_layers.values() {
            if cl.output_name.is_empty() {
                return AnimDirtyOutputs::All;
            }
            outs.insert(cl.output_name.clone());
        }
        for key in self.layer_open_anims.keys() {
            if let Some((out_name, _)) = key.split_once("::") {
                outs.insert(out_name.to_string());
            } else {
                return AnimDirtyOutputs::All;
            }
        }
        if !self.popup_anims.is_empty() {
            // PopupAnim doesn't store output_name; redraw all outputs while popup blooms (280ms).
            return AnimDirtyOutputs::All;
        }
        if outs.is_empty() {
            AnimDirtyOutputs::None
        } else {
            AnimDirtyOutputs::Specific(outs)
        }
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
    fn all_workspaces_spring_animates_smoothly_retargets_c1_and_cleans_up() {
        use ringo_ipc::motion::{ALL_WORKSPACES_CLOSE_DURATION, ALL_WORKSPACES_OPEN_DURATION};
        use ringo_ipc::OverviewMode;

        let mut mgr = AnimationManager::new(true);
        mgr.set_overview_state(OverviewMode::AllWorkspaces);
        assert!(mgr.is_overview_animating());
        assert!(mgr.is_animating());

        // Mid-open (~80ms) progresses smoothly along the critically damped spring (no harsh snap).
        let t0 = mgr.overview_last_tick.unwrap();
        mgr.tick(t0 + Duration::from_millis(80));
        let e_open = mgr.overview_eased();
        assert!(e_open > 0.35 && e_open < 0.60, "e_open={e_open}");

        // Complete open -> settles cleanly to 1.0 with zero active animations.
        mgr.tick(t0 + ALL_WORKSPACES_OPEN_DURATION + Duration::from_millis(20));
        assert!((mgr.overview_eased() - 1.0).abs() < 1e-4);
        assert!(!mgr.is_overview_animating());
        assert!(!mgr.is_animating());
        assert_eq!(mgr.live_count(), 0);

        // Close AllWorkspaces -> smooth spring retraction to 0.0.
        mgr.set_overview_state(OverviewMode::Closed);
        assert!(mgr.is_overview_animating());
        let t1 = mgr.overview_last_tick.unwrap();
        mgr.tick(t1 + Duration::from_millis(60));
        let e_close = mgr.overview_eased();
        assert!(e_close > 0.45 && e_close < 0.80, "e_close={e_close}");
        mgr.tick(t1 + ALL_WORKSPACES_CLOSE_DURATION + Duration::from_millis(20));
        assert!(mgr.overview_eased().abs() < 1e-4);
        assert!(!mgr.is_overview_animating());
        assert!(!mgr.is_animating());
        assert_eq!(mgr.live_count(), 0);

        // Mid-flight reversal preserves C^1 position & velocity (zero teleport).
        mgr.set_overview_state(OverviewMode::AllWorkspaces);
        let t2 = mgr.overview_last_tick.unwrap();
        mgr.tick(t2 + Duration::from_millis(80));
        let p_mid = mgr.overview_eased();
        mgr.set_overview_state(OverviewMode::Closed);
        assert!(
            (mgr.overview_eased() - p_mid).abs() < 1e-5,
            "reversal jumped from {p_mid} to {}",
            mgr.overview_eased()
        );
        let t_rev = mgr.overview_last_tick.unwrap();
        mgr.tick(t_rev + ALL_WORKSPACES_CLOSE_DURATION + Duration::from_millis(60));
        assert!(mgr.overview_eased().abs() < 1e-4);
        assert_eq!(mgr.live_count(), 0);

        // First-frame clock alignment resets start timestamp when Frame 0 CPU upload took time.
        mgr.set_overview_state(OverviewMode::AllWorkspaces);
        let t3 = mgr.overview_last_tick.unwrap();
        let ready_at = t3 + Duration::from_millis(30);
        mgr.mark_overview_first_frame_ready(ready_at);
        mgr.tick(ready_at + Duration::from_millis(80));
        let p_aligned = mgr.overview_eased();
        assert!(
            p_aligned > 0.35 && p_aligned < 0.60,
            "aligned 80ms step={p_aligned}"
        );
        mgr.tick(ready_at + ALL_WORKSPACES_OPEN_DURATION + Duration::from_millis(20));
        assert!((mgr.overview_eased() - 1.0).abs() < 1e-4);
        assert_eq!(mgr.live_count(), 0);
    }

    #[test]
    fn ios_launcher_open_and_close_morphs_interpolate_and_cleanup() {
        let mut mgr = AnimationManager::new(true);
        let icon = RectI32::new(180, 220, 54, 54);
        let win_rect = RectI32::new(400, 100, 1120, 780);

        mgr.start_window(201, WindowAnimKind::LauncherOpen { from: icon }, None);
        assert!(mgr.is_window_launcher_opening(201));
        let anim = mgr.get_window(201).unwrap();
        assert_eq!(anim.duration, LAUNCHER_OPEN_DURATION);

        let m0 = anim.launcher_morph_sample(anim.started, win_rect).unwrap();
        assert!((m0.rect_f.0 - 180.0).abs() < 1e-3 && (m0.rect_f.2 - 54.0).abs() < 1e-3);
        assert!(m0.open_progress.abs() < 1e-4 && m0.alpha.abs() < 1e-4);

        let m_fade = anim
            .launcher_morph_sample(anim.started + Duration::from_millis(LAUNCHER_OPEN_FADE_MS), win_rect)
            .unwrap();
        assert!((m_fade.alpha - 1.0).abs() < 1e-4, "icon->window crossfade must settle rapidly");

        let m_mid = anim
            .launcher_morph_sample(anim.started + Duration::from_millis(120), win_rect)
            .unwrap();
        assert!(m_mid.rect_f.2 > 54.0 && m_mid.rect_f.2 < 1120.0);
        assert!(m_mid.open_progress > 0.3 && m_mid.open_progress < 1.0);

        let m_end = anim
            .launcher_morph_sample(anim.started + LAUNCHER_OPEN_DURATION, win_rect)
            .unwrap();
        assert!((m_end.rect_f.0 - 400.0).abs() < 1e-2 && (m_end.rect_f.2 - 1120.0).abs() < 1e-2);
        assert!((m_end.open_progress - 1.0).abs() < 1e-4 && (m_end.alpha - 1.0).abs() < 1e-4);

        let close_start = anim.started + LAUNCHER_OPEN_DURATION + Duration::from_millis(10);
        let done_open = mgr.tick(close_start);
        assert_eq!(done_open, vec![(201, WindowAnimKind::LauncherOpen { from: icon })]);
        assert_eq!(mgr.live_count(), 0);

        // Close takes priority over hyprland_tiling and stays crisp until 68% before dissolving.
        mgr.start_closing_window_with_target(
            202,
            win_rect,
            "DP-2".into(),
            0,
            false,
            true,
            Some(icon),
        );
        let cw = mgr.closing_windows().find(|c| c.id == 202).unwrap();
        assert_eq!(cw.duration, LAUNCHER_CLOSE_DURATION);
        assert!(!cw.hyprland_tiling);
        assert_eq!(cw.launcher_target, Some(icon));

        let c0 = cw.launcher_morph_sample_rel(cw.started, win_rect, icon).unwrap();
        assert!((c0.rect_f.2 - 1120.0).abs() < 1e-2 && (c0.alpha - 1.0).abs() < 1e-4);
        assert!((c0.open_progress - 1.0).abs() < 1e-4);

        let c_mid = cw
            .launcher_morph_sample_rel(cw.started + Duration::from_millis(160), win_rect, icon)
            .unwrap();
        assert!(c_mid.rect_f.2 < 1120.0 && c_mid.rect_f.2 > 54.0);
        assert!((c_mid.alpha - 1.0).abs() < 1e-4, "closing card stays solid at 50%");

        let c_late = cw
            .launcher_morph_sample_rel(cw.started + Duration::from_millis(270), win_rect, icon)
            .unwrap();
        assert!(c_late.alpha > 0.0 && c_late.alpha < 1.0, "dissolving in final 32%");

        let c_end = cw
            .launcher_morph_sample_rel(cw.started + LAUNCHER_CLOSE_DURATION, win_rect, icon)
            .unwrap();
        assert!((c_end.rect_f.0 - 180.0).abs() < 1e-2 && (c_end.rect_f.2 - 54.0).abs() < 1e-2);
        assert!(c_end.alpha.abs() < 1e-4 && c_end.open_progress.abs() < 1e-4);

        let after_close = cw.started + LAUNCHER_CLOSE_DURATION + Duration::from_millis(5);
        mgr.tick(after_close);
        assert_eq!(mgr.live_count(), 0);
        assert!(!mgr.is_animating());
    }
}
