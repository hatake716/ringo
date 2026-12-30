//! Desktop Widgets (`Layer::Bottom`, namespace `"ringo-desktop-widgets"`, `exclusive_zone = -1`)
//! faithfully matching `desktop/ringo/extensions/ringo-desktop/lib/desktop-widgets.js`,
//! `lib/widget-glass.js`, `stylesheet-widgets.css`, and `hotpath-core/src/widgets_stocks.rs`.
//!
//! All desktop widget kinds are implemented:
//! - `clock` (analog dial + medium digital side-by-side)
//! - `world-clock` (true IANA TZif DST offsets & localized Japanese cities)
//! - `calendar` (Sunday-first white/dark grid, midnight refresh, `#be2540` today circle)
//! - `weather` (Open-Meteo async fetch + 15-min refresh + leak-free channel handling)
//! - `reminders` (interactive JSON checklist with toggle, add & delete)
//! - `photos` (30-second slideshow from configured `photos-directory`)
//! - `battery` (live UPower devices + desktop AC fallback)
//! - `stocks` (real-time indices, FX & crypto via shared Yahoo Finance poller + sparkline)
//! - `ai-quota` (real-time AI agent remaining quota & reset countdowns via `ai_quota`)
//! - `app-launcher` (iPhone-style resizable icon grid launcher)
//! - `memory-graph` (real-time AI shared memory knowledge graph via `memory_graph_widget`)
//! - `screen-time` (real-time focus-based per-app usage donut, 24h stacked bar & live bars via `screen_time_widget`)
//! - `ipod` (Classic iPod media player & Click Wheel synced with Ringo Music via `ipod_music_widget`)

use chrono::{Datelike, Local, Timelike, Utc, Weekday};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use ringo_common::weather::{open_meteo_forecast_url, WeatherLocation};
use ringo_ipc::MonitorSnapshot;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

static DESKTOP_OCCLUDED: AtomicBool = AtomicBool::new(false);

pub fn set_desktop_occluded(occluded: bool) {
    DESKTOP_OCCLUDED.store(occluded, Ordering::Relaxed);
}

pub fn is_desktop_occluded() -> bool {
    DESKTOP_OCCLUDED.load(Ordering::Relaxed)
}

use crate::app_launcher_widget::{LAUNCHER_MIN_H, LAUNCHER_MIN_W};
use crate::desktop::{DesktopManager, GpuRubberbandOverlay};
use crate::glass::{make_widget_glass_backdrop, GlassBackdropCache, GlassBackdropWidget};
use crate::ipc_client::IpcClient;
use crate::memory_graph_widget::{MEMORY_GRAPH_MIN_H, MEMORY_GRAPH_MIN_W};
use crate::panel::{LEFT_BAR_WIDTH, PANEL_HEIGHT};
use crate::pixel_widgets::{self, WidgetRenderStyle};
use crate::sysinfo;

pub(crate) const GAP: f64 = 16.0;
pub(crate) const SMALL_W: f64 = 168.0;
pub(crate) const MEDIUM_W: f64 = 352.0;
pub(crate) const CARD_H: f64 = 168.0;
pub(crate) const LARGE_H: f64 = CARD_H * 2.0 + GAP;
pub(crate) const CARD_RADIUS: f64 = 24.0;
pub(crate) const DOCK_RESERVE_FIXED: f64 = 69.0;
pub(crate) const CELL_STRIDE: f64 = SMALL_W + GAP;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetItem {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default = "default_size")]
    pub size: String,
    #[serde(default)]
    pub monitor: usize,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
}

fn default_size() -> String {
    "small".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderEntry {
    pub text: String,
    pub done: bool,
}

pub(crate) const WIDGET_RESIZE_SPRING_OMEGA: f32 = 20.0;
pub(crate) const WIDGET_DRAG_RESIZE_OMEGA: f32 = 38.0;
pub(crate) const WIDGET_GUIDE_SPRING_OMEGA: f32 = 26.0;
const RECT_SPRING_POS_EPS: f64 = 0.25;
const RECT_SPRING_VEL_EPS: f64 = 0.6;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RectSpring {
    pub cur_x: f64,
    pub cur_y: f64,
    pub cur_w: f64,
    pub cur_h: f64,
    pub vel_x: f64,
    pub vel_y: f64,
    pub vel_w: f64,
    pub vel_h: f64,
    pub target_x: f64,
    pub target_y: f64,
    pub target_w: f64,
    pub target_h: f64,
    pub omega: f32,
    pub active: bool,
}

impl RectSpring {
    pub fn new_settled(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            cur_x: x,
            cur_y: y,
            cur_w: w,
            cur_h: h,
            vel_x: 0.0,
            vel_y: 0.0,
            vel_w: 0.0,
            vel_h: 0.0,
            target_x: x,
            target_y: y,
            target_w: w,
            target_h: h,
            omega: WIDGET_RESIZE_SPRING_OMEGA,
            active: false,
        }
    }

    pub fn current_rect(&self) -> (f64, f64, f64, f64) {
        (self.cur_x, self.cur_y, self.cur_w, self.cur_h)
    }

    pub fn target_rect(&self) -> (f64, f64, f64, f64) {
        (self.target_x, self.target_y, self.target_w, self.target_h)
    }

    pub fn is_settled_at(&self, x: f64, y: f64, w: f64, h: f64) -> bool {
        (self.cur_x - x).abs() <= RECT_SPRING_POS_EPS
            && (self.cur_y - y).abs() <= RECT_SPRING_POS_EPS
            && (self.cur_w - w).abs() <= RECT_SPRING_POS_EPS
            && (self.cur_h - h).abs() <= RECT_SPRING_POS_EPS
            && self.vel_x.abs() <= RECT_SPRING_VEL_EPS
            && self.vel_y.abs() <= RECT_SPRING_VEL_EPS
            && self.vel_w.abs() <= RECT_SPRING_VEL_EPS
            && self.vel_h.abs() <= RECT_SPRING_VEL_EPS
    }

    pub fn set_target(&mut self, x: f64, y: f64, w: f64, h: f64, omega: f32) -> bool {
        self.target_x = x;
        self.target_y = y;
        self.target_w = w;
        self.target_h = h;
        self.omega = omega;
        if self.is_settled_at(x, y, w, h) {
            self.snap_to(x, y, w, h);
            false
        } else {
            self.active = true;
            true
        }
    }

    pub fn snap_to(&mut self, x: f64, y: f64, w: f64, h: f64) {
        self.cur_x = x;
        self.cur_y = y;
        self.cur_w = w;
        self.cur_h = h;
        self.target_x = x;
        self.target_y = y;
        self.target_w = w;
        self.target_h = h;
        self.vel_x = 0.0;
        self.vel_y = 0.0;
        self.vel_w = 0.0;
        self.vel_h = 0.0;
        self.active = false;
    }

    pub fn step(&mut self, dt_s: f64) -> bool {
        let dt32 = dt_s as f32;
        let (nx, vx) = ringo_ipc::motion::step_critically_damped_spring(
            self.cur_x as f32,
            self.vel_x as f32,
            self.target_x as f32,
            self.omega,
            dt32,
        );
        let (ny, vy) = ringo_ipc::motion::step_critically_damped_spring(
            self.cur_y as f32,
            self.vel_y as f32,
            self.target_y as f32,
            self.omega,
            dt32,
        );
        let (nw, vw) = ringo_ipc::motion::step_critically_damped_spring(
            self.cur_w as f32,
            self.vel_w as f32,
            self.target_w as f32,
            self.omega,
            dt32,
        );
        let (nh, vh) = ringo_ipc::motion::step_critically_damped_spring(
            self.cur_h as f32,
            self.vel_h as f32,
            self.target_h as f32,
            self.omega,
            dt32,
        );
        self.cur_x = f64::from(nx);
        self.vel_x = f64::from(vx);
        self.cur_y = f64::from(ny);
        self.vel_y = f64::from(vy);
        self.cur_w = f64::from(nw).max(1.0);
        self.vel_w = f64::from(vw);
        self.cur_h = f64::from(nh).max(1.0);
        self.vel_h = f64::from(vh);

        if self.is_settled_at(self.target_x, self.target_y, self.target_w, self.target_h) {
            self.snap_to(self.target_x, self.target_y, self.target_w, self.target_h);
            false
        } else {
            self.active = true;
            true
        }
    }
}

pub(crate) fn is_freely_resizable_widget(kind: &str) -> bool {
    matches!(kind, "app-launcher" | "memory-graph")
}

pub(crate) fn card_can_reuse_in_place(
    card_id: &str,
    card_kind: &str,
    card_size: &str,
    card_width: f64,
    card_height: f64,
    is_resizable: bool,
    item: &WidgetItem,
    next_w: f64,
    next_h: f64,
) -> bool {
    card_id == item.id
        && card_kind == item.kind
        && (is_resizable
            || (card_size == item.size
                && (card_width - next_w).abs() < 0.5
                && (card_height - next_h).abs() < 0.5))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn card_matches_for_reconcile(
    card_id: &str,
    card_kind: &str,
    card_size: &str,
    card_width: f64,
    card_height: f64,
    is_resizable: bool,
    item: &WidgetItem,
    next_w: f64,
    next_h: f64,
    pixel_art_changed: bool,
    zones_changed: bool,
    stocks_changed: bool,
    weather_changed: bool,
    photos_changed: bool,
    icons_changed: bool,
) -> bool {
    if pixel_art_changed {
        return false;
    }
    if !card_can_reuse_in_place(
        card_id,
        card_kind,
        card_size,
        card_width,
        card_height,
        is_resizable,
        item,
        next_w,
        next_h,
    ) {
        return false;
    }
    match card_kind {
        "world-clock" => !zones_changed,
        "stocks" => !stocks_changed,
        "weather" => !weather_changed,
        "photos" => !photos_changed,
        "app-launcher" => !icons_changed,
        _ => true,
    }
}

struct PlacedWidgetCard {
    id: String,
    kind: String,
    size: String,
    frame: gtk::Overlay,
    card_box: gtk::Box,
    backdrop: GlassBackdropWidget,
    pos: Rc<Cell<(f64, f64)>>,
    width: f64,
    height: f64,
    applied_w: i32,
    applied_h: i32,
    spring: RectSpring,
    was_animating: bool,
    launcher: Option<crate::app_launcher_widget::AppLauncherHandle>,
    memory_graph: Option<crate::memory_graph_widget::MemoryGraphHandle>,
}

#[derive(Default)]
pub(crate) struct DragGuideState {
    snap_rect: Option<(f64, f64, f64, f64)>,
    guide_spring: Option<RectSpring>,
    size_badge: Option<(f64, f64, f64, f64, String)>,
    size_badge_label: Option<String>,
    v_lines: Vec<f64>,
    h_lines: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl ResizeEdge {
    pub const ALL: [Self; 8] = [
        Self::N,
        Self::S,
        Self::E,
        Self::W,
        Self::NE,
        Self::NW,
        Self::SE,
        Self::SW,
    ];

    pub fn cursor_name(self) -> &'static str {
        match self {
            Self::N => "n-resize",
            Self::S => "s-resize",
            Self::E => "e-resize",
            Self::W => "w-resize",
            Self::NE => "ne-resize",
            Self::NW => "nw-resize",
            Self::SE => "se-resize",
            Self::SW => "sw-resize",
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Self::N => "resize-n",
            Self::S => "resize-s",
            Self::E => "resize-e",
            Self::W => "resize-w",
            Self::NE => "resize-ne",
            Self::NW => "resize-nw",
            Self::SE => "resize-se",
            Self::SW => "resize-sw",
        }
    }

    pub fn from_widget(w: &gtk::Widget) -> Option<Self> {
        Self::ALL.into_iter().find(|e| w.has_css_class(e.css_class()))
    }

    pub const fn moves_left(self) -> bool {
        matches!(self, Self::W | Self::NW | Self::SW)
    }

    pub const fn moves_right(self) -> bool {
        matches!(self, Self::E | Self::NE | Self::SE)
    }

    pub const fn moves_top(self) -> bool {
        matches!(self, Self::N | Self::NE | Self::NW)
    }

    pub const fn moves_bottom(self) -> bool {
        matches!(self, Self::S | Self::SE | Self::SW)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WidgetDragMode {
    Move,
    Resize(ResizeEdge),
}

struct ActiveWidgetDrag {
    mode: WidgetDragMode,
    item: WidgetItem,
    frame: gtk::Overlay,
    card_box: gtk::Box,
    backdrop: GlassBackdropWidget,
    pos: Rc<Cell<(f64, f64)>>,
    orig_px: f64,
    orig_py: f64,
    orig_w: f64,
    orig_h: f64,
    sibling_rects: Vec<(f64, f64, f64, f64)>,
    launcher: Option<crate::app_launcher_widget::AppLauncherHandle>,
    memory_graph: Option<crate::memory_graph_widget::MemoryGraphHandle>,
    active: bool,
}

struct GuideOverlayInner {
    guide_state: Rc<RefCell<DragGuideState>>,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    accent_fn: Box<dyn Fn() -> [f64; 3]>,
}

mod guide_imp {
    use super::*;

    #[derive(Default)]
    pub struct GpuWidgetGuideOverlayPriv {
        pub(super) inner: RefCell<Option<GuideOverlayInner>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuWidgetGuideOverlayPriv {
        const NAME: &'static str = "RingoGpuWidgetGuideOverlay";
        type Type = super::GpuWidgetGuideOverlay;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuWidgetGuideOverlayPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl WidgetImpl for GpuWidgetGuideOverlayPriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            self.snapshot_for_dims(snapshot, obj.width(), obj.height());
        }
    }

    impl GpuWidgetGuideOverlayPriv {
        pub(super) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
            if wi <= 0 || hi <= 0 {
                return;
            }
            let Ok(inner_guard) = self.inner.try_borrow() else {
                return;
            };
            let Some(ref inner) = *inner_guard else {
                return;
            };
            let Ok(st) = inner.guide_state.try_borrow() else {
                return;
            };
            if st.snap_rect.is_none() && st.v_lines.is_empty() && st.h_lines.is_empty() {
                return;
            }
            let [r, g, b] = (inner.accent_fn)();
            let (rf, gf, bf) = (r as f32, g as f32, b as f32);

            if let Some((sx, sy, sw, sh)) = st.snap_rect {
                let cur_rs = inner.render_style.get();
                if cur_rs.pixel_art {
                    pixel_widgets::snapshot_pixel_snap_rect(
                        snapshot,
                        sx,
                        sy,
                        sw,
                        sh,
                        cur_rs.accent_rgb,
                    );
                } else {
                    let snap_rect = gtk::graphene::Rect::new(
                        (sx + 1.0) as f32,
                        (sy + 1.0) as f32,
                        (sw - 2.0).max(1.0) as f32,
                        (sh - 2.0).max(1.0) as f32,
                    );
                    let rr = gtk::gsk::RoundedRect::from_rect(snap_rect, CARD_RADIUS as f32);
                    let fill = gdk::RGBA::new(rf, gf, bf, 0.14);
                    let stroke = gdk::RGBA::new(rf, gf, bf, 0.85);
                    snapshot.push_rounded_clip(&rr);
                    snapshot.append_color(&fill, &snap_rect);
                    snapshot.pop();
                    snapshot.append_border(&rr, &[2.0; 4], &[stroke; 4]);
                }
            }

            if let Some((bx, by, bw, bh, ref label)) = st.size_badge {
                let layout = self.obj().create_pango_layout(Some(label));
                let mut fd = pango::FontDescription::new();
                fd.set_family("Sans");
                fd.set_weight(pango::Weight::Bold);
                fd.set_absolute_size(12.0 * f64::from(pango::SCALE));
                layout.set_font_description(Some(&fd));
                let (lw, lh) = layout.pixel_size();
                let pw = (lw as f32) + 20.0;
                let ph = 26.0_f32;
                let px = ((bx + bw) as f32 - pw - 12.0).max(bx as f32 + 10.0);
                let py = ((by + bh) as f32 - ph - 12.0).max(by as f32 + 10.0);
                let pill_rect = gtk::graphene::Rect::new(px, py, pw, ph);
                let rr = gtk::gsk::RoundedRect::from_rect(pill_rect, 13.0);
                snapshot.push_rounded_clip(&rr);
                snapshot.append_color(&gdk::RGBA::new(0.08, 0.09, 0.12, 0.78), &pill_rect);
                snapshot.pop();
                let border = gdk::RGBA::new(rf, gf, bf, 0.90);
                snapshot.append_border(&rr, &[1.2; 4], &[border; 4]);
                snapshot.save();
                snapshot.translate(&gtk::graphene::Point::new(
                    px + 10.0,
                    py + (ph - lh as f32) * 0.5,
                ));
                snapshot.append_layout(&layout, &gdk::RGBA::new(1.0, 1.0, 1.0, 0.96));
                snapshot.restore();
            }

            if !st.v_lines.is_empty() || !st.h_lines.is_empty() {
                let line_rgba = gdk::RGBA::new(rf, gf, bf, 0.55);
                for &vx in &st.v_lines {
                    snapshot.append_color(
                        &line_rgba,
                        &gtk::graphene::Rect::new(vx as f32, 0.0, 1.0, hi as f32),
                    );
                }
                for &hy in &st.h_lines {
                    snapshot.append_color(
                        &line_rgba,
                        &gtk::graphene::Rect::new(0.0, hy as f32, wi as f32, 1.0),
                    );
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct GpuWidgetGuideOverlay(ObjectSubclass<guide_imp::GpuWidgetGuideOverlayPriv>)
        @extends gtk::Widget;
}

impl GpuWidgetGuideOverlay {
    pub(crate) fn new<F>(
        guide_state: Rc<RefCell<DragGuideState>>,
        render_style: Rc<Cell<WidgetRenderStyle>>,
        accent_fn: F,
    ) -> Self
    where
        F: Fn() -> [f64; 3] + 'static,
    {
        let w: Self = glib::Object::new();
        *w.imp().inner.borrow_mut() = Some(GuideOverlayInner {
            guide_state,
            render_style,
            accent_fn: Box::new(accent_fn),
        });
        w
    }

    pub(crate) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
        self.imp().snapshot_for_dims(snapshot, wi, hi);
    }

    pub(crate) fn new_for_smoke_test(pixel_art: bool) -> Self {
        let rs = WidgetRenderStyle {
            pixel_art,
            ..WidgetRenderStyle::default()
        };
        let gs = DragGuideState {
            snap_rect: Some((120.0, 140.0, 352.0, 168.0)),
            guide_spring: None,
            size_badge: Some((120.0, 140.0, 352.0, 168.0, "352×168".to_string())),
            size_badge_label: Some("352×168".to_string()),
            v_lines: vec![120.0, 472.0],
            h_lines: vec![140.0, 308.0],
        };
        Self::new(
            Rc::new(RefCell::new(gs)),
            Rc::new(Cell::new(rs)),
            || [0.21, 0.52, 0.89],
        )
    }
}

mod grip_imp {
    use super::*;

    pub struct GpuResizeGripWidgetPriv {
        pub(super) corner: Cell<ResizeEdge>,
        pub(super) render_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
    }

    impl Default for GpuResizeGripWidgetPriv {
        fn default() -> Self {
            Self {
                corner: Cell::new(ResizeEdge::SE),
                render_style: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuResizeGripWidgetPriv {
        const NAME: &'static str = "RingoGpuResizeGripWidget";
        type Type = super::GpuResizeGripWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuResizeGripWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.add_css_class("ringo-widget-resize-handle");
            obj.add_css_class("ringo-widget-resize-corner");
        }
    }

    impl WidgetImpl for GpuResizeGripWidgetPriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let sz = if self.corner.get() == ResizeEdge::SE { 20 } else { 14 };
            (sz, sz, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let wi = obj.width();
            let hi = obj.height();
            if wi <= 0 || hi <= 0 {
                return;
            }
            let Some(st) = self.render_style.borrow().as_ref().map(|r| r.get()) else {
                return;
            };
            let corner = self.corner.get();
            let resizing = obj.parent().is_some_and(|p| p.has_css_class("resizing"));
            let wf = wi as f32;
            let hf = hi as f32;

            if corner == ResizeEdge::SE {
                if st.pixel_art {
                    let pal = pixel_widgets::macos9_palette(st);
                    let bx = (wf - 20.0).max(0.0);
                    let by = (hf - 20.0).max(0.0);
                    let ink = pixel_widgets::rgba_u8(pal.ink, 0.90);
                    let fill = pixel_widgets::rgba_u8(pal.chrome_bg, 0.96);
                    let hi = pixel_widgets::rgba_u8(pal.chrome_hi, 0.94);
                    let sh = pixel_widgets::rgba_u8(
                        if resizing { pal.accent } else { pal.chrome_dark },
                        0.95,
                    );
                    let ridge = pixel_widgets::rgba_u8(
                        if resizing { pal.accent } else { pal.ink },
                        if resizing { 0.98 } else { 0.72 },
                    );
                    // Mac OS 9 Classic Window Grow Box (14x14 docked inside bottom-right card corner)
                    snapshot.append_color(&fill, &gtk::graphene::Rect::new(bx, by, 14.0, 14.0));
                    snapshot.append_color(&ink, &gtk::graphene::Rect::new(bx, by, 14.0, 1.0));
                    snapshot.append_color(&ink, &gtk::graphene::Rect::new(bx, by + 1.0, 1.0, 13.0));
                    snapshot.append_color(&hi, &gtk::graphene::Rect::new(bx + 1.0, by + 1.0, 12.0, 1.0));
                    snapshot.append_color(&hi, &gtk::graphene::Rect::new(bx + 1.0, by + 2.0, 1.0, 11.0));
                    // Overlapping Mac OS 9 Grow Box squares
                    snapshot.append_color(&sh, &gtk::graphene::Rect::new(bx + 3.0, by + 3.0, 6.0, 1.0));
                    snapshot.append_color(&sh, &gtk::graphene::Rect::new(bx + 3.0, by + 4.0, 1.0, 5.0));
                    snapshot.append_color(&hi, &gtk::graphene::Rect::new(bx + 4.0, by + 4.0, 4.0, 1.0));
                    snapshot.append_color(&ridge, &gtk::graphene::Rect::new(bx + 5.0, by + 5.0, 7.0, 7.0));
                    snapshot.append_color(&fill, &gtk::graphene::Rect::new(bx + 6.0, by + 6.0, 5.0, 5.0));
                    snapshot.append_color(&hi, &gtk::graphene::Rect::new(bx + 6.0, by + 6.0, 4.0, 1.0));
                    snapshot.append_color(&hi, &gtk::graphene::Rect::new(bx + 6.0, by + 7.0, 1.0, 3.0));
                    snapshot.append_color(&sh, &gtk::graphene::Rect::new(bx + 7.0, by + 10.0, 4.0, 1.0));
                    snapshot.append_color(&sh, &gtk::graphene::Rect::new(bx + 10.0, by + 7.0, 1.0, 3.0));
                } else {
                    let rgba = if resizing {
                        let [_, _, accent, _, _] =
                            ringo_common::color::icons8_accent_palette(st.accent_rgb);
                        pixel_widgets::rgba_u8(accent, 0.92)
                    } else if st.mode == ringo_ipc::AppearanceMode::Light {
                        gdk::RGBA::new(0.12, 0.14, 0.18, 0.36)
                    } else {
                        gdk::RGBA::new(1.0, 1.0, 1.0, 0.42)
                    };
                    let pb = gtk::gsk::PathBuilder::new();
                    pb.move_to(wf - 11.0, hf - 5.0);
                    pb.line_to(wf - 5.0, hf - 11.0);
                    pb.move_to(wf - 7.0, hf - 5.0);
                    pb.line_to(wf - 5.0, hf - 7.0);
                    let stroke = gtk::gsk::Stroke::new(if resizing { 2.0 } else { 1.5 });
                    stroke.set_line_cap(gtk::gsk::LineCap::Round);
                    snapshot.append_stroke(&pb.to_path(), &stroke, &rgba);
                }
            } else if st.pixel_art {
                let pal = pixel_widgets::macos9_palette(st);
                let c = pixel_widgets::rgba_u8(
                    if resizing { pal.accent } else { pal.chrome_dark },
                    if resizing { 0.92 } else { 0.60 },
                );
                let hi = pixel_widgets::rgba_u8(pal.chrome_hi, 0.85);
                let (px, py) = match corner {
                    ResizeEdge::NW => (5.0_f32, 5.0_f32),
                    ResizeEdge::NE => ((wf - 11.0).max(0.0), 5.0_f32),
                    ResizeEdge::SW => (5.0_f32, (hf - 11.0).max(0.0)),
                    _ => (0.0, 0.0),
                };
                snapshot.append_color(&c, &gtk::graphene::Rect::new(px, py, 4.0, 4.0));
                snapshot.append_color(&hi, &gtk::graphene::Rect::new(px + 1.0, py + 1.0, 2.0, 2.0));
            } else {
                let rgba = if resizing {
                    let [_, _, accent, _, _] =
                        ringo_common::color::icons8_accent_palette(st.accent_rgb);
                    pixel_widgets::rgba_u8(accent, 0.85)
                } else if st.mode == ringo_ipc::AppearanceMode::Light {
                    gdk::RGBA::new(0.12, 0.14, 0.18, 0.22)
                } else {
                    gdk::RGBA::new(1.0, 1.0, 1.0, 0.26)
                };
                let pb = gtk::gsk::PathBuilder::new();
                match corner {
                    ResizeEdge::NW => {
                        pb.move_to(5.0, 9.5);
                        pb.line_to(9.5, 5.0);
                    }
                    ResizeEdge::NE => {
                        pb.move_to(wf - 9.5, 5.0);
                        pb.line_to(wf - 5.0, 9.5);
                    }
                    ResizeEdge::SW => {
                        pb.move_to(5.0, hf - 9.5);
                        pb.line_to(9.5, hf - 5.0);
                    }
                    _ => {}
                }
                let stroke = gtk::gsk::Stroke::new(if resizing { 1.8 } else { 1.4 });
                stroke.set_line_cap(gtk::gsk::LineCap::Round);
                snapshot.append_stroke(&pb.to_path(), &stroke, &rgba);
            }
        }
    }
}

glib::wrapper! {
    pub struct GpuResizeGripWidget(ObjectSubclass<grip_imp::GpuResizeGripWidgetPriv>)
        @extends gtk::Widget;
}

impl GpuResizeGripWidget {
    pub(crate) fn new(corner: ResizeEdge, render_style: Rc<Cell<WidgetRenderStyle>>) -> Self {
        let w: Self = glib::Object::new();
        w.imp().corner.set(corner);
        *w.imp().render_style.borrow_mut() = Some(render_style);
        let sz = if corner == ResizeEdge::SE { 20 } else { 14 };
        w.add_css_class(corner.css_class());
        w.set_size_request(sz, sz);
        w.set_halign(if corner.moves_left() {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
        w.set_valign(if corner.moves_top() {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
        w.set_cursor_from_name(Some(corner.cursor_name()));
        w.set_tooltip_text(Some("ドラッグして枠の大きさを変更（Shift でグリッド吸着）"));
        w
    }
}

pub struct WidgetsWindow {
    pub monitor_name: String,
    pub monitor_index: usize,
    pub window: gtk::ApplicationWindow,
    canvas: gtk::Fixed,
    cards: Rc<RefCell<Vec<PlacedWidgetCard>>>,
    desktop: DesktopManager,
    ipc: IpcClient,
    mon_origin: Rc<Cell<(i32, i32)>>,
    mon_dims: Rc<Cell<(f64, f64)>>,
    dims: Rc<Cell<(i32, i32, bool)>>,
    last_zones: Vec<String>,
    last_stock_symbols: Vec<String>,
    last_weather_location: WeatherLocation,
    last_photos_dir: PathBuf,
    subdued: bool,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    last_pixel_art: bool,
    last_icon_gen: u64,
    guide_state: Rc<RefCell<DragGuideState>>,
    guide_area: GpuWidgetGuideOverlay,
    drag_state: Rc<RefCell<Option<ActiveWidgetDrag>>>,
    anim_tick_active: Rc<Cell<bool>>,
    last_tick_us: Rc<Cell<Option<i64>>>,
}

pub(crate) fn load_favorite_apps() -> Vec<String> {
    if let Some(raw) = dconf_read_str("/org/gnome/shell/favorite-apps") {
        if let Some(inner) = raw.trim().strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            return inner
                .split(',')
                .map(unquote_gvariant)
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    Vec::new()
}

fn dconf_read_str(path: &str) -> Option<String> {
    let out = Command::new("dconf").args(["read", path]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn unquote_gvariant(raw: &str) -> String {
    let t = raw.trim();
    if let Some(inner) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.replace("\\'", "'").replace("\\\\", "\\");
    }
    if let Some(inner) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    t.to_string()
}

fn find_non_overlapping_normalized(
    existing: &[WidgetItem],
    item: &WidgetItem,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> Option<(f64, f64)> {
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let existing_rects: Vec<(f64, f64, f64, f64)> = existing
        .iter()
        .map(|w| compute_widget_geometry(w, mon_w, mon_h, dock_fixed))
        .collect();
    let (card_w, card_h) = area.item_dims(item);
    let (col_span, _) = area.item_cell_span(item);
    let max_col = (area.grid_cols - col_span).max(0);
    for col in 0..=max_col {
        for row in 0..area.grid_rows {
            let px = area.left + col as f64 * CELL_STRIDE;
            let py = area.top + row as f64 * CELL_STRIDE;
            if px + card_w > area.left + area.usable_w + 1.0
                || py + card_h > area.top + area.usable_h + 1.0
            {
                continue;
            }
            let collides = existing_rects.iter().any(|&(ex, ey, ew, eh)| {
                px < ex + ew + 4.0
                    && px + card_w + 4.0 > ex
                    && py < ey + eh + 4.0
                    && py + card_h + 4.0 > ey
            });
            if !collides {
                return Some(area.pixel_to_normalized_for_dims(card_w, card_h, px, py));
            }
        }
    }
    None
}

/// Normalizes widget layouts across displays into a single shared layout (`monitor = 0`).
/// Legacy multi-monitor mirror duplicates are deduplicated in favor of the canonical monitor,
/// while unique widget kinds from secondary monitors are preserved without overlapping.
pub fn normalize_synced_widget_layout(items: Vec<WidgetItem>) -> Vec<WidgetItem> {
    if items.is_empty() {
        return items;
    }

    let mut seen_check = HashSet::with_capacity(items.len());
    if items
        .iter()
        .all(|w| w.monitor == 0 && !w.id.is_empty() && seen_check.insert(w.id.as_str()))
    {
        return items;
    }

    let canonical_monitor = if items.iter().any(|w| w.monitor == 0) {
        0
    } else {
        items.iter().map(|w| w.monitor).min().unwrap_or(0)
    };

    let mut out: Vec<WidgetItem> = Vec::with_capacity(items.len());
    let mut seen_ids: HashSet<String> = HashSet::with_capacity(items.len());
    let mut canonical_kinds: HashSet<String> = HashSet::new();

    for mut w in items
        .iter()
        .filter(|w| w.monitor == canonical_monitor)
        .cloned()
    {
        if !w.id.is_empty() && !seen_ids.insert(w.id.clone()) {
            continue;
        }
        w.monitor = 0;
        canonical_kinds.insert(w.kind.clone());
        out.push(w);
    }

    let mut extra_kind_source: HashMap<String, usize> = HashMap::new();
    for w in items.iter().filter(|w| w.monitor != canonical_monitor) {
        if !w.id.is_empty() && seen_ids.contains(&w.id) {
            continue;
        }
        if canonical_kinds.contains(&w.kind) {
            continue;
        }
        if let Some(&src_mon) = extra_kind_source.get(&w.kind) {
            if src_mon != w.monitor {
                continue;
            }
        } else {
            extra_kind_source.insert(w.kind.clone(), w.monitor);
        }

        let mut item = w.clone();
        let ref_w = 1920.0;
        let ref_h = 1080.0;
        let ref_dock = true;
        item.monitor = 0;

        let (px, py, cw, ch) = compute_widget_geometry(&item, ref_w, ref_h, ref_dock);
        let overlaps = out.iter().any(|ex_item| {
            let (ex, ey, ew, eh) = compute_widget_geometry(ex_item, ref_w, ref_h, ref_dock);
            px < ex + ew + 4.0 && px + cw + 4.0 > ex && py < ey + eh + 4.0 && py + ch + 4.0 > ey
        });
        if overlaps && item.size != "full" {
            if let Some((nx, ny)) =
                find_non_overlapping_normalized(&out, &item, ref_w, ref_h, ref_dock)
            {
                item.x = nx;
                item.y = ny;
            }
        }
        if !item.id.is_empty() {
            seen_ids.insert(item.id.clone());
        }
        out.push(item);
    }

    out
}

pub fn load_widget_layout_raw() -> Option<Vec<WidgetItem>> {
    let raw = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/layout")?;
    let json = unquote_gvariant(&raw);
    let items = serde_json::from_str::<Vec<WidgetItem>>(&json).ok()?;
    if items.is_empty() {
        None
    } else {
        Some(items)
    }
}

pub fn default_widget_layout() -> Vec<WidgetItem> {
    vec![
        WidgetItem {
            id: "world-clock-default".into(),
            kind: "world-clock".into(),
            size: "medium".into(),
            monitor: 0,
            x: 0.0,
            y: 0.0,
            width: None,
            height: None,
        },
        WidgetItem {
            id: "clock-default".into(),
            kind: "clock".into(),
            size: "small".into(),
            monitor: 0,
            x: 0.0,
            y: 0.23499361430395913,
            width: None,
            height: None,
        },
        WidgetItem {
            id: "calendar-default".into(),
            kind: "calendar".into(),
            size: "small".into(),
            monitor: 0,
            x: 0.0,
            y: 0.46998722860791825,
            width: None,
            height: None,
        },
        WidgetItem {
            id: "weather-default".into(),
            kind: "weather".into(),
            size: "small".into(),
            monitor: 0,
            x: 0.0,
            y: 0.7049808429118773,
            width: None,
            height: None,
        },
        WidgetItem {
            id: "app-launcher-default".into(),
            kind: "app-launcher".into(),
            size: "custom".into(),
            monitor: 0,
            x: 1.0,
            y: 0.0,
            width: Some(756.0),
            height: Some(368.0),
        },
    ]
}

pub fn load_widget_layout() -> Vec<WidgetItem> {
    if let Some(items) = load_widget_layout_raw() {
        return normalize_synced_widget_layout(items);
    }
    default_widget_layout()
}

pub fn load_widget_auto_align() -> bool {
    dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/auto-align")
        .map(|raw| raw.trim() == "true")
        .unwrap_or(true)
}

pub fn load_widget_style() -> String {
    dconf_read_str("/org/ringo/shell/extensions/desktop/widget-style")
        .map(|raw| ringo_common::widget_style::normalize(&unquote_gvariant(&raw)).to_string())
        .unwrap_or_else(|| ringo_common::widget_style::DEFAULT.to_string())
}

pub fn load_world_zones() -> Vec<String> {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/world-zones") {
        if let Some(inner) = raw.trim().strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let zones: Vec<String> = inner
                .split(',')
                .map(unquote_gvariant)
                .filter(|s| !s.is_empty())
                .collect();
            if !zones.is_empty() {
                return zones;
            }
        }
    }
    vec![
        "Asia/Tokyo".into(),
        "Europe/London".into(),
        "America/New_York".into(),
    ]
}

pub fn load_stock_symbols() -> Vec<String> {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/stock-symbols") {
        if let Some(inner) = raw.trim().strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let syms: Vec<String> = inner
                .split(',')
                .map(unquote_gvariant)
                .filter(|s| !s.is_empty())
                .collect();
            if !syms.is_empty() {
                return crate::market::sanitize_symbol_list(&syms);
            }
        }
    }
    crate::market::default_symbols()
}

pub fn load_photos_dir_raw() -> String {
    if let Some(raw) = dconf_read_str("/org/ringo/shell/extensions/desktop/widgets/photos-directory") {
        return unquote_gvariant(&raw).trim().to_string();
    }
    String::new()
}

pub fn resolve_photos_dir_str(raw: &str) -> PathBuf {
    let s = raw.trim();
    if !s.is_empty() {
        let p = PathBuf::from(s);
        if p.is_dir() {
            return p;
        }
    }
    glib::user_special_dir(glib::UserDirectory::Pictures)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Pictures")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn load_photos_dir() -> PathBuf {
    resolve_photos_dir_str(&load_photos_dir_raw())
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesktopWidgetsDconfSnapshot {
    pub raw_layout: Option<Vec<WidgetItem>>,
    pub layout: Vec<WidgetItem>,
    pub auto_align: bool,
    pub world_zones: Vec<String>,
    pub stock_symbols: Vec<String>,
    pub photos_dir: PathBuf,
    pub ai_agents: Option<Vec<String>>,
}

fn parse_gvariant_string_list(raw: &str) -> Vec<String> {
    let Some(inner) = raw.trim().strip_prefix('[').and_then(|v| v.strip_suffix(']')) else {
        return Vec::new();
    };
    inner
        .split(',')
        .map(unquote_gvariant)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Parses `dconf dump /org/ringo/shell/extensions/desktop/` into all desktop widget settings
/// without spawning multiple synchronous `dconf read` subprocesses on the GTK main thread.
pub fn parse_desktop_dconf_dump(raw: &str) -> DesktopWidgetsDconfSnapshot {
    let mut map: HashMap<String, String> = HashMap::new();
    let mut section = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = if sec == "/" {
                String::new()
            } else {
                sec.to_string()
            };
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let full_key = if section.is_empty() {
                k.trim().to_string()
            } else {
                format!("{}/{}", section, k.trim())
            };
            map.insert(full_key, v.trim().to_string());
        }
    }

    let raw_layout = map.get("widgets/layout").and_then(|v| {
        let json = unquote_gvariant(v);
        let items = serde_json::from_str::<Vec<WidgetItem>>(&json).ok()?;
        if items.is_empty() {
            None
        } else {
            Some(items)
        }
    });
    let layout = raw_layout
        .clone()
        .map(normalize_synced_widget_layout)
        .unwrap_or_else(default_widget_layout);
    let auto_align = map
        .get("widgets/auto-align")
        .map(|v| v.trim() == "true")
        .unwrap_or(true);
    let world_zones = map
        .get("widgets/world-zones")
        .map(|v| parse_gvariant_string_list(v))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            vec![
                "Asia/Tokyo".into(),
                "Europe/London".into(),
                "America/New_York".into(),
            ]
        });
    let stock_symbols = map
        .get("widgets/stock-symbols")
        .map(|v| parse_gvariant_string_list(v))
        .filter(|v| !v.is_empty())
        .map(|v| crate::market::sanitize_symbol_list(&v))
        .unwrap_or_else(crate::market::default_symbols);
    let photos_dir = map
        .get("widgets/photos-directory")
        .map(|v| resolve_photos_dir_str(&unquote_gvariant(v)))
        .unwrap_or_else(|| resolve_photos_dir_str(""));
    let ai_agents = map
        .get("widgets/ai-agents")
        .map(|v| parse_gvariant_string_list(v))
        .filter(|v| !v.is_empty());

    DesktopWidgetsDconfSnapshot {
        raw_layout,
        layout,
        auto_align,
        world_zones,
        stock_symbols,
        photos_dir,
        ai_agents,
    }
}

pub fn load_desktop_widgets_dconf_snapshot() -> DesktopWidgetsDconfSnapshot {
    let text = Command::new("dconf")
        .args(["dump", "/org/ringo/shell/extensions/desktop/"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default();
    parse_desktop_dconf_dump(&text)
}

fn reminders_path() -> PathBuf {
    glib::user_data_dir().join("ringo").join("reminders.json")
}

pub fn load_reminders() -> Vec<ReminderEntry> {
    let p = reminders_path();
    if let Ok(raw) = fs::read_to_string(&p) {
        if let Ok(list) = serde_json::from_str::<Vec<ReminderEntry>>(&raw) {
            return list;
        }
    }
    vec![
        ReminderEntry {
            text: "リマインダーを追加…".into(),
            done: false,
        },
    ]
}

thread_local! {
    static REMINDER_LISTENERS: RefCell<Vec<(glib::WeakRef<gtk::Box>, Rc<dyn Fn()>)>> =
        const { RefCell::new(Vec::new()) };
}

fn register_reminder_listener(list_ref: glib::WeakRef<gtk::Box>, cb: Rc<dyn Fn()>) {
    REMINDER_LISTENERS.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(w, _)| w.upgrade().is_some());
        list.push((list_ref, cb));
    });
}

fn notify_reminder_listeners() {
    let cbs: Vec<Rc<dyn Fn()>> = REMINDER_LISTENERS.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(w, _)| w.upgrade().is_some());
        list.iter().map(|(_, cb)| Rc::clone(cb)).collect()
    });
    if !cbs.is_empty() {
        glib::idle_add_local_once(move || {
            for cb in cbs {
                cb();
            }
        });
    }
}

pub fn save_reminders(items: &[ReminderEntry]) {
    let p = reminders_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(items) {
        if fs::write(p, json).is_ok() {
            notify_reminder_listeners();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WidgetWorkArea {
    pub area_x: f64,
    pub area_y: f64,
    pub area_w: f64,
    pub area_h: f64,
    pub left: f64,
    pub top: f64,
    pub usable_w: f64,
    pub usable_h: f64,
    pub grid_cols: i32,
    pub grid_rows: i32,
}

impl WidgetWorkArea {
    /// Computes the usable widget placement region and 184px grid dimensions for a monitor.
    pub fn compute(mon_w: f64, mon_h: f64, dock_fixed: bool) -> Self {
        let area_x = LEFT_BAR_WIDTH as f64;
        let area_y = PANEL_HEIGHT as f64;
        let dock_reserve = if dock_fixed { DOCK_RESERVE_FIXED } else { 0.0 };
        let area_w = (mon_w - area_x).max(320.0);
        let area_h = (mon_h - area_y - dock_reserve).max(200.0);
        let left = area_x + GAP;
        let top = area_y + GAP;
        let usable_w = (area_w - 2.0 * GAP).max(1.0);
        let usable_h = (area_h - 2.0 * GAP).max(1.0);
        let grid_cols = (((usable_w + GAP) / CELL_STRIDE).floor() as i32).max(1);
        let grid_rows = (((usable_h + GAP) / CELL_STRIDE).floor() as i32).max(1);
        Self {
            area_x,
            area_y,
            area_w,
            area_h,
            left,
            top,
            usable_w,
            usable_h,
            grid_cols,
            grid_rows,
        }
    }

    pub fn card_dims(&self, size: &str) -> (f64, f64) {
        match size {
            "medium" => (MEDIUM_W.min(self.usable_w).max(1.0), CARD_H.min(self.usable_h).max(1.0)),
            "large" => (MEDIUM_W.min(self.usable_w).max(1.0), LARGE_H.min(self.usable_h).max(1.0)),
            "full" => (self.usable_w.max(1.0), self.usable_h.max(1.0)),
            _ => (SMALL_W.min(self.usable_w).max(1.0), CARD_H.min(self.usable_h).max(1.0)),
        }
    }

    pub fn item_min_dims(&self, kind: &str) -> (f64, f64) {
        let (base_w, base_h) = match kind {
            "app-launcher" => (LAUNCHER_MIN_W, LAUNCHER_MIN_H),
            "memory-graph" => (MEMORY_GRAPH_MIN_W, MEMORY_GRAPH_MIN_H),
            _ => (SMALL_W, CARD_H),
        };
        (
            base_w.min(self.usable_w).max(1.0),
            base_h.min(self.usable_h).max(1.0),
        )
    }

    pub fn item_dims(&self, item: &WidgetItem) -> (f64, f64) {
        if item.size == "custom" {
            let (min_w, min_h) = self.item_min_dims(&item.kind);
            let raw_w = item.width.filter(|v| v.is_finite()).unwrap_or(MEDIUM_W);
            let raw_h = item.height.filter(|v| v.is_finite()).unwrap_or(LARGE_H);
            (
                raw_w.clamp(min_w, self.usable_w.max(1.0)).round(),
                raw_h.clamp(min_h, self.usable_h.max(1.0)).round(),
            )
        } else {
            self.card_dims(&item.size)
        }
    }

    pub fn col_span(&self, size: &str) -> i32 {
        match size {
            "medium" | "large" => 2.min(self.grid_cols).max(1),
            "full" => self.grid_cols.max(1),
            _ => 1,
        }
    }

    pub fn item_cell_span(&self, item: &WidgetItem) -> (i32, i32) {
        match item.size.as_str() {
            "medium" => (2.min(self.grid_cols).max(1), 1),
            "large" => (2.min(self.grid_cols).max(1), 2.min(self.grid_rows).max(1)),
            "full" => (self.grid_cols.max(1), self.grid_rows.max(1)),
            "custom" => {
                let (w, h) = self.item_dims(item);
                let cs = (((w + GAP) / CELL_STRIDE).ceil() as i32).clamp(1, self.grid_cols.max(1));
                let rs = (((h + GAP) / CELL_STRIDE).ceil() as i32).clamp(1, self.grid_rows.max(1));
                (cs, rs)
            }
            _ => (1, 1),
        }
    }

    pub fn travel_for_dims(&self, w: f64, h: f64) -> (f64, f64) {
        ((self.usable_w - w).max(0.0), (self.usable_h - h).max(0.0))
    }

    pub fn travel(&self, size: &str) -> (f64, f64) {
        let (w, h) = self.card_dims(size);
        self.travel_for_dims(w, h)
    }

    pub fn normalized_to_pixel_for_dims(&self, w: f64, h: f64, nx: f64, ny: f64) -> (f64, f64, f64, f64) {
        let cw = w.min(self.usable_w).max(1.0);
        let ch = h.min(self.usable_h).max(1.0);
        let (tx, ty) = self.travel_for_dims(cw, ch);
        let px = (self.left + nx.clamp(0.0, 1.0) * tx).round();
        let py = (self.top + ny.clamp(0.0, 1.0) * ty).round();
        (px, py, cw.round(), ch.round())
    }

    pub fn normalized_to_pixel(&self, size: &str, nx: f64, ny: f64) -> (f64, f64, f64, f64) {
        let (w, h) = self.card_dims(size);
        self.normalized_to_pixel_for_dims(w, h, nx, ny)
    }

    pub fn clamp_pixel_for_dims(&self, w: f64, h: f64, px: f64, py: f64) -> (f64, f64) {
        let (tx, ty) = self.travel_for_dims(w, h);
        let x = px.clamp(self.left, self.left + tx).round();
        let y = py.clamp(self.top, self.top + ty).round();
        (x, y)
    }

    pub fn clamp_pixel(&self, size: &str, px: f64, py: f64) -> (f64, f64) {
        let (w, h) = self.card_dims(size);
        self.clamp_pixel_for_dims(w, h, px, py)
    }

    pub fn pixel_to_normalized_for_dims(&self, w: f64, h: f64, px: f64, py: f64) -> (f64, f64) {
        let (cx, cy) = self.clamp_pixel_for_dims(w, h, px, py);
        let (tx, ty) = self.travel_for_dims(w, h);
        let nx = if tx > 0.5 {
            ((cx - self.left) / tx).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let ny = if ty > 0.5 {
            ((cy - self.top) / ty).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (nx, ny)
    }

    pub fn pixel_to_normalized(&self, size: &str, px: f64, py: f64) -> (f64, f64) {
        let (w, h) = self.card_dims(size);
        self.pixel_to_normalized_for_dims(w, h, px, py)
    }

    pub fn cell_to_pixel_for_span(
        &self,
        col: i32,
        row: i32,
        cspan: i32,
        rspan: i32,
        w: f64,
        h: f64,
    ) -> (f64, f64) {
        let c = col.clamp(0, (self.grid_cols - cspan).max(0));
        let r = row.clamp(0, (self.grid_rows - rspan).max(0));
        let px = self.left + (c as f64) * CELL_STRIDE;
        let py = self.top + (r as f64) * CELL_STRIDE;
        self.clamp_pixel_for_dims(w, h, px, py)
    }

    pub fn cell_to_pixel_for_item(&self, col: i32, row: i32, item: &WidgetItem) -> (f64, f64) {
        let (w, h) = self.item_dims(item);
        let (cs, rs) = self.item_cell_span(item);
        self.cell_to_pixel_for_span(col, row, cs, rs, w, h)
    }

    pub fn cell_to_pixel(&self, col: i32, row: i32, size: &str) -> (f64, f64) {
        let (w, h) = self.card_dims(size);
        let cs = self.col_span(size);
        let rs = if size == "large" {
            2.min(self.grid_rows).max(1)
        } else if size == "full" {
            self.grid_rows.max(1)
        } else {
            1
        };
        self.cell_to_pixel_for_span(col, row, cs, rs, w, h)
    }

    pub fn pixel_to_nearest_cell_for_span(
        &self,
        px: f64,
        py: f64,
        cspan: i32,
        rspan: i32,
        w: f64,
        h: f64,
    ) -> (i32, i32) {
        let (cx, cy) = self.clamp_pixel_for_dims(w, h, px, py);
        let max_col = (self.grid_cols - cspan).max(0);
        let max_row = (self.grid_rows - rspan).max(0);
        let col = (((cx - self.left) / CELL_STRIDE).round() as i32).clamp(0, max_col);
        let row = (((cy - self.top) / CELL_STRIDE).round() as i32).clamp(0, max_row);
        (col, row)
    }

    pub fn pixel_to_nearest_cell_for_item(&self, px: f64, py: f64, item: &WidgetItem) -> (i32, i32) {
        let (w, h) = self.item_dims(item);
        let (cs, rs) = self.item_cell_span(item);
        self.pixel_to_nearest_cell_for_span(px, py, cs, rs, w, h)
    }

    pub fn pixel_to_nearest_cell(&self, px: f64, py: f64, size: &str) -> (i32, i32) {
        let (w, h) = self.card_dims(size);
        let cs = self.col_span(size);
        let rs = if size == "large" {
            2.min(self.grid_rows).max(1)
        } else if size == "full" {
            self.grid_rows.max(1)
        } else {
            1
        };
        self.pixel_to_nearest_cell_for_span(px, py, cs, rs, w, h)
    }

    pub fn snap_pixel_rect_for_item(&self, px: f64, py: f64, item: &WidgetItem) -> (f64, f64, f64, f64) {
        let (col, row) = self.pixel_to_nearest_cell_for_item(px, py, item);
        let (sx, sy) = self.cell_to_pixel_for_item(col, row, item);
        let (w, h) = self.item_dims(item);
        (sx, sy, w.round(), h.round())
    }

    pub fn snap_pixel_rect(&self, px: f64, py: f64, size: &str) -> (f64, f64, f64, f64) {
        let (col, row) = self.pixel_to_nearest_cell(px, py, size);
        let (sx, sy) = self.cell_to_pixel(col, row, size);
        let (w, h) = self.card_dims(size);
        (sx, sy, w.round(), h.round())
    }

    pub fn clamp_resize_dims(
        &self,
        orig_px: f64,
        orig_py: f64,
        raw_w: f64,
        raw_h: f64,
        snap_grid: bool,
    ) -> (f64, f64) {
        let max_w = (self.left + self.usable_w - orig_px).max(1.0);
        let max_h = (self.top + self.usable_h - orig_py).max(1.0);
        let min_w = SMALL_W.min(max_w).max(1.0);
        let min_h = CARD_H.min(max_h).max(1.0);
        let mut cw = raw_w.clamp(min_w, max_w);
        let mut ch = raw_h.clamp(min_h, max_h);

        if (max_w - cw).abs() <= 12.0 {
            cw = max_w;
        } else if snap_grid {
            let cols = (((cw + GAP) / CELL_STRIDE).round() as i32).max(1);
            cw = ((cols as f64) * CELL_STRIDE - GAP).clamp(min_w, max_w);
        }

        if (max_h - ch).abs() <= 12.0 {
            ch = max_h;
        } else if snap_grid {
            let rows = (((ch + GAP) / CELL_STRIDE).round() as i32).max(1);
            ch = ((rows as f64) * CELL_STRIDE - GAP).clamp(min_h, max_h);
        }

        (cw.round().min(max_w), ch.round().min(max_h))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_resize_rect(
        &self,
        edge: ResizeEdge,
        orig_px: f64,
        orig_py: f64,
        orig_w: f64,
        orig_h: f64,
        dx: f64,
        dy: f64,
        min_w: f64,
        min_h: f64,
        snap_grid: bool,
        sibling_rects: &[(f64, f64, f64, f64)],
    ) -> (f64, f64, f64, f64) {
        let area_l = self.left;
        let area_t = self.top;
        let area_r = self.left + self.usable_w;
        let area_b = self.top + self.usable_h;
        let eff_min_w = min_w.min(self.usable_w).max(1.0);
        let eff_min_h = min_h.min(self.usable_h).max(1.0);

        let orig_l = orig_px.clamp(area_l, (area_r - eff_min_w).max(area_l));
        let orig_r = (orig_px + orig_w).clamp((orig_l + eff_min_w).min(area_r), area_r);
        let orig_t = orig_py.clamp(area_t, (area_b - eff_min_h).max(area_t));
        let orig_b = (orig_py + orig_h).clamp((orig_t + eff_min_h).min(area_b), area_b);

        let mut targets_x = Vec::with_capacity(sibling_rects.len() * 4);
        let mut targets_y = Vec::with_capacity(sibling_rects.len() * 4);
        if !snap_grid {
            for &(sx, sy, sw, sh) in sibling_rects {
                targets_x.extend([sx, sx + sw, sx - GAP, sx + sw + GAP]);
                targets_y.extend([sy, sy + sh, sy - GAP, sy + sh + GAP]);
            }
        }

        let (new_l, new_r) = if edge.moves_left() {
            let min_l = area_l;
            let max_l = (orig_r - eff_min_w).max(min_l);
            let mut l = (orig_l + dx).clamp(min_l, max_l);
            if (l - area_l).abs() <= 10.0 {
                l = area_l;
            } else if snap_grid {
                let raw_w = (orig_r - l).max(eff_min_w);
                let cols = (((raw_w + GAP) / CELL_STRIDE).round() as i32).max(1);
                let snapped_w = ((cols as f64) * CELL_STRIDE - GAP).clamp(eff_min_w, orig_r - area_l);
                l = (orig_r - snapped_w).clamp(min_l, max_l);
            } else {
                l = snap_edge_to_targets(l, min_l, max_l, &targets_x, 6.0);
            }
            (l, orig_r)
        } else if edge.moves_right() {
            let min_r = (orig_l + eff_min_w).min(area_r);
            let max_r = area_r;
            let mut r = (orig_r + dx).clamp(min_r, max_r);
            if (area_r - r).abs() <= 10.0 {
                r = area_r;
            } else if snap_grid {
                let raw_w = (r - orig_l).max(eff_min_w);
                let cols = (((raw_w + GAP) / CELL_STRIDE).round() as i32).max(1);
                let snapped_w = ((cols as f64) * CELL_STRIDE - GAP).clamp(eff_min_w, area_r - orig_l);
                r = (orig_l + snapped_w).clamp(min_r, max_r);
            } else {
                r = snap_edge_to_targets(r, min_r, max_r, &targets_x, 6.0);
            }
            (orig_l, r)
        } else {
            (orig_l, orig_r)
        };

        let (new_t, new_b) = if edge.moves_top() {
            let min_t = area_t;
            let max_t = (orig_b - eff_min_h).max(min_t);
            let mut t = (orig_t + dy).clamp(min_t, max_t);
            if (t - area_t).abs() <= 10.0 {
                t = area_t;
            } else if snap_grid {
                let raw_h = (orig_b - t).max(eff_min_h);
                let rows = (((raw_h + GAP) / CELL_STRIDE).round() as i32).max(1);
                let snapped_h = ((rows as f64) * CELL_STRIDE - GAP).clamp(eff_min_h, orig_b - area_t);
                t = (orig_b - snapped_h).clamp(min_t, max_t);
            } else {
                t = snap_edge_to_targets(t, min_t, max_t, &targets_y, 6.0);
            }
            (t, orig_b)
        } else if edge.moves_bottom() {
            let min_b = (orig_t + eff_min_h).min(area_b);
            let max_b = area_b;
            let mut b = (orig_b + dy).clamp(min_b, max_b);
            if (area_b - b).abs() <= 10.0 {
                b = area_b;
            } else if snap_grid {
                let raw_h = (b - orig_t).max(eff_min_h);
                let rows = (((raw_h + GAP) / CELL_STRIDE).round() as i32).max(1);
                let snapped_h = ((rows as f64) * CELL_STRIDE - GAP).clamp(eff_min_h, area_b - orig_t);
                b = (orig_t + snapped_h).clamp(min_b, max_b);
            } else {
                b = snap_edge_to_targets(b, min_b, max_b, &targets_y, 6.0);
            }
            (orig_t, b)
        } else {
            (orig_t, orig_b)
        };

        let fx = new_l.round().clamp(area_l, (area_r - eff_min_w).max(area_l));
        let fy = new_t.round().clamp(area_t, (area_b - eff_min_h).max(area_t));
        let fw = (new_r.round() - fx).clamp(eff_min_w, area_r - fx).round();
        let fh = (new_b.round() - fy).clamp(eff_min_h, area_b - fy).round();
        (fx, fy, fw, fh)
    }
}

fn snap_edge_to_targets(val: f64, min_v: f64, max_v: f64, targets: &[f64], threshold: f64) -> f64 {
    let mut best: Option<(f64, f64)> = None;
    for &t in targets {
        if t >= min_v - 0.5 && t <= max_v + 0.5 {
            let d = (val - t).abs();
            if d <= threshold && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, t.clamp(min_v, max_v)));
            }
        }
    }
    best.map(|(_, t)| t).unwrap_or(val)
}

/// Exact coordinate math mirrored from `apps/ringo-shell-hotpath-rs/crates/hotpath-core/src/widgets_stocks.rs`.
pub fn compute_widget_geometry(
    item: &WidgetItem,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> (f64, f64, f64, f64) {
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let (w, h) = area.item_dims(item);
    area.normalized_to_pixel_for_dims(w, h, item.x, item.y)
}

/// Computes display-local pixel geometries `(px, py, w, h)` for all widgets on a monitor.
/// When all non-`full` widgets already sit without overlap (e.g. 1920x1080 or wider),
/// returns the exact raw normalized geometry. If normalized coordinates overlap on a smaller
/// resolution display (e.g. 1600x900 or 1366x768), shifts colliding items to the nearest
/// free in-bounds grid cell without mutating the shared dconf layout.
pub fn compute_display_widget_rects(
    items: &[&WidgetItem],
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> Vec<(f64, f64, f64, f64)> {
    let raw: Vec<(f64, f64, f64, f64)> = items
        .iter()
        .map(|item| compute_widget_geometry(item, mon_w, mon_h, dock_fixed))
        .collect();
    if items.len() <= 1 {
        return raw;
    }

    let mut has_overlap = false;
    'outer: for i in 0..items.len() {
        if items[i].size == "full" {
            continue;
        }
        for j in (i + 1)..items.len() {
            if items[j].size == "full" {
                continue;
            }
            if rects_intersect(raw[i], raw[j]) {
                has_overlap = true;
                break 'outer;
            }
        }
    }
    if !has_overlap {
        return raw;
    }

    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let mut placed: Vec<(f64, f64, f64, f64)> = raw.clone();
    let mut fixed_rects: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(items.len());

    let mut order: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].size != "full")
        .collect();
    order.sort_by_key(|&i| (raw[i].1.round() as i64, raw[i].0.round() as i64, i));

    for idx in order {
        let (orig_px, orig_py, cw, ch) = raw[idx];
        let cand = (orig_px, orig_py, cw, ch);
        if !fixed_rects.iter().any(|&fr| rects_intersect(cand, fr)) {
            fixed_rects.push(cand);
            continue;
        }

        let max_x = area.left + area.usable_w + 1.0;
        let max_y = area.top + area.usable_h + 1.0;
        let mut best_same_col: Option<(i64, f64, f64)> = None;
        let mut best_any: Option<(i64, i64, i64, f64, f64)> = None;

        for col in 0..area.grid_cols.max(1) {
            let cx = area.left + f64::from(col) * CELL_STRIDE;
            if cx + cw > max_x {
                continue;
            }
            for row in 0..area.grid_rows.max(1) {
                let cy = area.top + f64::from(row) * CELL_STRIDE;
                if cy + ch > max_y {
                    continue;
                }
                let test_rect = (cx, cy, cw, ch);
                if fixed_rects.iter().any(|&fr| rects_intersect(test_rect, fr)) {
                    continue;
                }
                if (cx - orig_px).abs() <= 4.0 && cy >= orig_py {
                    let dy = (cy - orig_py).round() as i64;
                    if best_same_col.is_none_or(|(bdy, _, _)| dy < bdy) {
                        best_same_col = Some((dy, cx, cy));
                    }
                }
                let dx = (cx - orig_px).round() as i64;
                let dy = (cy - orig_py).round() as i64;
                let dist = dx * dx + dy * dy;
                let key = (dist, cx.round() as i64, cy.round() as i64, cx, cy);
                if best_any.is_none_or(|b| (key.0, key.1, key.2) < (b.0, b.1, b.2)) {
                    best_any = Some(key);
                }
            }
        }

        if let Some((_, nx, ny)) = best_same_col {
            let rect = (nx, ny, cw, ch);
            placed[idx] = rect;
            fixed_rects.push(rect);
        } else if let Some((_, _, _, nx, ny)) = best_any {
            let rect = (nx, ny, cw, ch);
            placed[idx] = rect;
            fixed_rects.push(rect);
        } else {
            fixed_rects.push(cand);
        }
    }

    placed
}

fn fits_at(
    occupied: &HashSet<(i32, i32)>,
    col: i32,
    row: i32,
    cspan: i32,
    rspan: i32,
    grid_cols: i32,
    grid_rows: i32,
) -> bool {
    if col < 0 || row < 0 || col + cspan > grid_cols || row + rspan > grid_rows {
        return false;
    }
    (0..cspan).all(|dc| (0..rspan).all(|dr| !occupied.contains(&(col + dc, row + dr))))
}

fn mark_cells(
    occupied: &mut HashSet<(i32, i32)>,
    col: i32,
    row: i32,
    cspan: i32,
    rspan: i32,
) {
    for dc in 0..cspan {
        for dr in 0..rspan {
            occupied.insert((col + dc, row + dr));
        }
    }
}

fn find_nearest_free_cell(
    occupied: &HashSet<(i32, i32)>,
    target_col: i32,
    target_row: i32,
    cspan: i32,
    rspan: i32,
    grid_cols: i32,
    grid_rows: i32,
) -> Option<(i32, i32)> {
    let max_col = (grid_cols - cspan).max(0);
    let max_row = (grid_rows - rspan).max(0);
    let mut best: Option<(i32, i32, i32)> = None;
    for col in 0..=max_col {
        for row in 0..=max_row {
            if !fits_at(occupied, col, row, cspan, rspan, grid_cols, grid_rows) {
                continue;
            }
            let dc = col - target_col;
            let dr = row - target_row;
            let cand = (dc * dc + dr * dr, col, row);
            if best.is_none_or(|b| cand < b) {
                best = Some(cand);
            }
        }
    }
    best.map(|(_, c, r)| (c, r))
}

fn find_first_packed_cell(
    occupied: &HashSet<(i32, i32)>,
    cspan: i32,
    rspan: i32,
    grid_cols: i32,
    grid_rows: i32,
) -> Option<(i32, i32)> {
    let max_col = (grid_cols - cspan).max(0);
    let max_row = (grid_rows - rspan).max(0);
    for col in 0..=max_col {
        for row in 0..=max_row {
            if fits_at(occupied, col, row, cspan, rspan, grid_cols, grid_rows) {
                return Some((col, row));
            }
        }
    }
    None
}

fn spans_collide(
    c1: i32,
    r1: i32,
    cs1: i32,
    rs1: i32,
    c2: i32,
    r2: i32,
    cs2: i32,
    rs2: i32,
) -> bool {
    c1 < c2 + cs2 && c2 < c1 + cs1 && r1 < r2 + rs2 && r2 < r1 + rs1
}

/// Moves a widget freely to clamped pixel coordinates `(target_px, target_py)` without grid snapping.
#[allow(clippy::too_many_arguments)]
pub fn move_widget_freely(
    items: &mut [WidgetItem],
    _monitor_idx: usize,
    widget_id: &str,
    target_px: f64,
    target_py: f64,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(idx) = items.iter().position(|w| w.id == widget_id) else {
        return false;
    };
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let (w, h) = area.item_dims(&items[idx]);
    let (nx, ny) = area.pixel_to_normalized_for_dims(w, h, target_px, target_py);
    items[idx].monitor = 0;
    items[idx].x = nx;
    items[idx].y = ny;
    true
}

/// Drops a widget onto its nearest grid cell with 1-to-1 swap or nearest-free-cell collision resolution.
#[allow(clippy::too_many_arguments)]
pub fn snap_widget_drop(
    items: &mut [WidgetItem],
    _monitor_idx: usize,
    widget_id: &str,
    target_px: f64,
    target_py: f64,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(drag_idx) = items.iter().position(|w| w.id == widget_id) else {
        return false;
    };

    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let drag_item = items[drag_idx].clone();
    let (drag_w, drag_h) = area.item_dims(&drag_item);
    let (drag_cspan, drag_rspan) = area.item_cell_span(&drag_item);
    let (orig_px, orig_py, _, _) =
        area.normalized_to_pixel_for_dims(drag_w, drag_h, drag_item.x, drag_item.y);
    let orig_cell = area.pixel_to_nearest_cell_for_item(orig_px, orig_py, &drag_item);
    let target_cell = area.pixel_to_nearest_cell_for_item(target_px, target_py, &drag_item);

    let mut other_sorted: Vec<(usize, i32, i32, i32)> = items
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != drag_idx)
        .map(|(i, w)| {
            let (ow, oh) = area.item_dims(w);
            let (px, py, _, _) = area.normalized_to_pixel_for_dims(ow, oh, w.x, w.y);
            (i, px.round() as i32, py.round() as i32, i as i32)
        })
        .collect();
    other_sorted.sort_by_key(|&(_, px, py, idx)| (px, py, idx));

    let mut base_occ = HashSet::<(i32, i32)>::new();
    let mut other_cells: Vec<(usize, i32, i32, i32, i32)> = Vec::with_capacity(other_sorted.len());
    for (i, _, _, _) in other_sorted {
        let (cs, rs) = area.item_cell_span(&items[i]);
        let (ow, oh) = area.item_dims(&items[i]);
        let (px, py, _, _) = area.normalized_to_pixel_for_dims(ow, oh, items[i].x, items[i].y);
        let desired = area.pixel_to_nearest_cell_for_item(px, py, &items[i]);
        let cell = find_nearest_free_cell(
            &base_occ,
            desired.0,
            desired.1,
            cs,
            rs,
            area.grid_cols,
            area.grid_rows,
        )
        .or_else(|| find_first_packed_cell(&base_occ, cs, rs, area.grid_cols, area.grid_rows))
        .unwrap_or(desired);
        mark_cells(&mut base_occ, cell.0, cell.1, cs, rs);
        other_cells.push((i, cell.0, cell.1, cs, rs));
    }

    let colliding: Vec<usize> = other_cells
        .iter()
        .enumerate()
        .filter(|&(_, &(_, c, r, cs, rs))| {
            spans_collide(
                target_cell.0,
                target_cell.1,
                drag_cspan,
                drag_rspan,
                c,
                r,
                cs,
                rs,
            )
        })
        .map(|(pos, _)| pos)
        .collect();

    if colliding.len() == 1 {
        let ci = colliding[0];
        let other_cs = other_cells[ci].3;
        let other_rs = other_cells[ci].4;
        let mut occ = HashSet::<(i32, i32)>::new();
        mark_cells(&mut occ, target_cell.0, target_cell.1, drag_cspan, drag_rspan);
        for (pos, &(_, c, r, cs, rs)) in other_cells.iter().enumerate() {
            if pos != ci {
                mark_cells(&mut occ, c, r, cs, rs);
            }
        }
        if fits_at(
            &occ,
            orig_cell.0,
            orig_cell.1,
            other_cs,
            other_rs,
            area.grid_cols,
            area.grid_rows,
        ) {
            other_cells[ci].1 = orig_cell.0;
            other_cells[ci].2 = orig_cell.1;
        } else {
            let reloc = find_nearest_free_cell(
                &occ,
                other_cells[ci].1,
                other_cells[ci].2,
                other_cs,
                other_rs,
                area.grid_cols,
                area.grid_rows,
            )
            .or_else(|| {
                find_first_packed_cell(&occ, other_cs, other_rs, area.grid_cols, area.grid_rows)
            })
            .unwrap_or((0, 0));
            other_cells[ci].1 = reloc.0;
            other_cells[ci].2 = reloc.1;
        }
    } else if !colliding.is_empty() {
        let mut occ = HashSet::<(i32, i32)>::new();
        mark_cells(&mut occ, target_cell.0, target_cell.1, drag_cspan, drag_rspan);
        for (pos, &(_, c, r, cs, rs)) in other_cells.iter().enumerate() {
            if !colliding.contains(&pos) {
                mark_cells(&mut occ, c, r, cs, rs);
            }
        }
        for ci in colliding {
            let (_, cc, cr, cspan, rspan) = other_cells[ci];
            let reloc = find_nearest_free_cell(
                &occ,
                cc,
                cr,
                cspan,
                rspan,
                area.grid_cols,
                area.grid_rows,
            )
            .or_else(|| {
                find_first_packed_cell(&occ, cspan, rspan, area.grid_cols, area.grid_rows)
            })
            .unwrap_or((0, 0));
            mark_cells(&mut occ, reloc.0, reloc.1, cspan, rspan);
            other_cells[ci].1 = reloc.0;
            other_cells[ci].2 = reloc.1;
        }
    }

    let (dpx, dpy) = area.cell_to_pixel_for_item(target_cell.0, target_cell.1, &drag_item);
    let (dnx, dny) = area.pixel_to_normalized_for_dims(drag_w, drag_h, dpx, dpy);
    items[drag_idx].monitor = 0;
    items[drag_idx].x = dnx;
    items[drag_idx].y = dny;

    for (idx, col, row, _, _) in other_cells {
        let (ow, oh) = area.item_dims(&items[idx]);
        let (px, py) = area.cell_to_pixel_for_item(col, row, &items[idx]);
        let (nx, ny) = area.pixel_to_normalized_for_dims(ow, oh, px, py);
        items[idx].monitor = 0;
        items[idx].x = nx;
        items[idx].y = ny;
    }
    true
}

/// Packs and aligns all synced widgets cleanly onto the grid in reading order.
pub fn auto_arrange_monitor_widgets(
    items: &mut [WidgetItem],
    _monitor_idx: usize,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    if items.is_empty() {
        return false;
    }
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let mut entries: Vec<(usize, i32, i32, i32, i32)> = items
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let (ow, oh) = area.item_dims(w);
            let (px, py, _, _) = area.normalized_to_pixel_for_dims(ow, oh, w.x, w.y);
            let (col, row) = area.pixel_to_nearest_cell_for_item(px, py, w);
            (i, col, row, px.round() as i32, py.round() as i32)
        })
        .collect();
    entries.sort_by_key(|&(i, col, row, px, py)| (col, row, px, py, i));

    let mut occupied = HashSet::<(i32, i32)>::new();
    for (idx, _, _, _, _) in entries {
        let (cs, rs) = area.item_cell_span(&items[idx]);
        let (ow, oh) = area.item_dims(&items[idx]);
        let (col, row) =
            find_first_packed_cell(&occupied, cs, rs, area.grid_cols, area.grid_rows)
                .unwrap_or((0, 0));
        mark_cells(&mut occupied, col, row, cs, rs);
        let (px, py) = area.cell_to_pixel_for_item(col, row, &items[idx]);
        let (nx, ny) = area.pixel_to_normalized_for_dims(ow, oh, px, py);
        items[idx].monitor = 0;
        items[idx].x = nx;
        items[idx].y = ny;
    }
    true
}

/// Snaps all synced widgets to their nearest non-overlapping grid cells.
pub fn snap_all_monitor_widgets_to_grid(
    items: &mut [WidgetItem],
    _monitor_idx: usize,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
    anchor_id: Option<&str>,
) -> bool {
    if items.is_empty() {
        return false;
    }
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let mut entries: Vec<(usize, bool, i32, i32)> = items
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let (ow, oh) = area.item_dims(w);
            let (px, py, _, _) = area.normalized_to_pixel_for_dims(ow, oh, w.x, w.y);
            let is_anchor = anchor_id.is_some_and(|aid| aid == w.id);
            (i, is_anchor, px.round() as i32, py.round() as i32)
        })
        .collect();
    entries.sort_by_key(|&(i, is_anchor, px, py)| (!is_anchor, px, py, i));

    let mut occupied = HashSet::<(i32, i32)>::new();
    for (idx, _, _, _) in entries {
        let (cs, rs) = area.item_cell_span(&items[idx]);
        let (ow, oh) = area.item_dims(&items[idx]);
        let (px, py, _, _) = area.normalized_to_pixel_for_dims(ow, oh, items[idx].x, items[idx].y);
        let desired = area.pixel_to_nearest_cell_for_item(px, py, &items[idx]);
        let (col, row) = find_nearest_free_cell(
            &occupied,
            desired.0,
            desired.1,
            cs,
            rs,
            area.grid_cols,
            area.grid_rows,
        )
        .or_else(|| find_first_packed_cell(&occupied, cs, rs, area.grid_cols, area.grid_rows))
        .unwrap_or((0, 0));
        mark_cells(&mut occupied, col, row, cs, rs);
        let (spx, spy) = area.cell_to_pixel_for_item(col, row, &items[idx]);
        let (nx, ny) = area.pixel_to_normalized_for_dims(ow, oh, spx, spy);
        items[idx].monitor = 0;
        items[idx].x = nx;
        items[idx].y = ny;
    }
    true
}

/// Resizes a widget while keeping its pixel origin clamped and resolving overlaps if `auto_align` is active.
pub fn resize_widget_in_layout(
    items: &mut [WidgetItem],
    widget_id: &str,
    new_size: &str,
    auto_align: bool,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(idx) = items.iter().position(|w| w.id == widget_id) else {
        return false;
    };
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let (old_w, old_h) = area.item_dims(&items[idx]);
    let (cur_px, cur_py, _, _) =
        area.normalized_to_pixel_for_dims(old_w, old_h, items[idx].x, items[idx].y);
    items[idx].monitor = 0;
    items[idx].size = new_size.to_string();
    items[idx].width = None;
    items[idx].height = None;
    if new_size == "full" {
        items[idx].x = 0.0;
        items[idx].y = 0.0;
    } else {
        let (nw, nh) = area.item_dims(&items[idx]);
        let (nx, ny) = area.pixel_to_normalized_for_dims(nw, nh, cur_px, cur_py);
        items[idx].x = nx;
        items[idx].y = ny;
        if auto_align {
            snap_all_monitor_widgets_to_grid(items, 0, mon_w, mon_h, dock_fixed, Some(widget_id));
        }
    }
    true
}

fn rects_intersect(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    a.0 < b.0 + b.2 && a.0 + a.2 > b.0 && a.1 < b.1 + b.3 && a.1 + a.3 > b.1
}

/// Relocates only widgets that overlap `anchor_id` (preserving `anchor_id` and non-overlapping siblings).
pub fn relocate_overlapping_widgets(
    items: &mut [WidgetItem],
    _monitor_idx: usize,
    anchor_id: &str,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) {
    let Some(anchor_idx) = items.iter().position(|w| w.id == anchor_id) else {
        return;
    };
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let anchor_rect = compute_widget_geometry(&items[anchor_idx], mon_w, mon_h, dock_fixed);

    let mut fixed_rects = vec![anchor_rect];
    let mut moving: Vec<(usize, (f64, f64, f64, f64))> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i == anchor_idx {
            continue;
        }
        let rect = compute_widget_geometry(item, mon_w, mon_h, dock_fixed);
        if !fixed_rects.iter().any(|&fr| rects_intersect(rect, fr)) {
            fixed_rects.push(rect);
        } else {
            moving.push((i, rect));
        }
    }
    if moving.is_empty() {
        return;
    }

    for (idx, (px, py, ow, oh)) in moving {
        let (cs, rs) = area.item_cell_span(&items[idx]);
        let desired = area.pixel_to_nearest_cell_for_item(px, py, &items[idx]);
        let max_col = (area.grid_cols - cs).max(0);
        let max_row = (area.grid_rows - rs).max(0);
        let mut best: Option<(i32, i32, i32, f64, f64)> = None;
        for col in 0..=max_col {
            for row in 0..=max_row {
                let (cx, cy) = area.cell_to_pixel_for_span(col, row, cs, rs, ow, oh);
                let cand = (cx, cy, ow, oh);
                if fixed_rects.iter().any(|&fr| rects_intersect(cand, fr)) {
                    continue;
                }
                let dc = col - desired.0;
                let dr = row - desired.1;
                let dist = dc * dc + dr * dr;
                if best.is_none_or(|(bd, bc, br, _, _)| (dist, col, row) < (bd, bc, br)) {
                    best = Some((dist, col, row, cx, cy));
                }
            }
        }
        if let Some((_, _, _, spx, spy)) = best {
            let (nx, ny) = area.pixel_to_normalized_for_dims(ow, oh, spx, spy);
            items[idx].monitor = 0;
            items[idx].x = nx;
            items[idx].y = ny;
            fixed_rects.push((spx, spy, ow, oh));
        }
    }
}

/// Resizes and repositions a widget to an exact rectangle `(new_px, new_py, new_w, new_h)`
/// clamped to the monitor work area, promoting to `"full"` when matching the full work area.
#[allow(clippy::too_many_arguments)]
pub fn resize_widget_rect_in_layout(
    items: &mut [WidgetItem],
    widget_id: &str,
    new_px: f64,
    new_py: f64,
    new_w: f64,
    new_h: f64,
    auto_align: bool,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(idx) = items.iter().position(|w| w.id == widget_id) else {
        return false;
    };
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let (min_w, min_h) = area.item_min_dims(&items[idx].kind);
    let mut cw = new_w.clamp(min_w, area.usable_w.max(1.0)).round();
    let mut ch = new_h.clamp(min_h, area.usable_h.max(1.0)).round();
    if (area.usable_w - cw).abs() <= 10.0 {
        cw = area.usable_w.round();
    }
    if (area.usable_h - ch).abs() <= 10.0 {
        ch = area.usable_h.round();
    }
    let (clamped_px, clamped_py) = area.clamp_pixel_for_dims(cw, ch, new_px, new_py);
    items[idx].monitor = 0;
    if (clamped_px - area.left).abs() <= 10.0
        && (clamped_py - area.top).abs() <= 10.0
        && (area.usable_w - cw).abs() <= 10.0
        && (area.usable_h - ch).abs() <= 10.0
    {
        items[idx].size = "full".to_string();
        items[idx].width = None;
        items[idx].height = None;
        items[idx].x = 0.0;
        items[idx].y = 0.0;
    } else {
        items[idx].size = "custom".to_string();
        items[idx].width = Some(cw);
        items[idx].height = Some(ch);
        let (nx, ny) = area.pixel_to_normalized_for_dims(cw, ch, clamped_px, clamped_py);
        items[idx].x = nx;
        items[idx].y = ny;
        if auto_align {
            relocate_overlapping_widgets(items, 0, widget_id, mon_w, mon_h, dock_fixed);
        }
    }
    true
}

/// Resizes a widget to arbitrary dimensions `(new_w, new_h)` clamped to the monitor work area,
/// automatically promoting to `"full"` when matching the full work area within 10px.
#[allow(clippy::too_many_arguments)]
pub fn resize_widget_custom_in_layout(
    items: &mut [WidgetItem],
    widget_id: &str,
    new_w: f64,
    new_h: f64,
    auto_align: bool,
    mon_w: f64,
    mon_h: f64,
    dock_fixed: bool,
) -> bool {
    let Some(idx) = items.iter().position(|w| w.id == widget_id) else {
        return false;
    };
    let area = WidgetWorkArea::compute(mon_w, mon_h, dock_fixed);
    let (old_w, old_h) = area.item_dims(&items[idx]);
    let (cur_px, cur_py, _, _) =
        area.normalized_to_pixel_for_dims(old_w, old_h, items[idx].x, items[idx].y);
    resize_widget_rect_in_layout(
        items,
        widget_id,
        cur_px,
        cur_py,
        new_w,
        new_h,
        auto_align,
        mon_w,
        mon_h,
        dock_fixed,
    )
}

/// Computes visual-only alignment guide coordinates when dragging a widget near sibling edges/workarea bounds.
pub fn compute_free_drag_guides(
    drag_rect: (f64, f64, f64, f64),
    sibling_rects: &[(f64, f64, f64, f64)],
    area: &WidgetWorkArea,
) -> (Vec<f64>, Vec<f64>) {
    const THRESHOLD: f64 = 2.5;
    let (dx, dy, dw, dh) = drag_rect;
    let drag_xs = [dx, dx + dw * 0.5, dx + dw];
    let drag_ys = [dy, dy + dh * 0.5, dy + dh];

    let mut targets_x = vec![area.left, area.left + area.usable_w];
    let mut targets_y = vec![area.top, area.top + area.usable_h];
    for &(sx, sy, sw, sh) in sibling_rects {
        targets_x.push(sx);
        targets_x.push(sx + sw * 0.5);
        targets_x.push(sx + sw);
        targets_y.push(sy);
        targets_y.push(sy + sh * 0.5);
        targets_y.push(sy + sh);
    }

    let mut v_lines: Vec<f64> = Vec::new();
    for &tx in &targets_x {
        if drag_xs.iter().any(|&x| (x - tx).abs() <= THRESHOLD)
            && !v_lines.iter().any(|&ex| (ex - tx).abs() <= 1.0)
        {
            v_lines.push(tx.round());
        }
    }

    let mut h_lines: Vec<f64> = Vec::new();
    for &ty in &targets_y {
        if drag_ys.iter().any(|&y| (y - ty).abs() <= THRESHOLD)
            && !h_lines.iter().any(|&ey| (ey - ty).abs() <= 1.0)
        {
            h_lines.push(ty.round());
        }
    }

    (v_lines, h_lines)
}

pub(crate) fn weekday_ja_long(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "月曜日",
        Weekday::Tue => "火曜日",
        Weekday::Wed => "水曜日",
        Weekday::Thu => "木曜日",
        Weekday::Fri => "金曜日",
        Weekday::Sat => "土曜日",
        Weekday::Sun => "日曜日",
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Draws the macOS-style analog clock dial directly onto a Cairo context.
pub(crate) fn draw_default_analog_clock_dial(cr: &cairo::Context, wf: f64, hf: f64) {
    let now = Local::now();
    let radius = wf.min(hf) * 0.5 - 2.0;
    if radius <= 4.0 {
        return;
    }

    let _ = cr.save();
    cr.translate(wf * 0.5, hf * 0.5);

    cr.set_source_rgba(0.98, 0.98, 0.99, 1.0);
    cr.arc(0.0, 0.0, radius, 0.0, 2.0 * PI);
    let _ = cr.fill();

    for tick in 0..60 {
        let angle = (tick as f64) * PI / 30.0;
        let major = tick % 5 == 0;
        cr.set_source_rgba(0.08, 0.09, 0.12, if major { 0.92 } else { 0.32 });
        cr.set_line_width(if major { 2.0 } else { 0.7 });
        cr.set_line_cap(cairo::LineCap::Round);
        let inner = if major { 0.77 } else { 0.87 };
        cr.move_to(angle.sin() * radius * inner, -angle.cos() * radius * inner);
        cr.line_to(angle.sin() * radius * 0.93, -angle.cos() * radius * 0.93);
        let _ = cr.stroke();
    }

    let draw_hand = |angle: f64, length: f64, width: f64, r: f64, g: f64, b: f64| {
        cr.set_source_rgba(r, g, b, 1.0);
        cr.set_line_width(width);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.move_to(-angle.sin() * radius * 0.12, angle.cos() * radius * 0.12);
        cr.line_to(angle.sin() * radius * length, -angle.cos() * radius * length);
        let _ = cr.stroke();
    };
    let hour_angle = (((now.hour() % 12) as f64) + (now.minute() as f64) / 60.0) * PI / 6.0;
    let min_angle = ((now.minute() as f64) + (now.second() as f64) / 60.0) * PI / 30.0;
    let sec_angle = (now.second() as f64) * PI / 30.0;
    draw_hand(hour_angle, 0.50, 3.4, 0.06, 0.07, 0.10);
    draw_hand(min_angle, 0.72, 2.2, 0.06, 0.07, 0.10);
    draw_hand(sec_angle, 0.78, 1.0, 0.92, 0.32, 0.18);

    cr.set_source_rgba(0.06, 0.07, 0.10, 1.0);
    cr.arc(0.0, 0.0, 3.0, 0.0, 2.0 * PI);
    let _ = cr.fill();
    let _ = cr.restore();
}

/// Builds a pure-GPU macOS-style 94x94 analog clock dial.
fn build_analog_clock_dial() -> pixel_widgets::GpuAnalogClockWidget {
    pixel_widgets::build_glass_analog_clock_dial()
}

pub(crate) fn build_calendar_grid(year: i32, month: u32, today: u32) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_row_spacing(2);
    grid.set_column_spacing(2);
    grid.set_column_homogeneous(true);
    grid.set_vexpand(true);
    for (i, wd) in ["日", "月", "火", "水", "木", "金", "土"].iter().enumerate() {
        let wl = gtk::Label::new(Some(wd));
        wl.add_css_class("ringo-widget-weekday");
        grid.attach(&wl, i as i32, 0, 1, 1);
    }
    let first_wd = chrono::NaiveDate::from_ymd_opt(year, month, 1)
        .map(|d| d.weekday().num_days_from_sunday() as i32)
        .unwrap_or(0);
    let dim = days_in_month(year, month);
    for day in 1..=dim {
        let slot = first_wd + (day as i32 - 1);
        let col = slot % 7;
        let row_idx = 1 + (slot / 7);
        let dl = gtk::Label::new(Some(&day.to_string()));
        dl.add_css_class("ringo-widget-day");
        if day == today {
            dl.add_css_class("ringo-widget-day-today");
        }
        grid.attach(&dl, col, row_idx, 1, 1);
    }
    grid
}

#[derive(Clone)]
enum WeatherIconWeak {
    Standard(glib::WeakRef<gtk::Image>),
    Pixel {
        area: glib::WeakRef<gtk::DrawingArea>,
        icon_name: Rc<RefCell<String>>,
    },
}

impl WeatherIconWeak {
    fn is_alive(&self) -> bool {
        match self {
            Self::Standard(w) => w.upgrade().is_some(),
            Self::Pixel { area, .. } => area.upgrade().is_some(),
        }
    }

    fn set_icon_name(&self, name: &str) {
        match self {
            Self::Standard(w) => {
                if let Some(ic) = w.upgrade() {
                    ic.set_icon_name(Some(name));
                }
            }
            Self::Pixel { area, icon_name } => {
                *icon_name.borrow_mut() = name.to_string();
                if let Some(a) = area.upgrade() {
                    a.queue_draw();
                }
            }
        }
    }
}

fn queue_draw_recursive(widget: &gtk::Widget) {
    widget.queue_draw();
    let mut child = widget.first_child();
    while let Some(c) = child {
        queue_draw_recursive(&c);
        child = c.next_sibling();
    }
}

#[allow(clippy::too_many_arguments)]
fn build_widget_card(
    item: &WidgetItem,
    zones: &[String],
    stock_symbols: &[String],
    weather_location: &WeatherLocation,
    monitor_name: &str,
    mon_origin: Rc<Cell<(i32, i32)>>,
    mon_dims: Rc<Cell<(f64, f64)>>,
    pos: Rc<Cell<(f64, f64)>>,
    w: i32,
    h: i32,
    glass_cache: GlassBackdropCache,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    desktop: &DesktopManager,
    ipc: &IpcClient,
    favorites: &[String],
) -> (
    gtk::Overlay,
    gtk::Box,
    GlassBackdropWidget,
    Option<crate::app_launcher_widget::AppLauncherHandle>,
    Option<crate::memory_graph_widget::MemoryGraphHandle>,
) {
    let is_pixel = render_style.get().pixel_art;
    let backdrop = make_widget_glass_backdrop(
        glass_cache,
        Rc::clone(&pos),
        mon_dims,
        CARD_RADIUS,
        &item.kind,
        Rc::clone(&render_style),
    );

    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    card.add_css_class("ringo-widget-card");
    if is_pixel {
        card.add_css_class("pixel-art");
    }
    if is_freely_resizable_widget(&item.kind) {
        card.set_size_request(0, 0);
        card.set_hexpand(true);
        card.set_vexpand(true);
    } else {
        card.set_size_request(w, h);
        card.set_hexpand(false);
        card.set_vexpand(false);
    }

    let mut launcher_handle: Option<crate::app_launcher_widget::AppLauncherHandle> = None;
    let mut memory_graph_handle: Option<crate::memory_graph_widget::MemoryGraphHandle> = None;

    match item.kind.as_str() {
        "clock" => {
            card.add_css_class("ringo-widget-clock");
            let title = gtk::Label::new(Some("時計"));
            title.add_css_class("ringo-widget-title");
            if is_pixel {
                title.set_halign(gtk::Align::Center);
                title.set_xalign(0.5);
            } else {
                title.set_xalign(0.0);
            }
            card.append(&title);

            let dial = if is_pixel {
                pixel_widgets::build_pixel_analog_clock_dial(Rc::clone(&render_style))
            } else {
                build_analog_clock_dial()
            };
            let now = Local::now();
            let date_lbl = gtk::Label::new(Some(&format!(
                "{}月{}日 {}",
                now.month(),
                now.day(),
                weekday_ja_long(now.weekday())
            )));
            date_lbl.add_css_class("ringo-widget-clock-date");

            if item.size == "medium" {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
                row.set_vexpand(true);
                row.set_valign(gtk::Align::Center);
                row.append(&dial);

                let right = gtk::Box::new(gtk::Orientation::Vertical, 2);
                right.set_valign(gtk::Align::Center);
                right.set_hexpand(true);
                let dig = gtk::Label::new(Some(&format!("{:02}:{:02}", now.hour(), now.minute())));
                dig.add_css_class("ringo-widget-value");
                dig.set_xalign(0.0);
                date_lbl.set_xalign(0.0);
                right.append(&dig);
                right.append(&date_lbl);
                row.append(&right);
                card.append(&row);

                let wdig = dig.downgrade();
                let wdat = date_lbl.downgrade();
                let mut last_time = dig.text().to_string();
                let mut last_date = date_lbl.text().to_string();
                glib::timeout_add_seconds_local(1, move || {
                    let (Some(dg), Some(dt)) = (wdig.upgrade(), wdat.upgrade()) else {
                        return glib::ControlFlow::Break;
                    };
                    if !dg.is_mapped() {
                        return glib::ControlFlow::Continue;
                    }
                    let n = Local::now();
                    let time_str = format!("{:02}:{:02}", n.hour(), n.minute());
                    if time_str != last_time {
                        dg.set_text(&time_str);
                        last_time = time_str;
                    }
                    let date_str = format!(
                        "{}月{}日 {}",
                        n.month(),
                        n.day(),
                        weekday_ja_long(n.weekday())
                    );
                    if date_str != last_date {
                        dt.set_text(&date_str);
                        last_date = date_str;
                    }
                    glib::ControlFlow::Continue
                });
            } else {
                dial.set_vexpand(true);
                date_lbl.set_halign(gtk::Align::Center);
                card.append(&dial);
                card.append(&date_lbl);

                let wd = date_lbl.downgrade();
                let mut last_date = date_lbl.text().to_string();
                glib::timeout_add_seconds_local(30, move || {
                    let Some(d) = wd.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    if !d.is_mapped() {
                        return glib::ControlFlow::Continue;
                    }
                    let n = Local::now();
                    let date_str = format!(
                        "{}月{}日 {}",
                        n.month(),
                        n.day(),
                        weekday_ja_long(n.weekday())
                    );
                    if date_str != last_date {
                        d.set_text(&date_str);
                        last_date = date_str;
                    }
                    glib::ControlFlow::Continue
                });
            }
        }
        "world-clock" => {
            card.add_css_class("ringo-widget-world-clock");
            let title = gtk::Label::new(Some("世界時計"));
            title.add_css_class("ringo-widget-title");
            if is_pixel {
                title.set_halign(gtk::Align::Center);
                title.set_xalign(0.5);
            } else {
                title.set_xalign(0.0);
            }
            card.append(&title);

            let rows = gtk::Box::new(gtk::Orientation::Vertical, 6);
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            let max_zones = if item.size == "medium" { 3 } else { 2 };
            let now_utc = Utc::now();
            let mut time_labels: Vec<(String, gtk::Label)> = Vec::new();
            for z in zones.iter().take(max_zones) {
                let (_, label_name) = sysinfo::resolve_iana_zone(z, now_utc);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                let city = gtk::Label::new(Some(&label_name));
                city.add_css_class("ringo-widget-world-city");
                city.set_xalign(0.0);
                city.set_hexpand(true);
                let t = gtk::Label::new(Some(&sysinfo::format_time_in_zone(z, now_utc)));
                t.add_css_class("ringo-widget-world-time");
                t.set_xalign(1.0);
                row.append(&city);
                row.append(&t);
                rows.append(&row);
                time_labels.push((z.clone(), t));
            }
            card.append(&rows);

            let weak_labels: Vec<(String, glib::WeakRef<gtk::Label>)> = time_labels
                .into_iter()
                .map(|(z, lbl)| (z, lbl.downgrade()))
                .collect();
            glib::timeout_add_seconds_local(15, move || {
                let mut alive = false;
                let now_utc = Utc::now();
                for (z, wl) in &weak_labels {
                    if let Some(lbl) = wl.upgrade() {
                        alive = true;
                        if lbl.is_mapped() {
                            let next = sysinfo::format_time_in_zone(z, now_utc);
                            if lbl.text().as_str() != next {
                                lbl.set_text(&next);
                            }
                        }
                    }
                }
                if alive {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            });
        }
        "calendar" => {
            crate::calendar_widget::populate_calendar_widget_card(
                &card,
                &item.size,
                desktop.calendar_store(),
                Rc::clone(&render_style),
            );
        }
        "weather" => {
            card.add_css_class("ringo-widget-weather");
            let title = gtk::Label::new(Some(&weather_location.name));
            title.add_css_class("ringo-widget-title");
            if is_pixel {
                title.set_halign(gtk::Align::Center);
                title.set_xalign(0.5);
                title.set_ellipsize(pango::EllipsizeMode::End);
            } else {
                title.set_xalign(0.0);
            }

            let mid = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            mid.set_vexpand(true);
            mid.set_valign(gtk::Align::Center);
            let temp_lbl = gtk::Label::new(Some("--°"));
            temp_lbl.add_css_class("ringo-widget-value");
            temp_lbl.set_xalign(0.0);
            temp_lbl.set_hexpand(true);
            let (wicon_widget, wicon_weak) = if is_pixel {
                let name_state = Rc::new(RefCell::new("weather-few-clouds-symbolic".to_string()));
                let area = pixel_widgets::build_pixel_weather_icon(
                    Rc::clone(&name_state),
                    Rc::clone(&render_style),
                );
                let weak = WeatherIconWeak::Pixel {
                    area: area.downgrade(),
                    icon_name: name_state,
                };
                (area.upcast::<gtk::Widget>(), weak)
            } else {
                let wicon = gtk::Image::from_icon_name("weather-few-clouds-symbolic");
                wicon.set_pixel_size(26);
                let weak = WeatherIconWeak::Standard(wicon.downgrade());
                (wicon.upcast::<gtk::Widget>(), weak)
            };
            mid.append(&temp_lbl);
            mid.append(&wicon_widget);

            let desc_lbl = gtk::Label::new(Some("更新中…"));
            desc_lbl.add_css_class("ringo-widget-caption");
            desc_lbl.set_xalign(0.0);

            card.append(&title);
            card.append(&mid);
            card.append(&desc_lbl);

            let weather_loc = weather_location.clone();
            let spawn_fetch = move |tl: &gtk::Label, dl: &gtk::Label, ic: &WeatherIconWeak| {
                let (tx, rx) = mpsc::channel::<Option<(String, String, String)>>();
                let loc = weather_loc.clone();
                std::thread::Builder::new()
                    .name("ringo-weather".to_string())
                    .spawn(move || {
                        let _ = tx.send(fetch_weather(&loc));
                    })
                    .ok();
                let wt = tl.downgrade();
                let wd = dl.downgrade();
                let wi = ic.clone();
                glib::timeout_add_local(Duration::from_millis(400), move || {
                    let (Some(tl), Some(dl)) = (wt.upgrade(), wd.upgrade()) else {
                        return glib::ControlFlow::Break;
                    };
                    if !wi.is_alive() {
                        return glib::ControlFlow::Break;
                    }
                    match rx.try_recv() {
                        Ok(Some((temp, desc, icon_name))) => {
                            tl.set_text(&temp);
                            dl.set_text(&desc);
                            wi.set_icon_name(&icon_name);
                            glib::ControlFlow::Break
                        }
                        Ok(None) => {
                            dl.set_text("オフライン");
                            glib::ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    }
                });
            };
            spawn_fetch(&temp_lbl, &desc_lbl, &wicon_weak);

            // Refresh every 15 minutes cleanly.
            let wt = temp_lbl.downgrade();
            let wd = desc_lbl.downgrade();
            let wi = wicon_weak;
            glib::timeout_add_seconds_local(900, move || {
                let (Some(tl), Some(dl)) = (wt.upgrade(), wd.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                if !wi.is_alive() {
                    return glib::ControlFlow::Break;
                }
                spawn_fetch(&tl, &dl, &wi);
                glib::ControlFlow::Continue
            });
        }
        "reminders" => {
            card.add_css_class("ringo-widget-reminders");
            let title = gtk::Label::new(Some("リマインダー"));
            title.add_css_class("ringo-widget-title");
            if is_pixel {
                title.set_halign(gtk::Align::Center);
                title.set_xalign(0.5);
            } else {
                title.set_xalign(0.0);
            }
            card.append(&title);

            let items_state = Rc::new(RefCell::new(load_reminders()));
            let scroll = gtk::ScrolledWindow::new();
            scroll.set_vexpand(true);
            scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            scroll.set_kinetic_scrolling(true);
            scroll.set_overlay_scrolling(true);
            let list = gtk::Box::new(gtk::Orientation::Vertical, 3);
            scroll.set_child(Some(&list));
            card.append(&scroll);

            let entry = gtk::Entry::new();
            entry.set_placeholder_text(Some("新規タスクを追加…"));
            {
                let st_e = Rc::clone(&items_state);
                let list_e = list.clone();
                entry.connect_activate(move |e| {
                    let txt = e.text().trim().to_string();
                    if txt.is_empty() {
                        return;
                    }
                    {
                        let mut guard = st_e.borrow_mut();
                        guard.push(ReminderEntry {
                            text: txt,
                            done: false,
                        });
                        save_reminders(&guard);
                    }
                    e.set_text("");
                    rebuild_reminders_list(&list_e, &st_e);
                });
            }
            card.append(&entry);
            rebuild_reminders_list(&list, &items_state);
            {
                let st_sync = Rc::clone(&items_state);
                let list_sync = list.clone();
                register_reminder_listener(
                    list.downgrade(),
                    Rc::new(move || {
                        let next = load_reminders();
                        let changed = {
                            let mut guard = st_sync.borrow_mut();
                            if *guard != next {
                                *guard = next;
                                true
                            } else {
                                false
                            }
                        };
                        if changed {
                            rebuild_reminders_list(&list_sync, &st_sync);
                        }
                    }),
                );
            }
        }
        "photos" => {
            card.add_css_class("ringo-widget-photos");
            let photos_dir = load_photos_dir();
            let images: Vec<PathBuf> = fs::read_dir(&photos_dir)
                .ok()
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_file()
                                && p.extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|ext| {
                                        matches!(
                                            ext.to_ascii_lowercase().as_str(),
                                            "jpg" | "jpeg" | "png" | "webp"
                                        )
                                    })
                        })
                        .take(40)
                        .collect()
                })
                .unwrap_or_default();

            if images.is_empty() {
                let title = gtk::Label::new(Some("写真"));
                title.add_css_class("ringo-widget-title");
                if is_pixel {
                    title.set_halign(gtk::Align::Center);
                    title.set_xalign(0.5);
                } else {
                    title.set_xalign(0.0);
                }
                let ic: gtk::Widget = if is_pixel {
                    pixel_widgets::build_pixel_photo_icon(Rc::clone(&render_style)).upcast()
                } else {
                    let img = gtk::Image::from_icon_name("emblem-photos-symbolic");
                    img.set_pixel_size(36);
                    img.set_vexpand(true);
                    img.upcast()
                };
                let hint = gtk::Label::new(Some("Pictures に画像なし"));
                hint.add_css_class("ringo-widget-caption");
                card.append(&title);
                card.append(&ic);
                card.append(&hint);
            } else {
                let load_scaled_photo_texture = |path: &std::path::Path| -> Option<gdk::Texture> {
                    let pb = gdk_pixbuf::Pixbuf::from_file_at_scale(path, 480, 480, true).ok()?;
                    let tex = gdk::Texture::for_pixbuf(&pb);
                    drop(pb);
                    crate::glass::trim_process_heap();
                    Some(tex)
                };
                let pic = gtk::Picture::new();
                pic.set_content_fit(gtk::ContentFit::Cover);
                pic.set_hexpand(true);
                pic.set_vexpand(true);
                if let Some(tex) = load_scaled_photo_texture(&images[0]) {
                    pic.set_paintable(Some(&tex));
                } else {
                    pic.set_filename(Some(&images[0]));
                }
                card.set_spacing(0);
                card.append(&pic);

                if images.len() > 1 {
                    let wp = pic.downgrade();
                    let mut idx = 0usize;
                    glib::timeout_add_seconds_local(30, move || {
                        let Some(p) = wp.upgrade() else {
                            return glib::ControlFlow::Break;
                        };
                        idx = (idx + 1) % images.len();
                        if let Some(tex) = load_scaled_photo_texture(&images[idx]) {
                            p.set_paintable(Some(&tex));
                        } else {
                            p.set_filename(Some(&images[idx]));
                        }
                        glib::ControlFlow::Continue
                    });
                }
            }
        }
        "battery" => {
            card.add_css_class("ringo-widget-battery");
            let title = gtk::Label::new(Some("バッテリー"));
            title.add_css_class("ringo-widget-title");
            if is_pixel {
                title.set_halign(gtk::Align::Center);
                title.set_xalign(0.5);
            } else {
                title.set_xalign(0.0);
            }
            card.append(&title);

            let rows = gtk::Box::new(gtk::Orientation::Vertical, 6);
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            card.append(&rows);

            populate_battery_rows(&rows, &render_style);
            let wr = rows.downgrade();
            let rs_bat = Rc::clone(&render_style);
            let mut last_rev = sysinfo::telemetry_revision();
            let mut last_bat_state = sysinfo::snapshot().batteries;
            glib::timeout_add_seconds_local(5, move || {
                let Some(r) = wr.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if is_desktop_occluded() || sysinfo::is_screen_locked() {
                    return glib::ControlFlow::Continue;
                }
                let rev = sysinfo::telemetry_revision();
                if rev != last_rev {
                    last_rev = rev;
                    let cur = sysinfo::snapshot().batteries;
                    if cur != last_bat_state {
                        last_bat_state = cur;
                        populate_battery_rows(&r, &rs_bat);
                    }
                }
                glib::ControlFlow::Continue
            });
        }
        "stocks" => {
            card.add_css_class("ringo-widget-stocks");
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            header.add_css_class("ringo-stock-header");

            let title = gtk::Label::new(Some("株価・市況"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            title.set_hexpand(true);
            header.append(&title);

            let live_btn = gtk::Button::new();
            live_btn.add_css_class("ringo-stock-live-btn");
            live_btn.set_has_frame(false);
            live_btn.set_valign(gtk::Align::Center);
            live_btn.set_cursor_from_name(Some("pointer"));
            live_btn.set_tooltip_text(Some("15秒ごとに自動更新・クリックで今すぐ更新"));

            let live_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            live_dot.add_css_class("ringo-stock-live-dot");
            live_dot.set_valign(gtk::Align::Center);
            let live_time = gtk::Label::new(Some("同期中…"));
            live_time.add_css_class("ringo-stock-live-time");
            live_box.append(&live_dot);
            live_box.append(&live_time);
            live_btn.set_child(Some(&live_box));
            live_btn.connect_clicked(|_| {
                crate::market::request_refresh_now();
            });
            header.append(&live_btn);
            card.append(&header);

            let (max_rows, show_details) = match item.size.as_str() {
                "large" => (6, true),
                "medium" => (3, true),
                _ => (2, false),
            };
            let rows = gtk::Box::new(
                gtk::Orientation::Vertical,
                if item.size == "large" { 6 } else { 4 },
            );
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            card.append(&rows);

            let all_syms = crate::market::sanitize_symbol_list(stock_symbols);
            let syms: Vec<String> = all_syms.iter().take(max_rows).cloned().collect();
            let mut lease = Some(crate::market::register_widget_lease(&all_syms));
            let init_snap = crate::market::snapshot();
            update_stock_card_ui(
                &rows,
                &live_dot,
                &live_time,
                &syms,
                show_details,
                &render_style,
                &init_snap,
            );

            let mut last_rev = init_snap.revision;
            let wr = rows.downgrade();
            let wd = live_dot.downgrade();
            let wt = live_time.downgrade();
            let rs_stocks = Rc::clone(&render_style);
            glib::timeout_add_local(Duration::from_millis(500), move || {
                let (Some(r), Some(d), Some(tl)) = (wr.upgrade(), wd.upgrade(), wt.upgrade()) else {
                    lease.take();
                    return glib::ControlFlow::Break;
                };
                if !r.is_mapped() {
                    return glib::ControlFlow::Continue;
                }
                let rev = crate::market::revision();
                if rev != last_rev {
                    last_rev = rev;
                    let snap = crate::market::snapshot();
                    update_stock_card_ui(&r, &d, &tl, &syms, show_details, &rs_stocks, &snap);
                }
                glib::ControlFlow::Continue
            });
        }
        "ai-quota" => {
            card.add_css_class("ringo-widget-ai-quota");
            if item.size == "large" {
                card.set_spacing(3);
            }
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            header.add_css_class("ringo-stock-header");
            header.add_css_class("ringo-aiq-header");

            let title_str = if item.size == "small" {
                "AI 利用枠"
            } else {
                "AI 残り利用枠"
            };
            let title = gtk::Label::new(Some(title_str));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            title.set_hexpand(true);
            header.append(&title);

            let live_btn = gtk::Button::new();
            live_btn.add_css_class("ringo-stock-live-btn");
            live_btn.set_has_frame(false);
            live_btn.set_valign(gtk::Align::Center);
            live_btn.set_cursor_from_name(Some("pointer"));
            live_btn.set_tooltip_text(Some("30秒ごとに自動更新・クリックで今すぐ更新"));

            let live_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            live_dot.add_css_class("ringo-stock-live-dot");
            live_dot.set_valign(gtk::Align::Center);
            let live_time = gtk::Label::new(Some("同期中…"));
            live_time.add_css_class("ringo-stock-live-time");
            live_box.append(&live_dot);
            live_box.append(&live_time);
            live_btn.set_child(Some(&live_box));
            live_btn.connect_clicked(|_| {
                crate::ai_quota::request_refresh_now();
            });
            header.append(&live_btn);
            card.append(&header);

            let rows = gtk::Box::new(
                gtk::Orientation::Vertical,
                if item.size == "large" { 4 } else { 5 },
            );
            rows.set_vexpand(true);
            rows.set_valign(gtk::Align::Center);
            card.append(&rows);

            let mut lease = Some(crate::ai_quota::register_widget_lease());
            let init_snap = crate::ai_quota::snapshot();
            update_ai_quota_card_ui(
                &rows,
                &live_dot,
                &live_time,
                &item.size,
                &render_style,
                &init_snap,
            );

            let mut last_rev = init_snap.revision;
            let mut sub_ticks: u32 = 0;
            let mut last_reset_refresh = std::time::Instant::now();
            let mut tracked_next_reset =
                ai_quota_earliest_future_reset(&init_snap, Utc::now());
            let wr = rows.downgrade();
            let wd = live_dot.downgrade();
            let wt = live_time.downgrade();
            let sz_clone = item.size.clone();
            let rs_ai = Rc::clone(&render_style);
            glib::timeout_add_local(Duration::from_millis(500), move || {
                let (Some(r), Some(d), Some(tl)) = (wr.upgrade(), wd.upgrade(), wt.upgrade()) else {
                    lease.take();
                    return glib::ControlFlow::Break;
                };
                if !r.is_mapped() {
                    return glib::ControlFlow::Continue;
                }
                let rev = crate::ai_quota::revision();
                sub_ticks = sub_ticks.wrapping_add(1);
                if rev != last_rev {
                    last_rev = rev;
                    sub_ticks = 0;
                    let snap = crate::ai_quota::snapshot();
                    tracked_next_reset = ai_quota_earliest_future_reset(&snap, Utc::now());
                    update_ai_quota_card_ui(&r, &d, &tl, &sz_clone, &rs_ai, &snap);
                } else if sub_ticks >= 30 {
                    sub_ticks = 0;
                    let snap = crate::ai_quota::snapshot();
                    let now_utc = Utc::now();
                    if let Some(next_r) = tracked_next_reset {
                        if now_utc >= next_r
                            && last_reset_refresh.elapsed() >= Duration::from_secs(10)
                        {
                            last_reset_refresh = std::time::Instant::now();
                            tracked_next_reset = None;
                            crate::ai_quota::request_refresh_now();
                            return glib::ControlFlow::Continue;
                        }
                    }
                    if ai_quota_has_any_reset(&snap) {
                        update_ai_quota_card_ui(&r, &d, &tl, &sz_clone, &rs_ai, &snap);
                    }
                }
                glib::ControlFlow::Continue
            });
        }
        "app-launcher" => {
            launcher_handle = Some(crate::app_launcher_widget::build_app_launcher_card_content(
                item.id.clone(),
                monitor_name.to_string(),
                mon_origin,
                &card,
                Rc::clone(&pos),
                f64::from(w),
                f64::from(h),
                Rc::clone(&render_style),
                desktop.clone(),
                ipc.clone(),
                favorites.to_vec(),
            ));
        }
        "memory-graph" => {
            memory_graph_handle = Some(crate::memory_graph_widget::build_memory_graph_card_content(
                item.id.clone(),
                &card,
                f64::from(w),
                f64::from(h),
                Rc::clone(&render_style),
            ));
        }
        "ipod" => {
            crate::ipod_music_widget::build_ipod_card_content(
                item.id.clone(),
                &item.size,
                &card,
                f64::from(w),
                f64::from(h),
                Rc::clone(&render_style),
            );
        }
        "screen-time" => {
            crate::screen_time_widget::populate_screen_time_widget_card(
                &card,
                &item.size,
                Rc::clone(&render_style),
            );
        }
        _ => {
            let title = gtk::Label::new(Some("ウィジェット"));
            title.add_css_class("ringo-widget-title");
            title.set_xalign(0.0);
            let icon = gtk::Image::from_icon_name("application-x-executable-symbolic");
            icon.set_pixel_size(36);
            icon.set_vexpand(true);
            card.append(&title);
            card.append(&icon);
        }
    }

    card.set_overflow(gtk::Overflow::Hidden);
    let frame = gtk::Overlay::new();
    frame.add_css_class("ringo-widget-frame");
    if is_pixel {
        frame.add_css_class("pixel-art");
    }
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_size_request(w, h);
    frame.set_cursor_from_name(Some("grab"));
    frame.set_child(Some(&backdrop));
    frame.add_overlay(&card);
    if is_freely_resizable_widget(&item.kind) {
        frame.set_measure_overlay(&card, false);
        frame.set_clip_overlay(&card, true);
    } else {
        frame.set_measure_overlay(&card, true);
        if item.kind == "calendar"
            || item.kind == "ai-quota"
            || item.kind == "ipod"
            || item.kind == "screen-time"
        {
            frame.set_clip_overlay(&card, true);
        }
    }

    if is_freely_resizable_widget(&item.kind) {
        for edge in [ResizeEdge::N, ResizeEdge::S, ResizeEdge::W, ResizeEdge::E] {
            let strip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            strip.add_css_class("ringo-widget-resize-handle");
            strip.add_css_class("ringo-widget-resize-edge");
            strip.add_css_class(edge.css_class());
            strip.set_cursor_from_name(Some(edge.cursor_name()));
            strip.set_tooltip_text(Some("ドラッグして枠の大きさを変更（Shift でグリッド吸着）"));
            match edge {
                ResizeEdge::N | ResizeEdge::S => {
                    strip.set_halign(gtk::Align::Fill);
                    strip.set_valign(if edge == ResizeEdge::N {
                        gtk::Align::Start
                    } else {
                        gtk::Align::End
                    });
                    strip.set_size_request(-1, 8);
                    strip.set_margin_start(14);
                    strip.set_margin_end(14);
                }
                ResizeEdge::W | ResizeEdge::E => {
                    strip.set_halign(if edge == ResizeEdge::W {
                        gtk::Align::Start
                    } else {
                        gtk::Align::End
                    });
                    strip.set_valign(gtk::Align::Fill);
                    strip.set_size_request(8, -1);
                    strip.set_margin_top(14);
                    strip.set_margin_bottom(14);
                }
                _ => {}
            }
            frame.add_overlay(&strip);
            frame.set_measure_overlay(&strip, false);
        }

        for corner in [ResizeEdge::NW, ResizeEdge::NE, ResizeEdge::SW, ResizeEdge::SE] {
            let grip = GpuResizeGripWidget::new(corner, Rc::clone(&render_style));
            frame.add_overlay(&grip);
            frame.set_measure_overlay(&grip, false);
        }
    }

    (frame, card, backdrop, launcher_handle, memory_graph_handle)
}

fn rebuild_reminders_list(list: &gtk::Box, state: &Rc<RefCell<Vec<ReminderEntry>>>) {
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let snapshot = state.borrow().clone();
    for (idx, item) in snapshot.iter().enumerate() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let chk = gtk::CheckButton::with_label(&item.text);
        chk.set_active(item.done);
        chk.set_hexpand(true);
        chk.add_css_class("ringo-widget-check");
        if item.done {
            chk.add_css_class("done");
        }
        let st_t = Rc::clone(state);
        chk.connect_toggled(move |b| {
            let active = b.is_active();
            if active {
                b.add_css_class("done");
            } else {
                b.remove_css_class("done");
            }
            let Ok(mut guard) = st_t.try_borrow_mut() else {
                return;
            };
            if let Some(target) = guard.get_mut(idx) {
                target.done = active;
                save_reminders(&guard);
            }
        });

        let rm = gtk::Button::from_icon_name("window-close-symbolic");
        rm.set_has_frame(false);
        let st_r = Rc::clone(state);
        let list_r = list.clone();
        rm.connect_clicked(move |_| {
            let removed = {
                let Ok(mut guard) = st_r.try_borrow_mut() else {
                    return;
                };
                if idx < guard.len() {
                    guard.remove(idx);
                    save_reminders(&guard);
                    true
                } else {
                    false
                }
            };
            if removed {
                rebuild_reminders_list(&list_r, &st_r);
            }
        });

        row.append(&chk);
        row.append(&rm);
        list.append(&row);
    }
}

fn populate_battery_rows(rows: &gtk::Box, render_style: &Rc<Cell<WidgetRenderStyle>>) {
    while let Some(c) = rows.first_child() {
        rows.remove(&c);
    }
    let is_pixel = render_style.get().pixel_art;
    let bats = sysinfo::snapshot().batteries;
    if bats.is_empty() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let ic: gtk::Widget = if is_pixel {
            pixel_widgets::build_pixel_ac_icon(Rc::clone(render_style)).upcast()
        } else {
            let img = gtk::Image::from_icon_name("ac-adapter-symbolic");
            img.set_pixel_size(22);
            img.set_valign(gtk::Align::Center);
            img.upcast()
        };
        let lbl = gtk::Label::new(Some("AC 電源接続中\n(デスクトップ)"));
        lbl.add_css_class("ringo-widget-caption");
        lbl.set_xalign(0.0);
        row.append(&ic);
        row.append(&lbl);
        rows.append(&row);
        return;
    }
    for b in bats.iter().take(3) {
        let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let ic: gtk::Widget = if is_pixel {
            pixel_widgets::build_pixel_battery_mini_icon(b.charging, Rc::clone(render_style))
                .upcast()
        } else {
            let img = gtk::Image::from_icon_name(&b.icon_name);
            img.set_pixel_size(15);
            img.set_valign(gtk::Align::Center);
            img.upcast()
        };
        let name = gtk::Label::new(Some(&b.name));
        name.add_css_class("ringo-widget-world-city");
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(pango::EllipsizeMode::End);
        let pct = gtk::Label::new(Some(&format!(
            "{:.0}%{}",
            b.percentage.round(),
            if b.charging { " ⚡" } else { "" }
        )));
        pct.add_css_class("ringo-widget-caption");
        top.append(&ic);
        top.append(&name);
        top.append(&pct);

        let bar: gtk::Widget = if is_pixel {
            pixel_widgets::build_pixel_battery_bar(
                b.percentage,
                b.charging,
                Rc::clone(render_style),
            )
            .upcast()
        } else {
            let pb = gtk::ProgressBar::new();
            pb.add_css_class("ringo-osd-bar");
            pb.set_fraction((b.percentage / 100.0).clamp(0.0, 1.0));
            pb.upcast()
        };
        col.append(&top);
        col.append(&bar);
        rows.append(&col);
    }
}

fn sync_status_dot_and_label(
    live_dot: &gtk::Box,
    live_time: &gtk::Label,
    active_cls: &str,
    text: &str,
) {
    for cls in ["live", "syncing", "offline"] {
        if cls == active_cls {
            if !live_dot.has_css_class(cls) {
                live_dot.add_css_class(cls);
            }
        } else if live_dot.has_css_class(cls) {
            live_dot.remove_css_class(cls);
        }
    }
    if live_time.text().as_str() != text {
        live_time.set_text(text);
    }
}

fn update_stock_card_ui(
    rows: &gtk::Box,
    live_dot: &gtk::Box,
    live_time: &gtk::Label,
    symbols: &[String],
    show_details: bool,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
    snap: &crate::market::MarketSnapshot,
) {
    let fmt = if show_details { "%H:%M:%S" } else { "%H:%M" };
    let (cls, label) = if snap.fetching {
        (
            "syncing",
            snap.last_updated
                .map(|t| t.format(fmt).to_string())
                .unwrap_or_else(|| "同期中…".to_string()),
        )
    } else if snap.last_error {
        (
            "offline",
            snap.last_updated
                .map(|t| t.format(fmt).to_string())
                .unwrap_or_else(|| "オフライン".to_string()),
        )
    } else if let Some(t) = snap.last_updated {
        ("live", t.format(fmt).to_string())
    } else {
        ("syncing", "同期中…".to_string())
    };
    sync_status_dot_and_label(live_dot, live_time, cls, &label);

    populate_stock_rows(rows, symbols, snap, show_details, render_style);
}

pub(crate) fn populate_stock_rows(
    rows: &gtk::Box,
    symbols: &[String],
    snap: &crate::market::MarketSnapshot,
    show_details: bool,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
) {
    while let Some(c) = rows.first_child() {
        rows.remove(&c);
    }
    let any_quote = symbols.iter().any(|s| snap.quotes.contains_key(s));
    if symbols.is_empty() || (!any_quote && snap.last_error && !snap.fetching) {
        let off = gtk::Label::new(Some("市況データ未取得"));
        off.add_css_class("ringo-widget-caption");
        off.set_xalign(0.0);
        rows.append(&off);
        return;
    }

    let is_pixel = render_style.get().pixel_art;
    let compact = !show_details;
    for sym in symbols {
        let (card_name, sub_name, cat) = crate::market::display_labels_for(sym);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, if show_details { 8 } else { 6 });
        row.add_css_class("ringo-stock-row");

        let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
        left.set_hexpand(true);
        left.set_valign(gtk::Align::Center);

        let name_lbl = gtk::Label::new(Some(&card_name));
        name_lbl.add_css_class("ringo-widget-world-city");
        name_lbl.add_css_class("ringo-stock-name");
        name_lbl.set_xalign(0.0);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        left.append(&name_lbl);

        if show_details {
            let sub_lbl = gtk::Label::new(Some(&format!("{} · {sub_name}", cat.short_tag())));
            sub_lbl.add_css_class("ringo-stock-sub");
            sub_lbl.set_xalign(0.0);
            sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
            left.append(&sub_lbl);
        }
        row.append(&left);

        if let Some(q) = snap.quotes.get(sym) {
            if show_details && q.series.len() >= 2 {
                if is_pixel {
                    let spark = pixel_widgets::build_pixel_sparkline(
                        q.series.clone(),
                        q.change_pct >= 0.0,
                        Rc::clone(render_style),
                    );
                    spark.set_valign(gtk::Align::Center);
                    row.append(&spark);
                } else {
                    let spark = gtk::DrawingArea::new();
                    spark.set_content_width(72);
                    spark.set_content_height(22);
                    spark.set_valign(gtk::Align::Center);
                    let pts = q.series.clone();
                    let up = q.change_pct >= 0.0;
                    spark.set_draw_func(move |_, cr, w, h| {
                        let min_v = pts.iter().copied().fold(f64::INFINITY, f64::min);
                        let max_v = pts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                        let raw_span = max_v - min_v;
                        if up {
                            cr.set_source_rgba(0.19, 0.82, 0.35, 0.95);
                        } else {
                            cr.set_source_rgba(1.0, 0.27, 0.23, 0.95);
                        }
                        cr.set_line_width(1.6);
                        let n = (pts.len() - 1).max(1) as f64;
                        for (i, &v) in pts.iter().enumerate() {
                            let x = (i as f64 / n) * (w as f64 - 2.0) + 1.0;
                            let y = if raw_span < 1e-9 {
                                (h as f64) * 0.5
                            } else {
                                (1.0 - (v - min_v) / raw_span) * (h as f64 - 4.0) + 2.0
                            };
                            if i == 0 {
                                cr.move_to(x, y);
                            } else {
                                cr.line_to(x, y);
                            }
                        }
                        let _ = cr.stroke();
                    });
                    row.append(&spark);
                }
            }

            let right = gtk::Box::new(gtk::Orientation::Vertical, 0);
            right.set_halign(gtk::Align::End);
            right.set_valign(gtk::Align::Center);

            let price_str = crate::market::format_market_price(sym, q.price, compact);
            let price = gtk::Label::new(Some(&price_str));
            price.add_css_class("ringo-stock-price");
            match q.tick_dir {
                crate::market::PriceTickDir::Up => price.add_css_class("tick-up"),
                crate::market::PriceTickDir::Down => price.add_css_class("tick-down"),
                crate::market::PriceTickDir::Flat => {}
            }
            price.set_xalign(1.0);

            let pct_str = crate::market::format_change_pct(q.change_pct);
            let pct = gtk::Label::new(Some(&pct_str));
            if q.change_pct > 0.0049 {
                pct.add_css_class("ringo-stock-up");
            } else if q.change_pct < -0.0049 {
                pct.add_css_class("ringo-stock-down");
            } else {
                pct.add_css_class("ringo-stock-flat");
            }
            pct.set_xalign(1.0);
            right.append(&price);
            right.append(&pct);
            row.append(&right);

            let mkt_time_txt = q
                .market_time
                .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
                .map(|dt| {
                    format!(
                        " · 市場時刻 {}",
                        dt.with_timezone(&Local).format("%H:%M:%S")
                    )
                })
                .unwrap_or_default();
            row.set_tooltip_text(Some(&format!(
                "{card_name} ({}) — {price_str} ({pct_str})\n取得 {}{}",
                q.symbol,
                q.fetched_at.format("%H:%M:%S"),
                mkt_time_txt
            )));
        } else {
            let ph_text = if snap.fetching { "取得中…" } else { "—" };
            let ph = gtk::Label::new(Some(ph_text));
            ph.add_css_class("ringo-widget-caption");
            ph.set_xalign(1.0);
            ph.set_valign(gtk::Align::Center);
            row.append(&ph);
        }

        rows.append(&row);
    }
}

fn ai_quota_earliest_future_reset(
    snap: &crate::ai_quota::AiQuotaSnapshot,
    now: chrono::DateTime<Utc>,
) -> Option<chrono::DateTime<Utc>> {
    let mut earliest: Option<chrono::DateTime<Utc>> = None;
    for id in &snap.selected_agents {
        if let Some(info) = snap.entries.get(id) {
            if let crate::ai_quota::AgentQuotaStatus::Active {
                primary, secondary, ..
            } = &info.status
            {
                for b in std::iter::once(primary).chain(secondary.iter()) {
                    if let Some(rt) = b.reset_at {
                        if rt > now && earliest.is_none_or(|cur| rt < cur) {
                            earliest = Some(rt);
                        }
                    }
                }
            }
        }
    }
    earliest
}

fn ai_quota_has_any_reset(snap: &crate::ai_quota::AiQuotaSnapshot) -> bool {
    snap.selected_agents.iter().any(|id| {
        snap.entries.get(id).is_some_and(|info| {
            matches!(
                &info.status,
                crate::ai_quota::AgentQuotaStatus::Active { primary, secondary, .. }
                if primary.reset_at.is_some() || secondary.as_ref().is_some_and(|s| s.reset_at.is_some())
            )
        })
    })
}

fn build_liquid_quota_bar(
    remaining_pct: f64,
    unlimited: bool,
    compact: bool,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    let bar_h = if compact { 6 } else { 7 };
    area.set_content_height(bar_h);
    area.set_hexpand(true);
    area.set_valign(gtk::Align::Center);

    let pct = if unlimited {
        100.0
    } else if remaining_pct.is_finite() {
        remaining_pct.clamp(0.0, 100.0)
    } else {
        0.0
    };

    area.set_draw_func(move |_da, cr, w, h| {
        let wf = w as f64;
        let hf = h as f64;
        if wf < 8.0 || hf < 4.0 {
            return;
        }
        let st = render_style.get();
        let is_light = st.mode == ringo_ipc::AppearanceMode::Light;
        let bh = (bar_h as f64).min(hf);
        let y0 = (hf - bh) * 0.5;
        let r = bh * 0.5;

        let _ = cr.save();
        if is_light {
            let a = if st.high_contrast { 0.24 } else { 0.13 };
            cr.set_source_rgba(0.0, 0.0, 0.0, a);
        } else {
            let a = if st.high_contrast { 0.30 } else { 0.16 };
            cr.set_source_rgba(1.0, 1.0, 1.0, a);
        }
        crate::glass::rounded_rect_path(cr, 0.0, y0, wf, bh, r);
        let _ = cr.fill();

        let fill_w = if unlimited {
            wf
        } else if pct <= 0.0 {
            0.0
        } else {
            (wf * (pct / 100.0)).max(bh).min(wf)
        };
        if fill_w > 0.5 {
            let (fr, fg, fb) = if unlimited {
                (
                    f64::from(st.accent_rgb[0]) / 255.0,
                    f64::from(st.accent_rgb[1]) / 255.0,
                    f64::from(st.accent_rgb[2]) / 255.0,
                )
            } else if pct >= 50.0 {
                if is_light {
                    (0.14, 0.72, 0.31)
                } else {
                    (0.19, 0.82, 0.35)
                }
            } else if pct >= 20.0 {
                if is_light {
                    (0.88, 0.52, 0.02)
                } else {
                    (1.00, 0.62, 0.04)
                }
            } else if is_light {
                (0.86, 0.21, 0.18)
            } else {
                (1.00, 0.27, 0.23)
            };
            cr.set_source_rgba(fr, fg, fb, 0.96);
            crate::glass::rounded_rect_path(cr, 0.0, y0, fill_w, bh, r);
            let _ = cr.fill();

            if fill_w > 4.0 && bh >= 5.0 {
                cr.set_source_rgba(1.0, 1.0, 1.0, if is_light { 0.28 } else { 0.22 });
                crate::glass::rounded_rect_path(cr, 1.0, y0 + 0.5, fill_w - 2.0, 1.5, 0.75);
                let _ = cr.fill();
            }
        }
        let _ = cr.restore();
    });

    area
}

pub(crate) fn build_quota_bar_widget(
    remaining_pct: f64,
    unlimited: bool,
    compact: bool,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
) -> gtk::Widget {
    if render_style.get().pixel_art {
        pixel_widgets::build_pixel_quota_bar(
            remaining_pct,
            unlimited,
            compact,
            Rc::clone(render_style),
        )
        .upcast()
    } else {
        build_liquid_quota_bar(remaining_pct, unlimited, compact, Rc::clone(render_style)).upcast()
    }
}

pub(crate) fn build_agent_badge_widget(
    agent_id: &str,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
) -> gtk::Widget {
    if render_style.get().pixel_art {
        pixel_widgets::build_pixel_agent_badge(agent_id, Rc::clone(render_style)).upcast()
    } else {
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("ringo-aiq-dot");
        let cls = match agent_id {
            "antigravity-gemini" => "agy-gem",
            "antigravity-3p" => "agy-3p",
            "codex" => "codex",
            "claude-code" => "claude",
            "opencode" => "opencode",
            _ => "opencode",
        };
        dot.add_css_class(cls);
        dot.set_valign(gtk::Align::Center);
        dot.upcast()
    }
}

fn build_ai_quota_tooltip(
    agent_id: &str,
    info: Option<&crate::ai_quota::AgentQuotaInfo>,
    now_utc: chrono::DateTime<Utc>,
) -> String {
    let (name, sub, _) = crate::ai_quota::display_labels_for(agent_id);
    let Some(info) = info else {
        return format!("{name} ({sub})\n状態取得中…");
    };
    let mut lines = vec![format!("{name} ({sub})")];
    match &info.status {
        crate::ai_quota::AgentQuotaStatus::Active {
            primary,
            secondary,
            plan,
            credits_note,
            detail_note,
            is_estimate,
            stale,
        } => {
            if let Some(p) = plan {
                lines.push(format!("プラン: {p}"));
            }
            for b in std::iter::once(primary).chain(secondary.iter()) {
                let used = (100.0 - b.remaining_pct).clamp(0.0, 100.0);
                let mut row = format!(
                    "{}: 残り {:.1}% (使用 {:.1}%)",
                    b.label, b.remaining_pct, used
                );
                if let Some(rt) = b.reset_at {
                    let local_dt = rt.with_timezone(&Local);
                    let cd = crate::ai_quota::format_reset_countdown(rt, now_utc);
                    row.push_str(&format!(
                        " · リセット {} ({cd})",
                        local_dt.format("%m/%d %H:%M")
                    ));
                }
                lines.push(row);
            }
            if let Some(c) = credits_note {
                lines.push(c.clone());
            }
            if let Some(d) = detail_note {
                lines.push(d.clone());
            }
            if *is_estimate {
                lines.push("※ ローカル推定値".to_string());
            }
            if *stale {
                lines.push("※ 取得エラーのため前回値を表示".to_string());
            }
        }
        crate::ai_quota::AgentQuotaStatus::Unlimited { label, detail, .. } => {
            lines.push(format!("{label} — {detail}"));
        }
        crate::ai_quota::AgentQuotaStatus::Informational { summary } => {
            lines.push(summary.clone());
        }
        crate::ai_quota::AgentQuotaStatus::Idle { plan, detail } => {
            if let Some(p) = plan {
                lines.push(format!("プラン: {p}"));
            }
            lines.push(detail.clone());
        }
        crate::ai_quota::AgentQuotaStatus::NotLoggedIn { hint } => {
            lines.push(format!("未ログイン — 端末で `{hint}` を実行してください"));
        }
        crate::ai_quota::AgentQuotaStatus::NotInstalled => {
            lines.push("CLI がインストールされていません".to_string());
        }
        crate::ai_quota::AgentQuotaStatus::Error { message } => {
            lines.push(format!("取得エラー: {message}"));
        }
    }
    lines.push(format!("取得 {}", info.fetched_at.format("%H:%M:%S")));
    lines.join("\n")
}

fn make_aiq_status_pill(text: &str, tone: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.add_css_class("ringo-aiq-status-pill");
    if !tone.is_empty() {
        lbl.add_css_class(tone);
    }
    lbl.set_valign(gtk::Align::Center);
    lbl.set_xalign(1.0);
    lbl
}

fn update_ai_quota_card_ui(
    rows: &gtk::Box,
    live_dot: &gtk::Box,
    live_time: &gtk::Label,
    size: &str,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
    snap: &crate::ai_quota::AiQuotaSnapshot,
) {
    let fmt = if size == "small" { "%H:%M" } else { "%H:%M:%S" };
    let (cls, label) = if snap.fetching {
        (
            "syncing",
            snap.last_updated
                .map(|t| t.format(fmt).to_string())
                .unwrap_or_else(|| "同期中…".to_string()),
        )
    } else if snap.any_error && snap.last_updated.is_none() {
        ("offline", "エラー".to_string())
    } else if let Some(t) = snap.last_updated {
        (
            if snap.any_error { "syncing" } else { "live" },
            t.format(fmt).to_string(),
        )
    } else {
        ("syncing", "同期中…".to_string())
    };
    sync_status_dot_and_label(live_dot, live_time, cls, &label);

    populate_ai_quota_rows(rows, size, snap, render_style);
}

pub(crate) fn populate_ai_quota_rows(
    rows: &gtk::Box,
    size: &str,
    snap: &crate::ai_quota::AiQuotaSnapshot,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
) {
    while let Some(c) = rows.first_child() {
        rows.remove(&c);
    }

    let max_agents = match size {
        "large" => 5,
        "medium" => 3,
        _ => 2,
    };
    let agents: Vec<&String> = snap.selected_agents.iter().take(max_agents).collect();
    if agents.is_empty() {
        let empty = gtk::Label::new(Some("エージェント未選択"));
        empty.add_css_class("ringo-widget-caption");
        empty.set_xalign(0.0);
        rows.append(&empty);
        return;
    }

    let now_utc = Utc::now();
    let dense = size == "large" && agents.len() >= 5;
    rows.set_spacing(match size {
        "large" => if dense { 3 } else { 4 },
        "medium" => 4,
        _ => 6,
    });

    for id in agents {
        let spec = crate::ai_quota::find_agent(id);
        let info = snap.entries.get(id.as_str());
        let tooltip = build_ai_quota_tooltip(id, info, now_utc);

        match size {
            "small" => {
                let item_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
                item_box.add_css_class("ringo-aiq-row");

                let top = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let name_txt = spec.map(|s| s.short_name).unwrap_or(id.as_str());
                let name_lbl = gtk::Label::new(Some(name_txt));
                name_lbl.add_css_class("ringo-aiq-name");
                name_lbl.add_css_class("small");
                name_lbl.set_xalign(0.0);
                name_lbl.set_hexpand(true);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);
                top.append(&name_lbl);

                let (bar_pct, bar_unlimited) = match info.map(|i| &i.status) {
                    Some(crate::ai_quota::AgentQuotaStatus::Active {
                        primary,
                        secondary,
                        stale,
                        ..
                    }) => {
                        let tight = crate::ai_quota::tightest_bucket(primary, secondary.as_ref());
                        let tag = gtk::Label::new(Some(&tight.short_tag));
                        tag.add_css_class("ringo-aiq-tag");
                        top.append(&tag);

                        let pct_txt = if *stale {
                            format!("~{:.0}%", tight.remaining_pct)
                        } else {
                            format!("{:.0}%", tight.remaining_pct)
                        };
                        let pct = gtk::Label::new(Some(&pct_txt));
                        pct.add_css_class("ringo-aiq-pct");
                        pct.add_css_class(
                            crate::ai_quota::QuotaTier::from_remaining_pct(tight.remaining_pct)
                                .css_class(),
                        );
                        pct.set_xalign(1.0);
                        top.append(&pct);
                        (tight.remaining_pct, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Unlimited { .. }) => {
                        let inf = gtk::Label::new(Some("∞"));
                        inf.add_css_class("ringo-aiq-pct");
                        inf.add_css_class("unlimited");
                        top.append(&inf);
                        (100.0, true)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Informational { .. }) => {
                        top.append(&make_aiq_status_pill("共有", ""));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Idle { .. }) => {
                        top.append(&make_aiq_status_pill("待機", ""));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::NotLoggedIn { .. }) => {
                        top.append(&make_aiq_status_pill("未接続", "warn"));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::NotInstalled) => {
                        top.append(&make_aiq_status_pill("未導入", ""));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Error { .. }) => {
                        top.append(&make_aiq_status_pill("エラー", "crit"));
                        (0.0, false)
                    }
                    None => {
                        let ph = gtk::Label::new(Some(if snap.fetching { "…" } else { "—" }));
                        ph.add_css_class("ringo-widget-caption");
                        top.append(&ph);
                        (0.0, false)
                    }
                };

                item_box.append(&top);
                item_box.append(&build_quota_bar_widget(
                    bar_pct,
                    bar_unlimited,
                    true,
                    render_style,
                ));
                item_box.set_tooltip_text(Some(&tooltip));
                rows.append(&item_box);
            }
            "medium" => {
                let item_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
                item_box.add_css_class("ringo-aiq-row");

                let top = gtk::Box::new(gtk::Orientation::Horizontal, 5);
                top.append(&build_agent_badge_widget(id, render_style));

                let name_txt = spec.map(|s| s.name).unwrap_or(id.as_str());
                let name_lbl = gtk::Label::new(Some(name_txt));
                name_lbl.add_css_class("ringo-aiq-name");
                name_lbl.set_xalign(0.0);
                name_lbl.set_hexpand(true);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);
                top.append(&name_lbl);

                let (bar_pct, bar_unlimited) = match info.map(|i| &i.status) {
                    Some(crate::ai_quota::AgentQuotaStatus::Active {
                        primary,
                        secondary,
                        is_estimate,
                        stale,
                        ..
                    }) => {
                        if let Some(sec) = secondary {
                            let sec_lbl = gtk::Label::new(Some(&format!(
                                "{}{:.0}%",
                                sec.short_tag, sec.remaining_pct
                            )));
                            sec_lbl.add_css_class("ringo-aiq-tag");
                            let sec_tier =
                                crate::ai_quota::QuotaTier::from_remaining_pct(sec.remaining_pct);
                            if sec_tier != crate::ai_quota::QuotaTier::Healthy {
                                sec_lbl.add_css_class(sec_tier.css_class());
                            }
                            top.append(&sec_lbl);
                        } else {
                            let win_lbl = gtk::Label::new(Some(&primary.short_tag));
                            win_lbl.add_css_class("ringo-aiq-tag");
                            top.append(&win_lbl);
                        }

                        if let Some(rt) =
                            primary.reset_at.or_else(|| secondary.as_ref().and_then(|s| s.reset_at))
                        {
                            let cd = gtk::Label::new(Some(&format!(
                                "↻{}",
                                crate::ai_quota::format_reset_countdown(rt, now_utc)
                            )));
                            cd.add_css_class("ringo-aiq-reset");
                            top.append(&cd);
                        }

                        let mut pct_txt = format!("{:.0}%", primary.remaining_pct);
                        if *stale || *is_estimate {
                            pct_txt.insert(0, '~');
                        }
                        let pct = gtk::Label::new(Some(&pct_txt));
                        pct.add_css_class("ringo-aiq-pct");
                        pct.add_css_class(
                            crate::ai_quota::QuotaTier::from_remaining_pct(primary.remaining_pct)
                                .css_class(),
                        );
                        pct.set_xalign(1.0);
                        top.append(&pct);
                        (primary.remaining_pct, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Unlimited { label, detail, .. }) => {
                        let sub = gtk::Label::new(Some(detail));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        top.append(&sub);
                        let inf = gtk::Label::new(Some(label));
                        inf.add_css_class("ringo-aiq-pct");
                        inf.add_css_class("unlimited");
                        top.append(&inf);
                        (100.0, true)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Informational { summary }) => {
                        let sub = gtk::Label::new(Some(summary));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        top.append(&sub);
                        top.append(&make_aiq_status_pill("情報", ""));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Idle { detail, .. }) => {
                        let sub = gtk::Label::new(Some(detail));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        top.append(&sub);
                        top.append(&make_aiq_status_pill("待機", ""));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::NotLoggedIn { hint }) => {
                        let sub = gtk::Label::new(Some(hint));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        top.append(&sub);
                        top.append(&make_aiq_status_pill("未ログイン", "warn"));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::NotInstalled) => {
                        top.append(&make_aiq_status_pill("未導入", ""));
                        (0.0, false)
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Error { message }) => {
                        let sub = gtk::Label::new(Some(message));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        top.append(&sub);
                        top.append(&make_aiq_status_pill("エラー", "crit"));
                        (0.0, false)
                    }
                    None => {
                        let ph = gtk::Label::new(Some(if snap.fetching { "取得中…" } else { "—" }));
                        ph.add_css_class("ringo-widget-caption");
                        top.append(&ph);
                        (0.0, false)
                    }
                };

                item_box.append(&top);
                item_box.append(&build_quota_bar_widget(
                    bar_pct,
                    bar_unlimited,
                    true,
                    render_style,
                ));
                item_box.set_tooltip_text(Some(&tooltip));
                rows.append(&item_box);
            }
            _ => {
                // "large" (352x352): structured tile with per-bucket bars & countdowns
                let tile = gtk::Box::new(gtk::Orientation::Vertical, if dense { 1 } else { 2 });
                tile.add_css_class("ringo-aiq-item");
                if dense {
                    tile.add_css_class("dense");
                }

                let top = gtk::Box::new(gtk::Orientation::Horizontal, 5);
                top.append(&build_agent_badge_widget(id, render_style));

                let name_txt = spec.map(|s| s.name).unwrap_or(id.as_str());
                let name_lbl = gtk::Label::new(Some(name_txt));
                name_lbl.add_css_class("ringo-aiq-name");
                name_lbl.set_xalign(0.0);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);
                top.append(&name_lbl);

                let tag_text = match info.map(|i| &i.status) {
                    Some(crate::ai_quota::AgentQuotaStatus::Active { plan: Some(p), .. })
                    | Some(crate::ai_quota::AgentQuotaStatus::Idle { plan: Some(p), .. }) => {
                        p.as_str()
                    }
                    _ => spec.map(|s| s.sub_label).unwrap_or(""),
                };
                if !tag_text.is_empty() {
                    let plan_lbl = gtk::Label::new(Some(tag_text));
                    plan_lbl.add_css_class("ringo-aiq-tag");
                    top.append(&plan_lbl);
                }

                let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                spacer.set_hexpand(true);
                top.append(&spacer);

                match info.map(|i| &i.status) {
                    Some(crate::ai_quota::AgentQuotaStatus::Active {
                        primary,
                        secondary,
                        credits_note,
                        detail_note,
                        is_estimate,
                        stale,
                        ..
                    }) => {
                        if *stale {
                            top.append(&make_aiq_status_pill("前回値", "warn"));
                        } else if *is_estimate {
                            top.append(&make_aiq_status_pill("推定", ""));
                        } else if let Some(note) = credits_note.as_ref().or(detail_note.as_ref()) {
                            let note_lbl = gtk::Label::new(Some(note));
                            note_lbl.add_css_class("ringo-aiq-sub");
                            note_lbl.set_ellipsize(pango::EllipsizeMode::End);
                            note_lbl.set_max_width_chars(22);
                            top.append(&note_lbl);
                        }
                        tile.append(&top);

                        for b in std::iter::once(primary).chain(secondary.iter()) {
                            let brow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                            let blbl = gtk::Label::new(Some(&b.label));
                            blbl.add_css_class("ringo-aiq-bucket-lbl");
                            blbl.set_xalign(0.0);
                            blbl.set_width_chars(5);
                            brow.append(&blbl);

                            brow.append(&build_quota_bar_widget(
                                b.remaining_pct,
                                false,
                                dense,
                                render_style,
                            ));

                            let pct = gtk::Label::new(Some(&format!("{:.0}%", b.remaining_pct)));
                            pct.add_css_class("ringo-aiq-pct");
                            pct.add_css_class(
                                crate::ai_quota::QuotaTier::from_remaining_pct(b.remaining_pct)
                                    .css_class(),
                            );
                            pct.set_xalign(1.0);
                            pct.set_width_chars(4);
                            brow.append(&pct);

                            let cd_txt = b
                                .reset_at
                                .map(|rt| {
                                    format!(
                                        "↻{}",
                                        crate::ai_quota::format_reset_countdown(rt, now_utc)
                                    )
                                })
                                .unwrap_or_else(|| "—".to_string());
                            let cd = gtk::Label::new(Some(&cd_txt));
                            cd.add_css_class("ringo-aiq-reset");
                            cd.set_xalign(1.0);
                            cd.set_width_chars(6);
                            brow.append(&cd);

                            tile.append(&brow);
                        }
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Unlimited { label, detail, .. }) => {
                        let inf = gtk::Label::new(Some(label));
                        inf.add_css_class("ringo-aiq-pct");
                        inf.add_css_class("unlimited");
                        top.append(&inf);
                        tile.append(&top);

                        let brow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                        let sub = gtk::Label::new(Some(detail));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_xalign(0.0);
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        brow.append(&sub);
                        brow.append(&build_quota_bar_widget(100.0, true, dense, render_style));
                        tile.append(&brow);
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Informational { summary }) => {
                        top.append(&make_aiq_status_pill("情報", ""));
                        tile.append(&top);
                        let sub = gtk::Label::new(Some(summary));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_xalign(0.0);
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        tile.append(&sub);
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Idle { detail, .. }) => {
                        top.append(&make_aiq_status_pill("待機中", ""));
                        tile.append(&top);
                        let sub = gtk::Label::new(Some(detail));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_xalign(0.0);
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        tile.append(&sub);
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::NotLoggedIn { hint }) => {
                        top.append(&make_aiq_status_pill("未ログイン", "warn"));
                        tile.append(&top);
                        let sub = gtk::Label::new(Some(&format!("端末で `{hint}` を実行")));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_xalign(0.0);
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        tile.append(&sub);
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::NotInstalled) => {
                        top.append(&make_aiq_status_pill("未導入", ""));
                        tile.append(&top);
                        let sub = gtk::Label::new(Some("CLI が見つかりません"));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_xalign(0.0);
                        tile.append(&sub);
                    }
                    Some(crate::ai_quota::AgentQuotaStatus::Error { message }) => {
                        top.append(&make_aiq_status_pill("エラー", "crit"));
                        tile.append(&top);
                        let sub = gtk::Label::new(Some(message));
                        sub.add_css_class("ringo-aiq-sub");
                        sub.set_xalign(0.0);
                        sub.set_ellipsize(pango::EllipsizeMode::End);
                        tile.append(&sub);
                    }
                    None => {
                        let ph = gtk::Label::new(Some(if snap.fetching { "取得中…" } else { "—" }));
                        ph.add_css_class("ringo-widget-caption");
                        top.append(&ph);
                        tile.append(&top);
                    }
                }

                tile.set_tooltip_text(Some(&tooltip));
                rows.append(&tile);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WeatherSnapshot {
    pub city: String,
    pub temp_c: f64,
    pub description: String,
    pub icon_name: String,
    pub apparent_temp_c: Option<f64>,
    pub humidity_pct: Option<u8>,
    pub wind_speed_ms: Option<f64>,
    pub temp_max_c: Option<f64>,
    pub temp_min_c: Option<f64>,
    pub precip_prob_pct: Option<u8>,
}

impl WeatherSnapshot {
    pub(crate) fn temp_text(&self) -> String {
        format!("{}°", self.temp_c.round() as i32)
    }

    pub(crate) fn range_summary(&self) -> String {
        let mut parts = Vec::with_capacity(2);
        if let (Some(hi), Some(lo)) = (self.temp_max_c, self.temp_min_c) {
            parts.push(format!(
                "最高 {}° / 最低 {}°",
                hi.round() as i32,
                lo.round() as i32
            ));
        }
        if let Some(p) = self.precip_prob_pct {
            parts.push(format!("降水 {p}%"));
        }
        parts.join("  ·  ")
    }

    pub(crate) fn detail_summary(&self) -> String {
        let mut parts = Vec::with_capacity(3);
        if let Some(a) = self.apparent_temp_c {
            parts.push(format!("体感 {}°", a.round() as i32));
        }
        if let Some(h) = self.humidity_pct {
            parts.push(format!("湿度 {h}%"));
        }
        if let Some(w) = self.wind_speed_ms {
            parts.push(format!("風 {w:.1}m/s"));
        }
        parts.join("  ·  ")
    }
}

pub(crate) fn weather_code_to_ja(code: i64) -> (&'static str, &'static str) {
    match code {
        0 => ("快晴", "weather-clear-symbolic"),
        1 | 2 => ("晴れ", "weather-few-clouds-symbolic"),
        3 => ("曇り", "weather-overcast-symbolic"),
        45 | 48 => ("霧", "weather-fog-symbolic"),
        51..=57 => ("霧雨", "weather-showers-scattered-symbolic"),
        61..=67 => ("雨", "weather-showers-symbolic"),
        71..=77 => ("雪", "weather-snow-symbolic"),
        80..=82 => ("にわか雨", "weather-showers-symbolic"),
        85 | 86 => ("雪にわか雨", "weather-snow-symbolic"),
        95..=99 => ("雷雨", "weather-storm-symbolic"),
        _ => ("不明", "weather-few-clouds-symbolic"),
    }
}

pub(crate) fn parse_open_meteo_weather(bytes: &[u8]) -> Option<WeatherSnapshot> {
    parse_open_meteo_weather_for(bytes, WeatherLocation::default().name.as_str())
}

pub(crate) fn parse_open_meteo_weather_for(
    bytes: &[u8],
    city: &str,
) -> Option<WeatherSnapshot> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let current = val.get("current")?;
    let temp_c = current
        .get("temperature_2m")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite())?;
    let code = current
        .get("weather_code")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let (desc, icon) = weather_code_to_ja(code);
    let apparent_temp_c = current
        .get("apparent_temperature")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite());
    let humidity_pct = current
        .get("relative_humidity_2m")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 100.0).round() as u8);
    let wind_speed_ms = current
        .get("wind_speed_10m")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0);

    let daily = val.get("daily");
    let first_f64 = |key: &str| {
        daily
            .and_then(|d| d.get(key))
            .and_then(|a| a.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
    };
    let temp_max_c = first_f64("temperature_2m_max");
    let temp_min_c = first_f64("temperature_2m_min");
    let precip_prob_pct = first_f64("precipitation_probability_max")
        .map(|v| v.clamp(0.0, 100.0).round() as u8);

    Some(WeatherSnapshot {
        city: city.to_string(),
        temp_c,
        description: desc.to_string(),
        icon_name: icon.to_string(),
        apparent_temp_c,
        humidity_pct,
        wind_speed_ms,
        temp_max_c,
        temp_min_c,
        precip_prob_pct,
    })
}

pub(crate) fn fetch_weather_detail(loc: &WeatherLocation) -> Option<WeatherSnapshot> {
    let url = open_meteo_forecast_url(loc);
    let out = Command::new("curl")
        .args(["-fsS", "--max-time", "5", &url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_open_meteo_weather_for(&out.stdout, &loc.name)
}

pub(crate) fn fetch_weather(loc: &WeatherLocation) -> Option<(String, String, String)> {
    fetch_weather_detail(loc).map(|w| (w.temp_text(), w.description, w.icon_name))
}

#[cfg(test)]
pub(crate) fn fetch_tokyo_weather_detail() -> Option<WeatherSnapshot> {
    fetch_weather_detail(&WeatherLocation::default())
}

#[cfg(test)]
pub(crate) fn fetch_tokyo_weather() -> Option<(String, String, String)> {
    fetch_weather(&WeatherLocation::default())
}

fn resize_edge_for_descendant(picked: &gtk::Widget, root: &gtk::Widget) -> Option<ResizeEdge> {
    let mut cur = Some(picked.clone());
    while let Some(w) = cur {
        if w == *root {
            return None;
        }
        if w.has_css_class("ringo-widget-resize-handle") {
            return ResizeEdge::from_widget(&w).or(Some(ResizeEdge::SE));
        }
        cur = w.parent();
    }
    None
}

fn is_interactive_descendant(picked: &gtk::Widget, root: &gtk::Widget) -> bool {
    let mut cur = Some(picked.clone());
    while let Some(w) = cur {
        if w == *root {
            return false;
        }
        if w.is::<gtk::Entry>()
            || w.is::<gtk::Text>()
            || w.is::<gtk::CheckButton>()
            || w.is::<gtk::Button>()
            || w.is::<gtk::Scrollbar>()
            || w.is::<gtk::Switch>()
            || w.is::<gtk::Scale>()
            || w.is::<gtk::Editable>()
            || w.has_css_class("ringo-launcher-interactive")
            || w.has_css_class("ringo-graph-interactive")
            || w.has_css_class("ringo-ipod-interactive")
            || w.has_css_class("ringo-widget-resize-handle")
        {
            return true;
        }
        cur = w.parent();
    }
    false
}

fn find_card_index_for_picked(cards: &[PlacedWidgetCard], picked: &gtk::Widget) -> Option<usize> {
    let mut cur = Some(picked.clone());
    while let Some(w) = cur {
        if let Some(idx) = cards
            .iter()
            .position(|c| *c.frame.upcast_ref::<gtk::Widget>() == w)
        {
            return Some(idx);
        }
        cur = w.parent();
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn start_widget_anim_tick(
    canvas: &gtk::Fixed,
    cards: &Rc<RefCell<Vec<PlacedWidgetCard>>>,
    drag_state: &Rc<RefCell<Option<ActiveWidgetDrag>>>,
    guide_state: &Rc<RefCell<DragGuideState>>,
    guide_area: &GpuWidgetGuideOverlay,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
    anim_tick_active: &Rc<Cell<bool>>,
    last_tick_us: &Rc<Cell<Option<i64>>>,
    monitor_name: &str,
    ipc: &IpcClient,
) {
    if anim_tick_active.get() {
        return;
    }
    anim_tick_active.set(true);
    last_tick_us.set(None);

    let weak_canvas = canvas.downgrade();
    let cards_c = Rc::clone(cards);
    let drag_c = Rc::clone(drag_state);
    let gs_c = Rc::clone(guide_state);
    let ga_c = guide_area.clone();
    let rs_c = Rc::clone(render_style);
    let active_flag = Rc::clone(anim_tick_active);
    let tick_us = Rc::clone(last_tick_us);
    let mon_name = monitor_name.to_string();
    let ipc_c = ipc.clone();

    canvas.add_tick_callback(move |cvs, clock| {
        if weak_canvas.upgrade().is_none() || !active_flag.get() {
            active_flag.set(false);
            tick_us.set(None);
            return glib::ControlFlow::Break;
        }
        let now_us = clock.frame_time();
        let prev_us = tick_us.replace(Some(now_us));
        let dt_s = match prev_us {
            Some(prev) => ((now_us - prev) as f64 / 1_000_000.0).clamp(1.0 / 240.0, 0.05),
            None => 1.0 / 60.0,
        };

        let active_drag_id: Option<String> = drag_c
            .try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|d| d.item.id.clone()));
        let anim_enabled = rs_c.get().enable_animations;

        let mut launcher_updates: Vec<(crate::app_launcher_widget::AppLauncherHandle, f64, f64, bool)> =
            Vec::new();
        let mut mgraph_updates: Vec<(crate::memory_graph_widget::MemoryGraphHandle, f64, f64, bool)> =
            Vec::new();
        let mut any_card_active = false;
        let mut launcher_settled = false;

        if let Ok(mut cards_ref) = cards_c.try_borrow_mut() {
            for card in cards_ref.iter_mut() {
                if !card.spring.active {
                    continue;
                }
                let still_going = card.spring.step(dt_s);
                let (cx, cy, cw, ch) = card.spring.current_rect();
                card.pos.set((cx, cy));
                cvs.move_(&card.frame, cx, cy);
                let iw = cw.round().max(1.0) as i32;
                let ih = ch.round().max(1.0) as i32;
                if iw != card.applied_w || ih != card.applied_h {
                    card.applied_w = iw;
                    card.applied_h = ih;
                    card.frame.set_size_request(iw, ih);
                    if !is_freely_resizable_widget(&card.kind) {
                        card.card_box.set_size_request(iw, ih);
                    }
                }
                card.backdrop.queue_draw();

                let is_dragged_card = active_drag_id.as_deref() == Some(card.id.as_str());
                let finished_resizing = !still_going && !is_dragged_card;
                if let Some(ref handle) = card.launcher {
                    launcher_updates.push((handle.clone(), cw, ch, finished_resizing));
                }
                if let Some(ref handle) = card.memory_graph {
                    mgraph_updates.push((handle.clone(), cw, ch, finished_resizing));
                }

                if still_going {
                    card.was_animating = true;
                    any_card_active = true;
                } else {
                    card.was_animating = false;
                    if !is_dragged_card {
                        card.frame.remove_css_class("resizing");
                        card.card_box.remove_css_class("resizing");
                        if card.kind == "app-launcher" {
                            launcher_settled = true;
                        }
                    }
                }
            }
        } else {
            return glib::ControlFlow::Continue;
        }

        // `cards_ref` is dropped here before touching `launcher` or `guide_state`.
        for (handle, cw, ch, finished_resizing) in launcher_updates {
            handle.set_frame_size(cw, ch, anim_enabled);
            if finished_resizing {
                handle.set_resizing(false);
            }
        }
        for (handle, cw, ch, finished_resizing) in mgraph_updates {
            handle.set_frame_size(cw, ch);
            if finished_resizing {
                handle.set_resizing(false);
            }
        }

        let mut guide_active = false;
        if let Ok(mut gs) = gs_c.try_borrow_mut() {
            if let Some(ref mut sp) = gs.guide_spring {
                if sp.active {
                    guide_active = sp.step(dt_s);
                    let (gx, gy, gw, gh) = sp.current_rect();
                    gs.snap_rect = Some((gx, gy, gw, gh));
                    if let Some(ref label) = gs.size_badge_label {
                        gs.size_badge = Some((gx, gy, gw, gh, label.clone()));
                    }
                    ga_c.queue_draw();
                }
            }
        }

        if launcher_settled {
            crate::app_launcher_widget::refresh_monitor_launcher_rects(&mon_name, &ipc_c);
        }

        if !any_card_active && !guide_active {
            active_flag.set(false);
            tick_us.set(None);
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

impl WidgetsWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        monitor_name: String,
        monitor_index: usize,
        is_primary: bool,
        mon_snap: Option<&MonitorSnapshot>,
        layout: &[WidgetItem],
        zones: &[String],
        stock_symbols: &[String],
        weather_location: &WeatherLocation,
        dock_fixed: bool,
        glass_cache: GlassBackdropCache,
        desktop: DesktopManager,
        ipc: IpcClient,
        render_style: WidgetRenderStyle,
    ) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(true)
            .css_classes(["ringo-layer"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Bottom);
        window.set_namespace(Some("ringo-desktop-widgets"));
        window.set_monitor(Some(monitor));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Bottom, true);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::OnDemand);

        let geo = monitor.geometry();
        let mon_w = mon_snap.map(|m| m.width).unwrap_or_else(|| geo.width().max(1280));
        let mon_h = mon_snap.map(|m| m.height).unwrap_or_else(|| geo.height().max(720));
        let mon_origin = Rc::new(Cell::new(
            mon_snap
                .map(|m| (m.x, m.y))
                .unwrap_or_else(|| (geo.x(), geo.y())),
        ));
        window.set_default_size(mon_w, mon_h);

        let canvas = gtk::Fixed::new();
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);

        let rubberband_area = GpuRubberbandOverlay::new();

        let guide_state = Rc::new(RefCell::new(DragGuideState::default()));
        let render_style_cell = Rc::new(Cell::new(render_style));
        let desk_draw = desktop.clone();
        let guide_area = GpuWidgetGuideOverlay::new(
            Rc::clone(&guide_state),
            Rc::clone(&render_style_cell),
            move || desk_draw.accent_rgb(),
        );

        let root_overlay = gtk::Overlay::new();
        root_overlay.set_child(Some(&canvas));
        root_overlay.add_overlay(&rubberband_area);
        root_overlay.add_overlay(&guide_area);
        window.set_child(Some(&root_overlay));

        let cards: Rc<RefCell<Vec<PlacedWidgetCard>>> = Rc::new(RefCell::new(Vec::new()));
        let dims = Rc::new(Cell::new((0, 0, dock_fixed)));
        let drag_state: Rc<RefCell<Option<ActiveWidgetDrag>>> = Rc::new(RefCell::new(None));
        let anim_tick_active = Rc::new(Cell::new(false));
        let last_tick_us = Rc::new(Cell::new(None));

        // Attach widget drag controller on the stationary `canvas` (never on moving `frame`)
        // so moving `frame` never shifts the gesture's local coordinate origin mid-drag.
        let widget_drag = gtk::GestureDrag::builder().button(1).build();
        {
            let canvas_b = canvas.clone();
            let cards_b = Rc::clone(&cards);
            let drag_b = Rc::clone(&drag_state);
            widget_drag.connect_drag_begin(move |gesture, sx, sy| {
                let Some(picked) = canvas_b.pick(sx, sy, gtk::PickFlags::DEFAULT) else {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                };
                let pending_drag = {
                    let Ok(cards_ref) = cards_b.try_borrow() else {
                        return;
                    };
                    if let Some(card_idx) = find_card_index_for_picked(&cards_ref, &picked) {
                        let card = &cards_ref[card_idx];
                        let resize_edge =
                            resize_edge_for_descendant(&picked, card.frame.upcast_ref());
                        if resize_edge.is_none()
                            && is_interactive_descendant(&picked, card.frame.upcast_ref())
                        {
                            None
                        } else {
                            let (orig_px, orig_py, orig_w, orig_h) = card.spring.current_rect();
                            let sibling_rects: Vec<(f64, f64, f64, f64)> = cards_ref
                                .iter()
                                .enumerate()
                                .filter(|&(i, _)| i != card_idx)
                                .map(|(_, c)| c.spring.target_rect())
                                .collect();
                            let item = WidgetItem {
                                id: card.id.clone(),
                                kind: card.kind.clone(),
                                size: card.size.clone(),
                                monitor: 0,
                                x: 0.0,
                                y: 0.0,
                                width: Some(card.width),
                                height: Some(card.height),
                            };
                            Some(ActiveWidgetDrag {
                                mode: match resize_edge {
                                    Some(edge) => WidgetDragMode::Resize(edge),
                                    None => WidgetDragMode::Move,
                                },
                                item,
                                frame: card.frame.clone(),
                                card_box: card.card_box.clone(),
                                backdrop: card.backdrop.clone(),
                                pos: Rc::clone(&card.pos),
                                orig_px,
                                orig_py,
                                orig_w,
                                orig_h,
                                sibling_rects,
                                launcher: card.launcher.clone(),
                                memory_graph: card.memory_graph.clone(),
                                active: false,
                            })
                        }
                    } else {
                        None
                    }
                };
                match pending_drag {
                    Some(active) => {
                        if let Ok(mut d) = drag_b.try_borrow_mut() {
                            *d = Some(active);
                        }
                    }
                    None => {
                        gesture.set_state(gtk::EventSequenceState::Denied);
                    }
                }
            });
        }
        {
            let canvas_u = canvas.clone();
            let cards_u = Rc::clone(&cards);
            let drag_u = Rc::clone(&drag_state);
            let dims_u = Rc::clone(&dims);
            let desk_u = desktop.clone();
            let guide_u = Rc::clone(&guide_state);
            let guide_area_u = guide_area.clone();
            let rs_u = Rc::clone(&render_style_cell);
            let tick_active_u = Rc::clone(&anim_tick_active);
            let tick_us_u = Rc::clone(&last_tick_us);
            let mon_u = monitor_name.clone();
            let ipc_u = ipc.clone();
            widget_drag.connect_drag_update(move |gesture, dx, dy| {
                enum DragStep {
                    None,
                    Move {
                        id: String,
                        frame: gtk::Overlay,
                        pos: Rc<Cell<(f64, f64)>>,
                        backdrop: GlassBackdropWidget,
                        nx: f64,
                        ny: f64,
                        w: f64,
                        h: f64,
                        snap_rect: Option<(f64, f64, f64, f64)>,
                        v_lines: Vec<f64>,
                        h_lines: Vec<f64>,
                    },
                    Resize {
                        id: String,
                        frame: gtk::Overlay,
                        card_box: gtk::Box,
                        pos: Rc<Cell<(f64, f64)>>,
                        backdrop: GlassBackdropWidget,
                        launcher: Option<crate::app_launcher_widget::AppLauncherHandle>,
                        memory_graph: Option<crate::memory_graph_widget::MemoryGraphHandle>,
                        vis_rect: (f64, f64, f64, f64),
                        snap_rect: (f64, f64, f64, f64),
                        label: String,
                        v_lines: Vec<f64>,
                        h_lines: Vec<f64>,
                    },
                }

                struct ActivationUi {
                    frame: gtk::Overlay,
                    card_box: gtk::Box,
                    mode: WidgetDragMode,
                    launcher: Option<crate::app_launcher_widget::AppLauncherHandle>,
                    memory_graph: Option<crate::memory_graph_widget::MemoryGraphHandle>,
                }

                let newly_activated: Option<ActivationUi> = {
                    let Ok(mut guard) = drag_u.try_borrow_mut() else {
                        return;
                    };
                    let Some(st) = guard.as_mut() else {
                        return;
                    };
                    if !st.active {
                        let thresh = if matches!(st.mode, WidgetDragMode::Resize(_)) {
                            3.0
                        } else {
                            6.0
                        };
                        if dx.hypot(dy) < thresh {
                            return;
                        }
                        st.active = true;
                        Some(ActivationUi {
                            frame: st.frame.clone(),
                            card_box: st.card_box.clone(),
                            mode: st.mode,
                            launcher: st.launcher.clone(),
                            memory_graph: st.memory_graph.clone(),
                        })
                    } else {
                        None
                    }
                };

                if let Some(act) = newly_activated {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    desk_u.close_menu();
                    if let Some(last) = canvas_u.last_child() {
                        if last != *act.frame.upcast_ref::<gtk::Widget>() {
                            act.frame.insert_after(&canvas_u, Some(&last));
                        }
                    }
                    act.frame.add_css_class("dragging");
                    act.card_box.add_css_class("dragging");
                    if matches!(act.mode, WidgetDragMode::Resize(_)) {
                        act.frame.add_css_class("resizing");
                        act.card_box.add_css_class("resizing");
                        if let Some(l) = act.launcher {
                            l.set_resizing(true);
                        }
                        if let Some(mg) = act.memory_graph {
                            mg.set_resizing(true);
                        }
                    }
                    let cursor_name = match act.mode {
                        WidgetDragMode::Resize(edge) => edge.cursor_name(),
                        WidgetDragMode::Move => "grabbing",
                    };
                    act.frame.set_cursor_from_name(Some(cursor_name));
                    canvas_u.set_cursor_from_name(Some(cursor_name));
                }

                let shift = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                let snap_active = shift || desk_u.widget_auto_align();

                let step = {
                    let Ok(guard) = drag_u.try_borrow() else {
                        return;
                    };
                    let Some(st) = guard.as_ref() else {
                        return;
                    };
                    if !st.active {
                        return;
                    }

                    let (mw, mh, dock_fixed) = dims_u.get();
                    let area = WidgetWorkArea::compute(
                        mw.max(1) as f64,
                        mh.max(1) as f64,
                        dock_fixed,
                    );

                    match st.mode {
                        WidgetDragMode::Move => {
                            let (nx, ny) = area.clamp_pixel_for_dims(
                                st.orig_w,
                                st.orig_h,
                                st.orig_px + dx,
                                st.orig_py + dy,
                            );
                            let (snap_rect, v_lines, h_lines) = if snap_active {
                                (
                                    Some(area.snap_pixel_rect_for_item(nx, ny, &st.item)),
                                    Vec::new(),
                                    Vec::new(),
                                )
                            } else {
                                let (vl, hl) = compute_free_drag_guides(
                                    (nx, ny, st.orig_w.round(), st.orig_h.round()),
                                    &st.sibling_rects,
                                    &area,
                                );
                                (None, vl, hl)
                            };
                            DragStep::Move {
                                id: st.item.id.clone(),
                                frame: st.frame.clone(),
                                pos: Rc::clone(&st.pos),
                                backdrop: st.backdrop.clone(),
                                nx,
                                ny,
                                w: st.orig_w,
                                h: st.orig_h,
                                snap_rect,
                                v_lines,
                                h_lines,
                            }
                        }
                        WidgetDragMode::Resize(edge) => {
                            let snap_grid = shift;
                            let (min_w, min_h) = area.item_min_dims(&st.item.kind);
                            let snap_rect = area.compute_resize_rect(
                                edge,
                                st.orig_px,
                                st.orig_py,
                                st.orig_w,
                                st.orig_h,
                                dx,
                                dy,
                                min_w,
                                min_h,
                                snap_grid,
                                &st.sibling_rects,
                            );
                            let vis_rect = if snap_grid {
                                area.compute_resize_rect(
                                    edge,
                                    st.orig_px,
                                    st.orig_py,
                                    st.orig_w,
                                    st.orig_h,
                                    dx,
                                    dy,
                                    min_w,
                                    min_h,
                                    false,
                                    &[],
                                )
                            } else {
                                snap_rect
                            };
                            let (nx, ny, nw, nh) = snap_rect;
                            let is_full = (nx - area.left).abs() <= 10.0
                                && (ny - area.top).abs() <= 10.0
                                && (area.usable_w - nw).abs() <= 10.0
                                && (area.usable_h - nh).abs() <= 10.0;
                            let label = if st.item.kind == "app-launcher" {
                                let metrics =
                                    crate::app_launcher_widget::LauncherGridMetrics::compute(
                                        nw, nh, false,
                                    );
                                if is_full {
                                    format!(
                                        "全範囲 ({} × {} · {}×{})",
                                        nw.round() as i32,
                                        nh.round() as i32,
                                        metrics.cols,
                                        metrics.rows
                                    )
                                } else {
                                    format!(
                                        "{} × {} ({}列×{}行)",
                                        nw.round() as i32,
                                        nh.round() as i32,
                                        metrics.cols,
                                        metrics.rows
                                    )
                                }
                            } else if is_full {
                                format!("全範囲 ({} × {})", nw.round() as i32, nh.round() as i32)
                            } else {
                                format!("{} × {}", nw.round() as i32, nh.round() as i32)
                            };
                            let (v_lines, h_lines) = if snap_grid {
                                (Vec::new(), Vec::new())
                            } else {
                                compute_free_drag_guides(snap_rect, &st.sibling_rects, &area)
                            };
                            DragStep::Resize {
                                id: st.item.id.clone(),
                                frame: st.frame.clone(),
                                card_box: st.card_box.clone(),
                                pos: Rc::clone(&st.pos),
                                backdrop: st.backdrop.clone(),
                                launcher: st.launcher.clone(),
                                memory_graph: st.memory_graph.clone(),
                                vis_rect,
                                snap_rect,
                                label,
                                v_lines,
                                h_lines,
                            }
                        }
                    }
                };

                let anim_enabled = rs_u.get().enable_animations && canvas_u.is_mapped();
                match step {
                    DragStep::None => {}
                    DragStep::Move {
                        id,
                        frame,
                        pos,
                        backdrop,
                        nx,
                        ny,
                        w,
                        h,
                        snap_rect,
                        v_lines,
                        h_lines,
                    } => {
                        pos.set((nx, ny));
                        canvas_u.move_(&frame, nx, ny);
                        if let Ok(mut cards_ref) = cards_u.try_borrow_mut() {
                            if let Some(card) = cards_ref.iter_mut().find(|c| c.id == id) {
                                card.spring.snap_to(nx, ny, w, h);
                            }
                        }
                        backdrop.queue_draw();
                        if let Ok(mut gs) = guide_u.try_borrow_mut() {
                            gs.guide_spring = None;
                            gs.size_badge_label = None;
                            gs.size_badge = None;
                            gs.snap_rect = snap_rect;
                            gs.v_lines = v_lines;
                            gs.h_lines = h_lines;
                        }
                        guide_area_u.queue_draw();
                    }
                    DragStep::Resize {
                        id,
                        frame,
                        card_box,
                        pos,
                        backdrop,
                        launcher,
                        memory_graph,
                        vis_rect: (vx, vy, vw, vh),
                        snap_rect: (sx, sy, sw, sh),
                        label,
                        v_lines,
                        h_lines,
                    } => {
                        if anim_enabled {
                            if let Ok(mut cards_ref) = cards_u.try_borrow_mut() {
                                if let Some(card) = cards_ref.iter_mut().find(|c| c.id == id) {
                                    card.spring.set_target(
                                        vx,
                                        vy,
                                        vw,
                                        vh,
                                        WIDGET_DRAG_RESIZE_OMEGA,
                                    );
                                }
                            }
                            if let Ok(mut gs) = guide_u.try_borrow_mut() {
                                match gs.guide_spring {
                                    Some(ref mut sp) => {
                                        sp.set_target(sx, sy, sw, sh, WIDGET_GUIDE_SPRING_OMEGA);
                                    }
                                    None => {
                                        gs.guide_spring = Some(RectSpring::new_settled(sx, sy, sw, sh));
                                    }
                                }
                                let (gx, gy, gw, gh) = gs
                                    .guide_spring
                                    .as_ref()
                                    .map(|s| s.current_rect())
                                    .unwrap_or((sx, sy, sw, sh));
                                gs.snap_rect = Some((gx, gy, gw, gh));
                                gs.size_badge_label = Some(label.clone());
                                gs.size_badge = Some((gx, gy, gw, gh, label));
                                gs.v_lines = v_lines;
                                gs.h_lines = h_lines;
                            }
                            start_widget_anim_tick(
                                &canvas_u,
                                &cards_u,
                                &drag_u,
                                &guide_u,
                                &guide_area_u,
                                &rs_u,
                                &tick_active_u,
                                &tick_us_u,
                                &mon_u,
                                &ipc_u,
                            );
                            guide_area_u.queue_draw();
                        } else {
                            pos.set((sx, sy));
                            canvas_u.move_(&frame, sx, sy);
                            let isw = sw.round().max(1.0) as i32;
                            let ish = sh.round().max(1.0) as i32;
                            frame.set_size_request(isw, ish);
                            if let Ok(mut cards_ref) = cards_u.try_borrow_mut() {
                                if let Some(card) = cards_ref.iter_mut().find(|c| c.id == id) {
                                    if !is_freely_resizable_widget(&card.kind) {
                                        card_box.set_size_request(isw, ish);
                                    }
                                    card.applied_w = isw;
                                    card.applied_h = ish;
                                    card.spring.snap_to(sx, sy, sw, sh);
                                }
                            }
                            if let Some(ref l) = launcher {
                                l.set_frame_size(sw, sh, false);
                            }
                            if let Some(ref mg) = memory_graph {
                                mg.set_frame_size(sw, sh);
                            }
                            backdrop.queue_draw();
                            if let Ok(mut gs) = guide_u.try_borrow_mut() {
                                gs.guide_spring = None;
                                gs.snap_rect = Some((sx, sy, sw, sh));
                                gs.size_badge_label = Some(label.clone());
                                gs.size_badge = Some((sx, sy, sw, sh, label));
                                gs.v_lines = v_lines;
                                gs.h_lines = h_lines;
                            }
                            guide_area_u.queue_draw();
                        }
                    }
                }
            });
        }
        {
            let canvas_e = canvas.clone();
            let cards_e = Rc::clone(&cards);
            let drag_e = Rc::clone(&drag_state);
            let dims_e = Rc::clone(&dims);
            let desk_e = desktop.clone();
            let mon_e = monitor_name.clone();
            let guide_e = Rc::clone(&guide_state);
            let guide_area_e = guide_area.clone();
            let rs_e = Rc::clone(&render_style_cell);
            let tick_active_e = Rc::clone(&anim_tick_active);
            let tick_us_e = Rc::clone(&last_tick_us);
            let ipc_e = ipc.clone();
            widget_drag.connect_drag_end(move |gesture, dx, dy| {
                if let Ok(mut gs) = guide_e.try_borrow_mut() {
                    gs.snap_rect = None;
                    gs.guide_spring = None;
                    gs.size_badge = None;
                    gs.size_badge_label = None;
                    gs.v_lines.clear();
                    gs.h_lines.clear();
                }
                guide_area_e.queue_draw();
                canvas_e.set_cursor(None);

                let Some(st) = drag_e.try_borrow_mut().ok().and_then(|mut d| d.take()) else {
                    return;
                };
                st.frame.remove_css_class("dragging");
                st.card_box.remove_css_class("dragging");
                st.frame.set_cursor_from_name(Some("grab"));
                st.backdrop.queue_draw();
                if !st.active {
                    if matches!(st.mode, WidgetDragMode::Resize(_)) {
                        st.frame.remove_css_class("resizing");
                        st.card_box.remove_css_class("resizing");
                        if let Some(ref l) = st.launcher {
                            l.set_resizing(false);
                        }
                        if let Some(ref mg) = st.memory_graph {
                            mg.set_resizing(false);
                        }
                    }
                    return;
                }
                let (mw, mh, dock_fixed) = dims_e.get();
                let area = WidgetWorkArea::compute(mw.max(1) as f64, mh.max(1) as f64, dock_fixed);
                let shift = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                let anim_enabled = rs_e.get().enable_animations && canvas_e.is_mapped();
                match st.mode {
                    WidgetDragMode::Move => {
                        let (fx, fy) = area.clamp_pixel_for_dims(
                            st.orig_w,
                            st.orig_h,
                            st.orig_px + dx,
                            st.orig_py + dy,
                        );
                        desk_e.handle_widget_drag_finished(&mon_e, &st.item.id, fx, fy, shift);
                    }
                    WidgetDragMode::Resize(edge) => {
                        let snap_grid = shift;
                        let (min_w, min_h) = area.item_min_dims(&st.item.kind);
                        let (fx, fy, fw, fh) = area.compute_resize_rect(
                            edge,
                            st.orig_px,
                            st.orig_py,
                            st.orig_w,
                            st.orig_h,
                            dx,
                            dy,
                            min_w,
                            min_h,
                            snap_grid,
                            &st.sibling_rects,
                        );
                        let needs_motion = {
                            if let Ok(mut cards_ref) = cards_e.try_borrow_mut() {
                                if let Some(card) = cards_ref.iter_mut().find(|c| c.id == st.item.id) {
                                    card.width = fw;
                                    card.height = fh;
                                    card.size = if (fx - area.left).abs() <= 10.0
                                        && (fy - area.top).abs() <= 10.0
                                        && (area.usable_w - fw).abs() <= 10.0
                                        && (area.usable_h - fh).abs() <= 10.0
                                    {
                                        "full".to_string()
                                    } else {
                                        "custom".to_string()
                                    };
                                    if anim_enabled {
                                        card.spring.set_target(
                                            fx,
                                            fy,
                                            fw,
                                            fh,
                                            WIDGET_RESIZE_SPRING_OMEGA,
                                        )
                                    } else {
                                        card.spring.snap_to(fx, fy, fw, fh);
                                        let ifw = fw.round().max(1.0) as i32;
                                        let ifh = fh.round().max(1.0) as i32;
                                        card.applied_w = ifw;
                                        card.applied_h = ifh;
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        };

                        if anim_enabled && needs_motion {
                            start_widget_anim_tick(
                                &canvas_e,
                                &cards_e,
                                &drag_e,
                                &guide_e,
                                &guide_area_e,
                                &rs_e,
                                &tick_active_e,
                                &tick_us_e,
                                &mon_e,
                                &ipc_e,
                            );
                        } else {
                            st.pos.set((fx, fy));
                            canvas_e.move_(&st.frame, fx, fy);
                            let ifw = fw.round().max(1.0) as i32;
                            let ifh = fh.round().max(1.0) as i32;
                            st.frame.set_size_request(ifw, ifh);
                            if !is_freely_resizable_widget(&st.item.kind) {
                                st.card_box.set_size_request(ifw, ifh);
                            }
                            st.frame.remove_css_class("resizing");
                            st.card_box.remove_css_class("resizing");
                            if let Some(ref l) = st.launcher {
                                l.set_frame_size(fw, fh, false);
                                l.set_resizing(false);
                            }
                            if let Some(ref mg) = st.memory_graph {
                                mg.set_frame_size(fw, fh);
                                mg.set_resizing(false);
                            }
                        }
                        desk_e.handle_widget_resize_rect_finished(&mon_e, &st.item.id, fx, fy, fw, fh);
                    }
                }
            });
        }
        {
            let canvas_c = canvas.clone();
            let cards_c = Rc::clone(&cards);
            let drag_c = Rc::clone(&drag_state);
            let guide_c = Rc::clone(&guide_state);
            let guide_area_c = guide_area.clone();
            let rs_c = Rc::clone(&render_style_cell);
            let tick_active_c = Rc::clone(&anim_tick_active);
            let tick_us_c = Rc::clone(&last_tick_us);
            let mon_c = monitor_name.clone();
            let ipc_c = ipc.clone();
            widget_drag.connect_cancel(move |_, _| {
                if let Ok(mut gs) = guide_c.try_borrow_mut() {
                    gs.snap_rect = None;
                    gs.guide_spring = None;
                    gs.size_badge = None;
                    gs.size_badge_label = None;
                    gs.v_lines.clear();
                    gs.h_lines.clear();
                }
                guide_area_c.queue_draw();
                canvas_c.set_cursor(None);

                let Some(st) = drag_c.try_borrow_mut().ok().and_then(|mut d| d.take()) else {
                    return;
                };
                st.frame.remove_css_class("dragging");
                st.card_box.remove_css_class("dragging");
                st.frame.set_cursor_from_name(Some("grab"));
                let anim_enabled = rs_c.get().enable_animations && canvas_c.is_mapped();
                if st.active {
                    match st.mode {
                        WidgetDragMode::Move => {
                            st.pos.set((st.orig_px, st.orig_py));
                            canvas_c.move_(&st.frame, st.orig_px, st.orig_py);
                            if let Ok(mut cards_ref) = cards_c.try_borrow_mut() {
                                if let Some(card) = cards_ref.iter_mut().find(|c| c.id == st.item.id)
                                {
                                    card.spring.snap_to(
                                        st.orig_px,
                                        st.orig_py,
                                        st.orig_w,
                                        st.orig_h,
                                    );
                                }
                            }
                        }
                        WidgetDragMode::Resize(_) => {
                            let needs_motion = {
                                if let Ok(mut cards_ref) = cards_c.try_borrow_mut() {
                                    if let Some(card) =
                                        cards_ref.iter_mut().find(|c| c.id == st.item.id)
                                    {
                                        if anim_enabled {
                                            card.spring.set_target(
                                                st.orig_px,
                                                st.orig_py,
                                                st.orig_w,
                                                st.orig_h,
                                                WIDGET_RESIZE_SPRING_OMEGA,
                                            )
                                        } else {
                                            card.spring.snap_to(
                                                st.orig_px,
                                                st.orig_py,
                                                st.orig_w,
                                                st.orig_h,
                                            );
                                            let iow = st.orig_w.round().max(1.0) as i32;
                                            let ioh = st.orig_h.round().max(1.0) as i32;
                                            card.applied_w = iow;
                                            card.applied_h = ioh;
                                            false
                                        }
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            };
                            if anim_enabled && needs_motion {
                                start_widget_anim_tick(
                                    &canvas_c,
                                    &cards_c,
                                    &drag_c,
                                    &guide_c,
                                    &guide_area_c,
                                    &rs_c,
                                    &tick_active_c,
                                    &tick_us_c,
                                    &mon_c,
                                    &ipc_c,
                                );
                            } else {
                                st.pos.set((st.orig_px, st.orig_py));
                                canvas_c.move_(&st.frame, st.orig_px, st.orig_py);
                                let iow = st.orig_w.round().max(1.0) as i32;
                                let ioh = st.orig_h.round().max(1.0) as i32;
                                st.frame.set_size_request(iow, ioh);
                                if !is_freely_resizable_widget(&st.item.kind) {
                                    st.card_box.set_size_request(iow, ioh);
                                }
                                st.frame.remove_css_class("resizing");
                                st.card_box.remove_css_class("resizing");
                                if let Some(ref l) = st.launcher {
                                    l.set_frame_size(st.orig_w, st.orig_h, false);
                                    l.set_resizing(false);
                                }
                                if let Some(ref mg) = st.memory_graph {
                                    mg.set_frame_size(st.orig_w, st.orig_h);
                                    mg.set_resizing(false);
                                }
                            }
                        }
                    }
                } else if matches!(st.mode, WidgetDragMode::Resize(_)) {
                    st.frame.remove_css_class("resizing");
                    st.card_box.remove_css_class("resizing");
                    if let Some(ref l) = st.launcher {
                        l.set_resizing(false);
                    }
                    if let Some(ref mg) = st.memory_graph {
                        mg.set_resizing(false);
                    }
                }
                st.backdrop.queue_draw();
            });
        }
        canvas.add_controller(widget_drag);

        let mut this = Self {
            monitor_name: monitor_name.clone(),
            monitor_index,
            window: window.clone(),
            canvas: canvas.clone(),
            cards,
            desktop: desktop.clone(),
            ipc,
            mon_origin,
            mon_dims: Rc::new(Cell::new((mon_w.max(1) as f64, mon_h.max(1) as f64))),
            dims,
            last_zones: Vec::new(),
            last_stock_symbols: Vec::new(),
            last_weather_location: weather_location.clone(),
            last_photos_dir: PathBuf::new(),
            subdued: false,
            render_style: render_style_cell,
            last_pixel_art: render_style.pixel_art,
            last_icon_gen: crate::app_resolver::icon_cache_generation(),
            guide_state,
            guide_area,
            drag_state,
            anim_tick_active,
            last_tick_us,
        };
        let (widget_rects, widget_meta) = this.populate_inner(
            mon_w,
            mon_h,
            dock_fixed,
            layout,
            zones,
            stock_symbols,
            weather_location,
            glass_cache,
            render_style,
            None,
            None,
        );
        desktop.attach_monitor(
            monitor_name.clone(),
            monitor.clone(),
            monitor_index,
            is_primary,
            window,
            canvas,
            rubberband_area,
            mon_w as f64,
            mon_h as f64,
            dock_fixed,
            widget_rects.clone(),
        );
        desktop.update_monitor_layout(
            &monitor_name,
            mon_w as f64,
            mon_h as f64,
            dock_fixed,
            widget_rects,
            widget_meta,
        );
        this.window.present();
        this
    }

    pub fn last_dims(&self) -> (i32, i32) {
        let (w, h, _) = self.dims.get();
        (w.max(1280), h.max(720))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn populate(
        &mut self,
        mon_w: i32,
        mon_h: i32,
        dock_fixed: bool,
        layout: &[WidgetItem],
        zones: &[String],
        stock_symbols: &[String],
        weather_location: &WeatherLocation,
        glass_cache: GlassBackdropCache,
        render_style: WidgetRenderStyle,
    ) {
        self.populate_with_cached(
            mon_w,
            mon_h,
            dock_fixed,
            layout,
            zones,
            stock_symbols,
            weather_location,
            glass_cache,
            render_style,
            None,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn populate_with_cached(
        &mut self,
        mon_w: i32,
        mon_h: i32,
        dock_fixed: bool,
        layout: &[WidgetItem],
        zones: &[String],
        stock_symbols: &[String],
        weather_location: &WeatherLocation,
        glass_cache: GlassBackdropCache,
        render_style: WidgetRenderStyle,
        cached_photos_dir: Option<&Path>,
        cached_favorites: Option<&[String]>,
    ) {
        let (rects, meta) = self.populate_inner(
            mon_w,
            mon_h,
            dock_fixed,
            layout,
            zones,
            stock_symbols,
            weather_location,
            glass_cache,
            render_style,
            cached_photos_dir,
            cached_favorites,
        );
        self.desktop.update_monitor_layout(
            &self.monitor_name,
            mon_w as f64,
            mon_h as f64,
            dock_fixed,
            rects,
            meta,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn populate_inner(
        &mut self,
        mon_w: i32,
        mon_h: i32,
        dock_fixed: bool,
        layout: &[WidgetItem],
        zones: &[String],
        stock_symbols: &[String],
        weather_location: &WeatherLocation,
        glass_cache: GlassBackdropCache,
        render_style: WidgetRenderStyle,
        cached_photos_dir: Option<&Path>,
        cached_favorites: Option<&[String]>,
    ) -> (Vec<(f64, f64, f64, f64)>, Vec<(String, String, f64, f64, f64, f64)>) {
        self.mon_dims
            .set((mon_w.max(1) as f64, mon_h.max(1) as f64));
        let mon_items: Vec<&WidgetItem> = layout.iter().collect();

        let unique_ids = {
            let mut seen = HashSet::with_capacity(mon_items.len());
            mon_items.iter().all(|w| seen.insert(w.id.as_str()))
        };

        let display_rects =
            compute_display_widget_rects(&mon_items, mon_w as f64, mon_h as f64, dock_fixed);

        let icon_gen_now = crate::app_resolver::icon_cache_generation();
        let current_photos_dir = match cached_photos_dir {
            Some(p) => p.to_path_buf(),
            None => load_photos_dir(),
        };
        let dims_changed = self.dims.get() != (mon_w, mon_h, dock_fixed);
        let zones_changed = self.last_zones != zones;
        let stocks_changed = self.last_stock_symbols != stock_symbols;
        let weather_changed = self.last_weather_location != *weather_location;
        let photos_changed = self.last_photos_dir != current_photos_dir;
        let pixel_art_changed = self.last_pixel_art != render_style.pixel_art;
        let icons_changed = self.last_icon_gen != icon_gen_now;
        let style_changed = self.render_style.get() != render_style;

        let active_drag_id: Option<String> = self
            .drag_state
            .try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|d| d.item.id.clone()));

        let mut existing_by_id: HashMap<String, PlacedWidgetCard> = HashMap::new();
        let mut had_existing = false;
        let drained_cards: Vec<PlacedWidgetCard> = self.cards.borrow_mut().drain(..).collect();
        for old in drained_cards {
            had_existing = true;
            if unique_ids && !pixel_art_changed && !old.id.is_empty() {
                existing_by_id.insert(old.id.clone(), old);
            } else {
                if old.frame.parent().is_some() {
                    self.canvas.remove(&old.frame);
                }
                old.backdrop.clear_cache();
            }
        }

        if style_changed {
            self.render_style.set(render_style);
        }
        let anim_enabled = render_style.enable_animations && self.canvas.is_mapped();

        let mut favorites_cache: Option<Vec<String>> = None;
        let mut rects = Vec::with_capacity(mon_items.len());
        let mut meta = Vec::with_capacity(mon_items.len());
        let mut next_cards = Vec::with_capacity(mon_items.len());
        let mut any_rebuilt_or_removed = had_existing && (!unique_ids || pixel_art_changed);
        let mut launcher_moved_or_resized = false;
        let mut need_tick = false;
        let mut launcher_updates: Vec<(
            crate::app_launcher_widget::AppLauncherHandle,
            f64,
            f64,
            bool,
        )> = Vec::new();
        let mut mgraph_updates: Vec<(
            crate::memory_graph_widget::MemoryGraphHandle,
            f64,
            f64,
            bool,
        )> = Vec::new();

        for (item, &(px, py, cw, ch)) in mon_items.iter().zip(display_rects.iter()) {
            let existing = if unique_ids && !pixel_art_changed {
                existing_by_id.remove(&item.id)
            } else {
                None
            };
            if let Some(mut card) = existing {
                if card_matches_for_reconcile(
                    &card.id,
                    &card.kind,
                    &card.size,
                    card.width,
                    card.height,
                    card.launcher.is_some() || card.memory_graph.is_some(),
                    item,
                    cw,
                    ch,
                    pixel_art_changed,
                    zones_changed,
                    stocks_changed,
                    weather_changed,
                    photos_changed,
                    icons_changed,
                ) {
                    let (prev_tx, prev_ty, prev_tw, prev_th) = card.spring.target_rect();
                    let target_changed = (prev_tx - px).abs() > 0.5
                        || (prev_ty - py).abs() > 0.5
                        || (prev_tw - cw).abs() >= 0.5
                        || (prev_th - ch).abs() >= 0.5;
                    let meta_size_changed = card.size != item.size;
                    let size_changed =
                        (card.width - cw).abs() >= 0.5 || (card.height - ch).abs() >= 0.5;

                    card.size = item.size.clone();
                    card.width = cw;
                    card.height = ch;

                    if style_changed {
                        queue_draw_recursive(card.frame.upcast_ref());
                    } else if dims_changed {
                        card.backdrop.queue_draw();
                    }

                    let is_dragged_card = active_drag_id.as_deref() == Some(card.id.as_str());
                    if card.spring.active {
                        need_tick = true;
                    }
                    if !is_dragged_card && (target_changed || meta_size_changed) {
                        if anim_enabled {
                            let will_step = card.spring.set_target(
                                px,
                                py,
                                cw,
                                ch,
                                WIDGET_RESIZE_SPRING_OMEGA,
                            );
                            if will_step {
                                need_tick = true;
                                if is_freely_resizable_widget(&card.kind) && size_changed {
                                    card.frame.add_css_class("resizing");
                                    card.card_box.add_css_class("resizing");
                                    if let Some(ref handle) = card.launcher {
                                        launcher_updates.push((handle.clone(), cw, ch, true));
                                    }
                                    if let Some(ref handle) = card.memory_graph {
                                        mgraph_updates.push((handle.clone(), cw, ch, true));
                                    }
                                }
                            } else {
                                card.was_animating = false;
                                card.pos.set((px, py));
                                self.canvas.move_(&card.frame, px, py);
                                let icw = cw.round().max(1.0) as i32;
                                let ich = ch.round().max(1.0) as i32;
                                if icw != card.applied_w || ich != card.applied_h {
                                    card.applied_w = icw;
                                    card.applied_h = ich;
                                    card.frame.set_size_request(icw, ich);
                                    if !is_freely_resizable_widget(&card.kind) {
                                        card.card_box.set_size_request(icw, ich);
                                    }
                                }
                                card.frame.remove_css_class("resizing");
                                card.card_box.remove_css_class("resizing");
                                card.backdrop.queue_draw();
                                if let Some(ref handle) = card.launcher {
                                    launcher_updates.push((handle.clone(), cw, ch, false));
                                }
                                if let Some(ref handle) = card.memory_graph {
                                    mgraph_updates.push((handle.clone(), cw, ch, false));
                                }
                                if card.kind == "app-launcher" {
                                    launcher_moved_or_resized = true;
                                }
                            }
                        } else {
                            card.spring.snap_to(px, py, cw, ch);
                            card.was_animating = false;
                            card.pos.set((px, py));
                            self.canvas.move_(&card.frame, px, py);
                            let icw = cw.round().max(1.0) as i32;
                            let ich = ch.round().max(1.0) as i32;
                            card.applied_w = icw;
                            card.applied_h = ich;
                            card.frame.set_size_request(icw, ich);
                            if !is_freely_resizable_widget(&card.kind) {
                                card.card_box.set_size_request(icw, ich);
                            }
                            card.frame.remove_css_class("resizing");
                            card.card_box.remove_css_class("resizing");
                            card.backdrop.queue_draw();
                            if let Some(ref handle) = card.launcher {
                                launcher_updates.push((handle.clone(), cw, ch, false));
                            }
                            if let Some(ref handle) = card.memory_graph {
                                mgraph_updates.push((handle.clone(), cw, ch, false));
                            }
                            if card.kind == "app-launcher" {
                                launcher_moved_or_resized = true;
                            }
                        }
                    }

                    next_cards.push(card);
                    rects.push((px, py, cw, ch));
                    meta.push((item.id.clone(), item.size.clone(), px, py, cw, ch));
                    continue;
                } else {
                    any_rebuilt_or_removed = true;
                    if card.frame.parent().is_some() {
                        self.canvas.remove(&card.frame);
                    }
                    card.backdrop.clear_cache();
                }
            } else {
                any_rebuilt_or_removed = true;
            }

            if item.kind == "app-launcher" && favorites_cache.is_none() {
                favorites_cache = Some(match cached_favorites {
                    Some(f) => f.to_vec(),
                    None => load_favorite_apps(),
                });
            }
            let fav_slice = favorites_cache.as_deref().unwrap_or(&[]);

            let pos = Rc::new(Cell::new((px, py)));
            let icw = cw.round().max(1.0) as i32;
            let ich = ch.round().max(1.0) as i32;
            let (frame, card_box, bg, launcher, memory_graph) = build_widget_card(
                item,
                zones,
                stock_symbols,
                weather_location,
                &self.monitor_name,
                Rc::clone(&self.mon_origin),
                Rc::clone(&self.mon_dims),
                Rc::clone(&pos),
                icw,
                ich,
                glass_cache.clone(),
                Rc::clone(&self.render_style),
                &self.desktop,
                &self.ipc,
                fav_slice,
            );
            if self.subdued {
                frame.add_css_class("subdued");
                card_box.add_css_class("subdued");
            }
            let rclick = gtk::GestureClick::builder().button(3).build();
            let desk = self.desktop.clone();
            let mon_name = self.monitor_name.clone();
            let wid = item.id.clone();
            let wsz = item.size.clone();
            let pos_rc = Rc::clone(&pos);
            rclick.connect_pressed(move |gesture, _, lx, ly| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let (cx, cy) = pos_rc.get();
                desk.open_widget_context_menu(&mon_name, wid.clone(), wsz.clone(), cx + lx, cy + ly);
            });
            frame.add_controller(rclick);

            self.canvas.put(&frame, px, py);
            next_cards.push(PlacedWidgetCard {
                id: item.id.clone(),
                kind: item.kind.clone(),
                size: item.size.clone(),
                frame,
                card_box,
                backdrop: bg,
                pos,
                width: cw,
                height: ch,
                applied_w: icw,
                applied_h: ich,
                spring: RectSpring::new_settled(px, py, cw, ch),
                was_animating: false,
                launcher,
                memory_graph,
            });
            rects.push((px, py, cw, ch));
            meta.push((item.id.clone(), item.size.clone(), px, py, cw, ch));
        }

        for (_, old) in existing_by_id {
            any_rebuilt_or_removed = true;
            if old.frame.parent().is_some() {
                self.canvas.remove(&old.frame);
            }
            old.backdrop.clear_cache();
        }

        *self.cards.borrow_mut() = next_cards;
        self.dims.set((mon_w, mon_h, dock_fixed));
        self.last_zones = zones.to_vec();
        self.last_stock_symbols = stock_symbols.to_vec();
        self.last_weather_location = weather_location.clone();
        self.last_photos_dir = current_photos_dir;
        self.last_pixel_art = render_style.pixel_art;
        self.last_icon_gen = icon_gen_now;

        if any_rebuilt_or_removed {
            if !need_tick {
                self.anim_tick_active.set(false);
                self.last_tick_us.set(None);
            }
            *self.drag_state.borrow_mut() = None;
            self.canvas.set_cursor(None);
            {
                let mut gs = self.guide_state.borrow_mut();
                gs.snap_rect = None;
                gs.guide_spring = None;
                gs.size_badge = None;
                gs.size_badge_label = None;
                gs.v_lines.clear();
                gs.h_lines.clear();
            }
            self.guide_area.queue_draw();
        }

        for (handle, cw, ch, is_starting_resizing) in launcher_updates {
            if is_starting_resizing {
                handle.set_resizing(true);
            } else {
                handle.set_frame_size(cw, ch, false);
                handle.set_resizing(false);
            }
        }
        for (handle, cw, ch, is_starting_resizing) in mgraph_updates {
            if is_starting_resizing {
                handle.set_resizing(true);
            } else {
                handle.set_frame_size(cw, ch);
                handle.set_resizing(false);
            }
        }

        if style_changed && !any_rebuilt_or_removed {
            self.guide_area.queue_draw();
        }

        if need_tick {
            start_widget_anim_tick(
                &self.canvas,
                &self.cards,
                &self.drag_state,
                &self.guide_state,
                &self.guide_area,
                &self.render_style,
                &self.anim_tick_active,
                &self.last_tick_us,
                &self.monitor_name,
                &self.ipc,
            );
        }

        if any_rebuilt_or_removed || (!need_tick && launcher_moved_or_resized) {
            crate::app_launcher_widget::refresh_monitor_launcher_rects(
                &self.monitor_name,
                &self.ipc,
            );
        }
        (rects, meta)
    }

    pub fn set_subdued(&mut self, subdued: bool) {
        if self.subdued == subdued {
            return;
        }
        self.subdued = subdued;
        for c in self.cards.borrow().iter() {
            if subdued {
                c.frame.add_css_class("subdued");
                c.card_box.add_css_class("subdued");
            } else {
                c.frame.remove_css_class("subdued");
                c.card_box.remove_css_class("subdued");
            }
        }
    }

    pub fn set_render_style(&mut self, render_style: WidgetRenderStyle) {
        if self.render_style.get() == render_style {
            return;
        }
        self.render_style.set(render_style);
        for c in self.cards.borrow().iter() {
            queue_draw_recursive(c.frame.upcast_ref());
        }
        self.guide_area.queue_draw();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_monitor(
        &mut self,
        mon: &MonitorSnapshot,
        dock_fixed: bool,
        layout: &[WidgetItem],
        zones: &[String],
        stock_symbols: &[String],
        glass_cache: GlassBackdropCache,
        render_style: WidgetRenderStyle,
    ) {
        let origin_changed = self.mon_origin.get() != (mon.x, mon.y);
        if origin_changed {
            self.mon_origin.set((mon.x, mon.y));
        }
        let dims = (mon.width, mon.height, dock_fixed);
        if self.dims.get() != dims
            || self.last_icon_gen != crate::app_resolver::icon_cache_generation()
            || self.last_stock_symbols != stock_symbols
        {
            self.window.set_default_size(mon.width.max(1), mon.height.max(1));
            let weather_loc = self.last_weather_location.clone();
            self.populate(
                mon.width,
                mon.height,
                dock_fixed,
                layout,
                zones,
                stock_symbols,
                &weather_loc,
                glass_cache,
                render_style,
            );
        } else {
            if self.render_style.get() != render_style {
                self.set_render_style(render_style);
            }
            if origin_changed {
                crate::app_launcher_widget::refresh_monitor_launcher_rects(
                    &self.monitor_name,
                    &self.ipc,
                );
            }
        }
    }

    pub fn refresh_backdrop(&self) {
        for c in self.cards.borrow().iter() {
            c.backdrop.queue_draw();
        }
    }

    pub fn card_ids_for_test(&self) -> Vec<String> {
        self.cards.borrow().iter().map(|c| c.id.clone()).collect()
    }

    pub fn card_min_size_for_test(&self, id: &str) -> Option<(i32, i32)> {
        self.cards
            .borrow()
            .iter()
            .find(|c| c.id == id)
            .map(|c| {
                let (min, _nat) = c.frame.preferred_size();
                (min.width(), min.height())
            })
    }

    pub fn has_active_animations_for_test(&self) -> bool {
        self.anim_tick_active.get()
            || self.cards.borrow().iter().any(|c| c.spring.active)
    }

    pub fn trigger_mgraph_selection_clear_smoke_test(&self, id: &str) -> bool {
        let mgraph = self
            .cards
            .borrow()
            .iter()
            .find(|c| c.id == id)
            .and_then(|c| c.memory_graph.clone());
        let Some(mg) = mgraph else {
            return false;
        };
        mg.trigger_selection_clear_smoke_test();
        true
    }

    pub fn simulate_full_rebuild_clearing_active_drag_for_test(
        &mut self,
        layout: &[WidgetItem],
        zones: &[String],
        stock_symbols: &[String],
        weather_location: &WeatherLocation,
        glass_cache: GlassBackdropCache,
    ) -> bool {
        let seeded = {
            let cards = self.cards.borrow();
            cards.first().map(|card| ActiveWidgetDrag {
                mode: WidgetDragMode::Move,
                item: WidgetItem {
                    id: card.id.clone(),
                    kind: card.kind.clone(),
                    size: card.size.clone(),
                    monitor: 0,
                    x: 0.0,
                    y: 0.0,
                    width: Some(card.width),
                    height: Some(card.height),
                },
                frame: card.frame.clone(),
                card_box: card.card_box.clone(),
                backdrop: card.backdrop.clone(),
                pos: Rc::clone(&card.pos),
                orig_px: 0.0,
                orig_py: 0.0,
                orig_w: card.width,
                orig_h: card.height,
                sibling_rects: Vec::new(),
                launcher: card.launcher.clone(),
                memory_graph: card.memory_graph.clone(),
                active: true,
            })
        };
        let Some(active) = seeded else {
            return false;
        };
        *self.drag_state.borrow_mut() = Some(active);
        // Force full rebuild branch by flipping pixel_art style flag, then restore.
        let orig_style = self.render_style.get();
        let alt_style = WidgetRenderStyle {
            pixel_art: !self.last_pixel_art,
            ..orig_style
        };
        let (mw, mh, dock_fixed) = self.dims.get();
        self.populate(
            mw,
            mh,
            dock_fixed,
            layout,
            zones,
            stock_symbols,
            weather_location,
            glass_cache.clone(),
            alt_style,
        );
        let cleared = self.drag_state.borrow().is_none();
        self.populate(
            mw,
            mh,
            dock_fixed,
            layout,
            zones,
            stock_symbols,
            weather_location,
            glass_cache,
            orig_style,
        );
        cleared
    }

    pub fn flush_animations_for_test(&mut self) {
        self.anim_tick_active.set(false);
        self.last_tick_us.set(None);
        let mut handles: Vec<(crate::app_launcher_widget::AppLauncherHandle, f64, f64)> =
            Vec::new();
        let mut mgraph_handles: Vec<(crate::memory_graph_widget::MemoryGraphHandle, f64, f64)> =
            Vec::new();
        {
            let mut cards_mut = self.cards.borrow_mut();
            for card in cards_mut.iter_mut() {
                let (tx, ty, tw, th) = card.spring.target_rect();
                card.spring.snap_to(tx, ty, tw, th);
                card.was_animating = false;
                card.pos.set((tx, ty));
                self.canvas.move_(&card.frame, tx, ty);
                let itw = tw.round().max(1.0) as i32;
                let ith = th.round().max(1.0) as i32;
                card.applied_w = itw;
                card.applied_h = ith;
                card.frame.set_size_request(itw, ith);
                if !is_freely_resizable_widget(&card.kind) {
                    card.card_box.set_size_request(itw, ith);
                }
                card.frame.remove_css_class("resizing");
                card.card_box.remove_css_class("resizing");
                card.backdrop.queue_draw();
                if let Some(ref l) = card.launcher {
                    handles.push((l.clone(), tw, th));
                }
                if let Some(ref mg) = card.memory_graph {
                    mgraph_handles.push((mg.clone(), tw, th));
                }
            }
        }
        for (l, tw, th) in handles {
            l.set_frame_size(tw, th, false);
            l.flush_animations_for_test();
            l.set_resizing(false);
        }
        for (mg, tw, th) in mgraph_handles {
            mg.set_frame_size(tw, th);
            mg.flush_animations_for_test();
            mg.set_resizing(false);
        }
        crate::app_launcher_widget::refresh_monitor_launcher_rects(&self.monitor_name, &self.ipc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_widget_layout_json() {
        let raw = r#"[{"id":"c1","type":"clock","size":"small","monitor":0,"x":0,"y":0.25},{"id":"w1","type":"world-clock","size":"medium","monitor":1,"x":0,"y":0}]"#;
        let items: Vec<WidgetItem> = serde_json::from_str(raw).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, "clock");
        assert_eq!(items[1].monitor, 1);
        assert_eq!(items[1].size, "medium");
    }

    #[test]
    fn widget_geometry_matches_gnome_shell_grid() {
        let world = WidgetItem { id: "a".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 0, x: 0.0, y: 0.0, width: None, height: None };
        let clock = WidgetItem { id: "b".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 184.0 / 783.0, width: None, height: None };
        let cal = WidgetItem { id: "c".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: 0.0, y: 368.0 / 783.0, width: None, height: None };
        let weather = WidgetItem { id: "d".into(), kind: "weather".into(), size: "small".into(), monitor: 0, x: 0.0, y: 552.0 / 783.0, width: None, height: None };
        let g0 = compute_widget_geometry(&world, 1920.0, 1080.0, true);
        let g1 = compute_widget_geometry(&clock, 1920.0, 1080.0, true);
        let g2 = compute_widget_geometry(&cal, 1920.0, 1080.0, true);
        let g3 = compute_widget_geometry(&weather, 1920.0, 1080.0, true);
        assert_eq!(g0, (44.0, 44.0, 352.0, 168.0));
        assert_eq!(g1, (44.0, 228.0, 168.0, 168.0));
        assert_eq!(g2, (44.0, 412.0, 168.0, 168.0));
        assert_eq!(g3, (44.0, 596.0, 168.0, 168.0));
    }

    fn rects_overlap(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
        a.0 < b.0 + b.2 && a.0 + a.2 > b.0 && a.1 < b.1 + b.3 && a.1 + a.3 > b.1
    }

    fn assert_no_overlaps(items: &[WidgetItem], _mon: usize, mw: f64, mh: f64, dock_fixed: bool) {
        let rects: Vec<(f64, f64, f64, f64)> = items
            .iter()
            .map(|w| compute_widget_geometry(w, mw, mh, dock_fixed))
            .collect();
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                assert!(
                    !rects_overlap(rects[i], rects[j]),
                    "widgets {i} ({:?}) and {j} ({:?}) overlap",
                    rects[i],
                    rects[j]
                );
            }
        }
    }

    #[test]
    fn workarea_roundtrip_and_clamping() {
        for dock_fixed in [true, false] {
            let area = WidgetWorkArea::compute(1920.0, 1080.0, dock_fixed);
            for size in ["small", "medium"] {
                let (nx, ny) = area.pixel_to_normalized(size, 317.0, 293.0);
                let (px, py, w, h) = area.normalized_to_pixel(size, nx, ny);
                assert!((px - 317.0).abs() <= 1.0);
                assert!((py - 293.0).abs() <= 1.0);
                assert_eq!(w, if size == "medium" { MEDIUM_W } else { SMALL_W });
                assert_eq!(h, CARD_H);

                let (cmin_x, cmin_y) = area.clamp_pixel(size, -100.0, -50.0);
                assert_eq!((cmin_x, cmin_y), (44.0, 44.0));

                let (cmax_x, cmax_y) = area.clamp_pixel(size, 5000.0, 5000.0);
                assert!(cmax_x + w <= 1920.0 - GAP + 1.0);
                assert!(cmax_y + h <= 1080.0 - (if dock_fixed { DOCK_RESERVE_FIXED } else { 0.0 }) - GAP + 1.0);
            }
        }
    }

    #[test]
    fn move_widget_freely_places_arbitrary_pixels_and_clamps() {
        let mut items = vec![
            WidgetItem { id: "a".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "b".into(), kind: "weather".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.0, width: None, height: None },
        ];
        assert!(move_widget_freely(&mut items, 0, "a", 312.0, 275.0, 1920.0, 1080.0, true));
        let ga = compute_widget_geometry(&items[0], 1920.0, 1080.0, true);
        assert!((ga.0 - 312.0).abs() <= 1.0);
        assert!((ga.1 - 275.0).abs() <= 1.0);
        assert_eq!((items[1].x, items[1].y), (0.0, 0.0));
    }

    #[test]
    fn snap_widget_drop_handles_empty_swap_multi_collision_and_right_edge() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let (c2x, c2y) = area.cell_to_pixel(2, 1, "small");
        let (c1x, c1y) = area.cell_to_pixel(1, 0, "small");
        let (n1x, n1y) = area.pixel_to_normalized("small", c1x, c1y);
        let mut items = vec![
            WidgetItem { id: "a".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "b".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: n1x, y: n1y, width: None, height: None },
        ];
        // Drop "a" onto empty cell (2, 1).
        assert!(snap_widget_drop(&mut items, 0, "a", c2x + 12.0, c2y - 10.0, 1920.0, 1080.0, true));
        assert_eq!(compute_widget_geometry(&items[0], 1920.0, 1080.0, true), (c2x, c2y, SMALL_W, CARD_H));

        // Drop "a" onto "b" at (1, 0) -> 1-to-1 swap puts "b" into (2, 1).
        assert!(snap_widget_drop(&mut items, 0, "a", c1x, c1y, 1920.0, 1080.0, true));
        assert_eq!(compute_widget_geometry(&items[0], 1920.0, 1080.0, true), (c1x, c1y, SMALL_W, CARD_H));
        assert_eq!(compute_widget_geometry(&items[1], 1920.0, 1080.0, true), (c2x, c2y, SMALL_W, CARD_H));

        // Drop medium "m" onto two smalls at (0, 0) and (1, 0) -> relocates both smalls with zero overlaps.
        let (s0x, s0y) = area.cell_to_pixel(0, 0, "small");
        let (s1x, s1y) = area.cell_to_pixel(1, 0, "small");
        let (s0nx, s0ny) = area.pixel_to_normalized("small", s0x, s0y);
        let (s1nx, s1ny) = area.pixel_to_normalized("small", s1x, s1y);
        let (m0x, m0y) = area.cell_to_pixel(0, 2, "medium");
        let (m0nx, m0ny) = area.pixel_to_normalized("medium", m0x, m0y);
        let mut multi = vec![
            WidgetItem { id: "s0".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: s0nx, y: s0ny, width: None, height: None },
            WidgetItem { id: "s1".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: s1nx, y: s1ny, width: None, height: None },
            WidgetItem { id: "m".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 0, x: m0nx, y: m0ny, width: None, height: None },
        ];
        assert!(snap_widget_drop(&mut multi, 0, "m", s0x, s0y, 1920.0, 1080.0, true));
        assert_eq!(compute_widget_geometry(&multi[2], 1920.0, 1080.0, true), (s0x, s0y, MEDIUM_W, CARD_H));
        assert_no_overlaps(&multi, 0, 1920.0, 1080.0, true);

        // Right-edge drop clamps medium span cleanly inside grid_cols - 2.
        assert!(snap_widget_drop(&mut multi, 0, "m", 1900.0, 44.0, 1920.0, 1080.0, true));
        let gm = compute_widget_geometry(&multi[2], 1920.0, 1080.0, true);
        let expected_rx = area.cell_to_pixel(area.grid_cols - 2, 0, "medium");
        assert_eq!((gm.0, gm.1), expected_rx);
    }

    #[test]
    fn auto_arrange_packs_without_overlap_preserves_order_and_is_idempotent() {
        let mut empty: Vec<WidgetItem> = Vec::new();
        assert!(!auto_arrange_monitor_widgets(&mut empty, 0, 1920.0, 1080.0, true));

        let mut items = vec![
            WidgetItem { id: "w_bot".into(), kind: "weather".into(), size: "small".into(), monitor: 0, x: 0.02, y: 0.45, width: None, height: None },
            WidgetItem { id: "w_top".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.01, y: 0.03, width: None, height: None },
            WidgetItem { id: "w_mid".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 0, x: 0.03, y: 0.22, width: None, height: None },
            WidgetItem { id: "other_mon".into(), kind: "calendar".into(), size: "small".into(), monitor: 1, x: 0.5, y: 0.5, width: None, height: None },
        ];
        assert!(auto_arrange_monitor_widgets(&mut items, 0, 1920.0, 1080.0, true));
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);
        assert!(items.iter().all(|w| w.monitor == 0));
        // Top widget stays at row 0 before mid and bot, while other_mon packs into column 2.
        let g_top = compute_widget_geometry(&items[1], 1920.0, 1080.0, true);
        let g_mid = compute_widget_geometry(&items[2], 1920.0, 1080.0, true);
        let g_bot = compute_widget_geometry(&items[0], 1920.0, 1080.0, true);
        assert_eq!((g_top.0, g_top.1), (44.0, 44.0));
        assert_eq!((g_mid.0, g_mid.1), (44.0, 228.0));
        assert_eq!((g_bot.0, g_bot.1), (44.0, 412.0));

        // Idempotent on second run.
        let snapshot = items.clone();
        assert!(auto_arrange_monitor_widgets(&mut items, 0, 1920.0, 1080.0, true));
        assert_eq!(items, snapshot);
    }

    #[test]
    fn normalize_synced_widget_layout_deduplicates_mirrors_and_keeps_unique_and_multi_same_kind() {
        // 1. Legacy 2-monitor mirrored layout: monitor 0 & 1 have same 5 kinds -> keeps monitor 0's 5 items.
        let mirrored = vec![
            WidgetItem { id: "wc-1".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 1, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "cl-1".into(), kind: "clock".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.23, width: None, height: None },
            WidgetItem { id: "ca-1".into(), kind: "calendar".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.47, width: None, height: None },
            WidgetItem { id: "we-1".into(), kind: "weather".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.70, width: None, height: None },
            WidgetItem { id: "app-launcher-0-257347705".into(), kind: "app-launcher".into(), size: "custom".into(), monitor: 0, x: 0.97, y: 0.0, width: Some(352.0), height: Some(536.0) },
            WidgetItem { id: "app-launcher-1-354414247".into(), kind: "app-launcher".into(), size: "custom".into(), monitor: 1, x: 0.97, y: 0.0, width: Some(352.0), height: Some(536.0) },
            WidgetItem { id: "wc-0".into(), kind: "world-clock".into(), size: "medium".into(), monitor: 0, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "cl-0".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.23, width: None, height: None },
            WidgetItem { id: "ca-0".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.47, width: None, height: None },
            WidgetItem { id: "we-0".into(), kind: "weather".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.70, width: None, height: None },
        ];
        let deduped = normalize_synced_widget_layout(mirrored);
        assert_eq!(deduped.len(), 5);
        assert!(deduped.iter().all(|w| w.monitor == 0));
        assert!(deduped.iter().any(|w| w.id == "app-launcher-0-257347705"));
        assert!(!deduped.iter().any(|w| w.id == "app-launcher-1-354414247"));

        // 2. Unique kind on monitor 1 (stocks) overlapping clock on monitor 0 is preserved without overlap;
        //    duplicate stocks on monitor 2 is dropped.
        let with_unique = vec![
            WidgetItem { id: "cl-0".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "st-1".into(), kind: "stocks".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "st-2".into(), kind: "stocks".into(), size: "small".into(), monitor: 2, x: 0.0, y: 0.0, width: None, height: None },
        ];
        let merged = normalize_synced_widget_layout(with_unique);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "cl-0");
        assert_eq!(merged[1].id, "st-1");
        assert!(merged.iter().all(|w| w.monitor == 0));
        assert_no_overlaps(&merged, 0, 1920.0, 1080.0, true);

        // 3. Monitor 1 only layout migrates all items to monitor 0.
        let only_m1 = vec![
            WidgetItem { id: "a".into(), kind: "clock".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "b".into(), kind: "weather".into(), size: "small".into(), monitor: 1, x: 0.0, y: 0.3, width: None, height: None },
        ];
        let migrated = normalize_synced_widget_layout(only_m1);
        assert_eq!(migrated.len(), 2);
        assert!(migrated.iter().all(|w| w.monitor == 0));

        // 4. Multiple same-kind widgets intentionally placed on monitor 0 are preserved.
        let same_kind = vec![
            WidgetItem { id: "cl-a".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.0, y: 0.0, width: None, height: None },
            WidgetItem { id: "cl-b".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.2, y: 0.0, width: None, height: None },
        ];
        let preserved = normalize_synced_widget_layout(same_kind.clone());
        assert_eq!(preserved, same_kind);
    }

    #[test]
    fn snap_all_and_resize_resolve_overlaps() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let (c1x, c1y) = area.cell_to_pixel(1, 0, "small");
        let (n1x, n1y) = area.pixel_to_normalized("small", c1x, c1y);
        let mut items = vec![
            WidgetItem { id: "a".into(), kind: "clock".into(), size: "small".into(), monitor: 0, x: 0.01, y: 0.01, width: None, height: None },
            WidgetItem { id: "b".into(), kind: "calendar".into(), size: "small".into(), monitor: 0, x: n1x, y: n1y, width: None, height: None },
        ];
        assert!(snap_all_monitor_widgets_to_grid(&mut items, 0, 1920.0, 1080.0, true, None));
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);

        // Resizing "a" from small -> medium in auto-align mode pushes "b" out cleanly.
        assert!(resize_widget_in_layout(&mut items, "a", "medium", true, 1920.0, 1080.0, true));
        assert_eq!(items[0].size, "medium");
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);

        // Free mode preserves pixel origin (clamped).
        assert!(move_widget_freely(&mut items, 0, "b", 420.0, 310.0, 1920.0, 1080.0, true));
        assert!(resize_widget_in_layout(&mut items, "b", "medium", false, 1920.0, 1080.0, true));
        let gb = compute_widget_geometry(&items[1], 1920.0, 1080.0, true);
        assert!((gb.0 - 420.0).abs() <= 1.0 && (gb.1 - 310.0).abs() <= 1.0);
    }

    #[test]
    fn multi_row_large_custom_and_full_sizing_and_packing() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let large = WidgetItem {
            id: "l1".into(),
            kind: "app-launcher".into(),
            size: "large".into(),
            monitor: 0,
            x: 0.0,
            y: 0.0,
            width: None,
            height: None,
        };
        assert_eq!(area.item_dims(&large), (MEDIUM_W, LARGE_H));
        assert_eq!(area.item_cell_span(&large), (2, 2));
        assert_eq!(
            compute_widget_geometry(&large, 1920.0, 1080.0, true),
            (44.0, 44.0, MEDIUM_W, LARGE_H)
        );

        let full = WidgetItem {
            id: "f1".into(),
            kind: "app-launcher".into(),
            size: "full".into(),
            monitor: 0,
            x: 0.0,
            y: 0.0,
            width: None,
            height: None,
        };
        assert_eq!(area.item_dims(&full), (area.usable_w, area.usable_h));
        assert_eq!(area.item_cell_span(&full), (area.grid_cols, area.grid_rows));

        // Custom clamping & snap-to-full promotion in resize_widget_custom_in_layout.
        let mut items = vec![
            large,
            WidgetItem {
                id: "s1".into(),
                kind: "clock".into(),
                size: "small".into(),
                monitor: 0,
                x: 0.0,
                y: 0.0,
                width: None,
                height: None,
            },
            WidgetItem {
                id: "m1".into(),
                kind: "world-clock".into(),
                size: "medium".into(),
                monitor: 0,
                x: 0.0,
                y: 0.0,
                width: None,
                height: None,
            },
        ];
        assert!(auto_arrange_monitor_widgets(&mut items, 0, 1920.0, 1080.0, true));
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);

        let (cw, ch) = area.clamp_resize_dims(44.0, 44.0, 620.0, 440.0, false);
        assert_eq!((cw, ch), (620.0, 440.0));
        assert!(resize_widget_custom_in_layout(
            &mut items,
            "l1",
            620.0,
            440.0,
            true,
            1920.0,
            1080.0,
            true
        ));
        assert_eq!(items[0].size, "custom");
        assert_eq!(items[0].width, Some(620.0));
        assert_eq!(items[0].height, Some(440.0));
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);

        // Resizing within 12px of full usable area promotes cleanly to "full".
        assert!(resize_widget_custom_in_layout(
            &mut items,
            "l1",
            area.usable_w - 6.0,
            area.usable_h - 4.0,
            false,
            1920.0,
            1080.0,
            true
        ));
        assert_eq!(items[0].size, "full");
        assert_eq!(items[0].width, None);
        assert_eq!(items[0].height, None);
        assert_eq!(
            compute_widget_geometry(&items[0], 1920.0, 1080.0, true),
            (area.left, area.top, area.usable_w.round(), area.usable_h.round())
        );
    }

    #[test]
    fn compute_free_drag_guides_detects_aligned_edges() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let siblings = vec![(44.0, 44.0, 168.0, 168.0)];
        let (vl, hl) = compute_free_drag_guides((45.0, 260.0, 168.0, 168.0), &siblings, &area);
        assert!(vl.contains(&44.0), "left edge should align with 44.0: {vl:?}");
        assert!(hl.is_empty(), "y=260 should not trigger horizontal guide: {hl:?}");
    }

    #[test]
    fn parses_open_meteo_weather_full_minimal_and_edge_cases() {
        let full = br#"{
          "current": {
            "temperature_2m": 12.6,
            "apparent_temperature": 10.4,
            "relative_humidity_2m": 58,
            "weather_code": 85,
            "wind_speed_10m": 3.45
          },
          "daily": {
            "temperature_2m_max": [15.2],
            "temperature_2m_min": [6.8],
            "precipitation_probability_max": [20]
          }
        }"#;
        let snap = parse_open_meteo_weather(full).expect("full Open-Meteo payload should parse");
        assert_eq!(snap.city, "東京");
        assert_eq!(snap.temp_text(), "13°");
        assert_eq!(snap.description, "雪にわか雨");
        assert_eq!(snap.icon_name, "weather-snow-symbolic");
        assert_eq!(snap.range_summary(), "最高 15° / 最低 7°  ·  降水 20%");
        assert_eq!(snap.detail_summary(), "体感 10°  ·  湿度 58%  ·  風 3.5m/s");

        let minimal = br#"{"current": {"temperature_2m": -0.2, "weather_code": 999}}"#;
        let min_snap = parse_open_meteo_weather(minimal).expect("minimal payload should parse");
        assert_eq!(min_snap.temp_text(), "0°");
        assert_eq!(min_snap.description, "不明");
        assert_eq!(min_snap.icon_name, "weather-few-clouds-symbolic");
        assert!(min_snap.range_summary().is_empty());
        assert!(min_snap.detail_summary().is_empty());

        assert!(parse_open_meteo_weather(br#"not json"#).is_none());
        assert!(parse_open_meteo_weather(br#"{"current": {"weather_code": 0}}"#).is_none());

        let sapporo = parse_open_meteo_weather_for(minimal, "札幌").expect("custom city");
        assert_eq!(sapporo.city, "札幌");
        let naha = parse_open_meteo_weather_for(full, "那覇").expect("custom city naha");
        assert_eq!(naha.city, "那覇");
    }

    #[test]
    fn eight_way_resize_handles_all_edges_and_preserves_opposite_anchor() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let right_edge = area.left + area.usable_w;
        let bottom_edge = area.top + area.usable_h;

        // Right-docked launcher expanded leftward via West edge keeps right edge pinned.
        let r_orig_x = right_edge - 352.0;
        let r_orig_y = area.top;
        let (fx, fy, fw, fh) = area.compute_resize_rect(
            ResizeEdge::W,
            r_orig_x,
            r_orig_y,
            352.0,
            536.0,
            -120.0,
            0.0,
            LAUNCHER_MIN_W,
            LAUNCHER_MIN_H,
            false,
            &[],
        );
        assert_eq!((fx, fy, fw, fh), (r_orig_x - 120.0, r_orig_y, 472.0, 536.0));
        assert_eq!(fx + fw, right_edge);

        // Shrinking past minimum clamps cleanly to LAUNCHER_MIN_W while keeping right edge pinned.
        let (sx, sy, sw, sh) = area.compute_resize_rect(
            ResizeEdge::W,
            r_orig_x,
            r_orig_y,
            352.0,
            536.0,
            500.0,
            0.0,
            LAUNCHER_MIN_W,
            LAUNCHER_MIN_H,
            false,
            &[],
        );
        assert_eq!((sw, sh), (LAUNCHER_MIN_W, 536.0));
        assert_eq!(sx + sw, right_edge);
        assert_eq!(sy, r_orig_y);

        // Bottom-right widget resized via NW keeps bottom-right corner pinned.
        let br_x = right_edge - 352.0;
        let br_y = bottom_edge - 352.0;
        let (nwx, nwy, nww, nwh) = area.compute_resize_rect(
            ResizeEdge::NW,
            br_x,
            br_y,
            352.0,
            352.0,
            -100.0,
            -80.0,
            LAUNCHER_MIN_W,
            LAUNCHER_MIN_H,
            false,
            &[],
        );
        assert_eq!((nwx, nwy, nww, nwh), (br_x - 100.0, br_y - 80.0, 452.0, 432.0));
        assert_eq!((nwx + nww, nwy + nwh), (right_edge, bottom_edge));

        // Verify all 8 edges respect bounds and opposite-side anchors.
        let ox = area.left + 240.0;
        let oy = area.top + 220.0;
        let ow = 300.0;
        let oh = 260.0;
        for edge in ResizeEdge::ALL {
            let (rx, ry, rw, rh) = area.compute_resize_rect(
                edge,
                ox,
                oy,
                ow,
                oh,
                if edge.moves_left() { -40.0 } else { 40.0 },
                if edge.moves_top() { -30.0 } else { 30.0 },
                LAUNCHER_MIN_W,
                LAUNCHER_MIN_H,
                false,
                &[],
            );
            assert!(rx >= area.left && rx + rw <= right_edge);
            assert!(ry >= area.top && ry + rh <= bottom_edge);
            assert!(rw >= LAUNCHER_MIN_W && rh >= LAUNCHER_MIN_H);
            if !edge.moves_left() {
                assert_eq!(rx, ox, "left edge moved for {edge:?}");
            }
            if !edge.moves_right() {
                assert_eq!(rx + rw, ox + ow, "right edge moved for {edge:?}");
            }
            if !edge.moves_top() {
                assert_eq!(ry, oy, "top edge moved for {edge:?}");
            }
            if !edge.moves_bottom() {
                assert_eq!(ry + rh, oy + oh, "bottom edge moved for {edge:?}");
            }
        }

        // Shift grid snap snaps width to CELL_STRIDE columns.
        let (gx, gy, gw, gh) = area.compute_resize_rect(
            ResizeEdge::E,
            area.left,
            area.top,
            352.0,
            168.0,
            150.0,
            0.0,
            LAUNCHER_MIN_W,
            LAUNCHER_MIN_H,
            true,
            &[],
        );
        assert_eq!((gx, gy, gw, gh), (area.left, area.top, 536.0, 168.0));

        // Sibling gap magnet snaps within 6px of (sibling_right + GAP = 228.0).
        let siblings = vec![(44.0, 44.0, 168.0, 168.0)];
        let (mx, _, mw, _) = area.compute_resize_rect(
            ResizeEdge::W,
            300.0,
            44.0,
            200.0,
            200.0,
            -69.0, // 300 - 69 = 231, within 6px of 228
            0.0,
            LAUNCHER_MIN_W,
            LAUNCHER_MIN_H,
            false,
            &siblings,
        );
        assert_eq!(mx, 228.0);
        assert_eq!(mx + mw, 500.0);
    }

    #[test]
    fn resize_widget_rect_preserves_origin_and_relocates_only_overlapping_siblings() {
        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        let (cal_x, cal_y) = area.cell_to_pixel(6, 0, "small");
        let (cal_nx, cal_ny) = area.pixel_to_normalized("small", cal_x, cal_y);
        let mut items = vec![
            WidgetItem {
                id: "clock".into(),
                kind: "clock".into(),
                size: "small".into(),
                monitor: 0,
                x: 0.0,
                y: 0.0,
                width: None,
                height: None,
            },
            WidgetItem {
                id: "cal".into(),
                kind: "calendar".into(),
                size: "small".into(),
                monitor: 0,
                x: cal_nx,
                y: cal_ny,
                width: None,
                height: None,
            },
            WidgetItem {
                id: "launcher".into(),
                kind: "app-launcher".into(),
                size: "custom".into(),
                monitor: 0,
                x: 1.0,
                y: 0.0,
                width: Some(352.0),
                height: Some(536.0),
            },
        ];

        // Expand launcher leftward so it overlaps "cal" (1148..1316) while leaving "clock" (44..212) untouched.
        assert!(resize_widget_rect_in_layout(
            &mut items,
            "launcher",
            1200.0,
            area.top,
            700.0,
            536.0,
            true,
            1920.0,
            1080.0,
            true,
        ));

        let g_clock = compute_widget_geometry(&items[0], 1920.0, 1080.0, true);
        let g_cal = compute_widget_geometry(&items[1], 1920.0, 1080.0, true);
        let g_launch = compute_widget_geometry(&items[2], 1920.0, 1080.0, true);

        assert_eq!(g_launch, (1200.0, area.top, 700.0, 536.0));
        assert_eq!(g_clock, (44.0, 44.0, SMALL_W, CARD_H));
        assert_ne!((g_cal.0, g_cal.1), (cal_x, cal_y));
        assert_no_overlaps(&items, 0, 1920.0, 1080.0, true);
    }

    #[test]
    fn rect_spring_converges_and_retargets_without_overshoot() {
        let mut sp = RectSpring::new_settled(44.0, 44.0, 168.0, 168.0);
        assert!(!sp.set_target(44.0, 44.0, 168.0, 168.0, WIDGET_RESIZE_SPRING_OMEGA));
        assert!(sp.set_target(220.0, 120.0, 420.0, 360.0, WIDGET_RESIZE_SPRING_OMEGA));

        let mut prev_w = sp.cur_w;
        for _ in 0..8 {
            assert!(sp.step(1.0 / 60.0));
            assert!(sp.cur_w >= prev_w && sp.cur_w <= 420.0 + 0.05);
            prev_w = sp.cur_w;
        }
        let mid_w = sp.cur_w;
        let vel_w = sp.vel_w;
        assert!(vel_w > 0.0);

        // Mid-flight retarget keeps position & velocity continuous.
        assert!(sp.set_target(100.0, 80.0, 240.0, 220.0, WIDGET_RESIZE_SPRING_OMEGA));
        assert_eq!(sp.cur_w, mid_w);
        assert_eq!(sp.vel_w, vel_w);

        for _ in 0..180 {
            if !sp.step(1.0 / 60.0) {
                break;
            }
        }
        assert!(!sp.active);
        assert_eq!(sp.current_rect(), (100.0, 80.0, 240.0, 220.0));
    }

    #[test]
    fn card_can_reuse_in_place_allows_live_resize_and_blocks_mismatch() {
        let item = WidgetItem {
            id: "launcher-1".into(),
            kind: "app-launcher".into(),
            size: "custom".into(),
            monitor: 0,
            x: 0.0,
            y: 0.0,
            width: Some(420.0),
            height: Some(360.0),
        };
        assert!(card_can_reuse_in_place(
            "launcher-1",
            "app-launcher",
            "small",
            168.0,
            168.0,
            true,
            &item,
            420.0,
            360.0,
        ));
        assert!(!card_can_reuse_in_place(
            "launcher-1",
            "app-launcher",
            "small",
            168.0,
            168.0,
            false,
            &item,
            420.0,
            360.0,
        ));
        assert!(!card_can_reuse_in_place(
            "launcher-2",
            "app-launcher",
            "custom",
            420.0,
            360.0,
            true,
            &item,
            420.0,
            360.0,
        ));
    }

    #[test]
    fn default_widget_layout_is_exact_on_1080p_and_non_overlapping_on_smaller_displays() {
        let items = default_widget_layout();
        assert_eq!(items.len(), 5);
        let refs: Vec<&WidgetItem> = items.iter().collect();

        // 1920x1080 preserves the exact user layout coordinates and zero overlaps.
        let rects_1080 = compute_display_widget_rects(&refs, 1920.0, 1080.0, true);
        assert_eq!(rects_1080[0], (44.0, 44.0, 352.0, 168.0));
        assert_eq!(rects_1080[1], (44.0, 228.0, 168.0, 168.0));
        assert_eq!(rects_1080[2], (44.0, 412.0, 168.0, 168.0));
        assert_eq!(rects_1080[3], (44.0, 596.0, 168.0, 168.0));
        assert_eq!(rects_1080[4], (1148.0, 44.0, 756.0, 368.0));

        for (mw, mh) in [(1920.0, 1080.0), (1600.0, 900.0), (1366.0, 768.0)] {
            let rects = compute_display_widget_rects(&refs, mw, mh, true);
            let area = WidgetWorkArea::compute(mw, mh, true);
            assert_eq!(rects.len(), 5);
            for i in 0..rects.len() {
                let (x, y, w, h) = rects[i];
                assert!(
                    x >= area.left - 0.5
                        && y >= area.top - 0.5
                        && x + w <= area.left + area.usable_w + 1.0
                        && y + h <= area.top + area.usable_h + 1.0,
                    "widget {i} out of workarea on {mw}x{mh}: {:?}",
                    rects[i]
                );
                for j in (i + 1)..rects.len() {
                    assert!(
                        !rects_overlap(rects[i], rects[j]),
                        "widgets {i} ({:?}) and {j} ({:?}) overlap on {mw}x{mh}",
                        rects[i],
                        rects[j]
                    );
                }
            }
        }
    }

    #[test]
    fn memory_graph_widget_is_freely_resizable_with_min_dims_and_in_place_reuse() {
        assert!(is_freely_resizable_widget("memory-graph"));
        assert!(is_freely_resizable_widget("app-launcher"));
        assert!(!is_freely_resizable_widget("clock"));

        let area = WidgetWorkArea::compute(1920.0, 1080.0, true);
        assert_eq!(area.item_min_dims("memory-graph"), (168.0, 168.0));

        let item = WidgetItem {
            id: "mgraph-1".into(),
            kind: "memory-graph".into(),
            size: "custom".into(),
            monitor: 0,
            x: 0.0,
            y: 0.0,
            width: Some(520.0),
            height: Some(360.0),
        };
        assert_eq!(area.item_dims(&item), (520.0, 360.0));
        assert!(card_can_reuse_in_place(
            "mgraph-1",
            "memory-graph",
            "medium",
            352.0,
            168.0,
            true,
            &item,
            520.0,
            360.0,
        ));
    }

    #[test]
    fn parse_desktop_dconf_dump_extracts_all_widget_keys() {
        let dump = r#"
[widgets]
auto-align=false
layout='[{"id":"c1","type":"clock","size":"small","monitor":0,"x":0.02,"y":0.04},{"id":"st1","type":"stocks","size":"medium","monitor":0,"x":0.25,"y":0.04}]'
world-zones=['America/Los_Angeles', 'Asia/Tokyo']
stock-symbols=['AAPL', 'NVDA']
photos-directory='/tmp'
ai-agents=['codex', 'claude']
"#;
        let snap = parse_desktop_dconf_dump(dump);
        assert!(!snap.auto_align);
        let raw_layout = snap.raw_layout.expect("raw_layout should be parsed");
        assert_eq!(raw_layout.len(), 2);
        assert_eq!(raw_layout[0].id, "c1");
        assert_eq!(raw_layout[0].kind, "clock");
        assert_eq!(raw_layout[1].kind, "stocks");
        assert_eq!(snap.layout.len(), 2);
        assert_eq!(
            snap.world_zones,
            vec!["America/Los_Angeles".to_string(), "Asia/Tokyo".to_string()]
        );
        assert_eq!(
            snap.stock_symbols,
            vec!["AAPL".to_string(), "NVDA".to_string()]
        );
        assert_eq!(snap.photos_dir, PathBuf::from("/tmp"));
        assert_eq!(
            snap.ai_agents,
            Some(vec!["codex".to_string(), "claude".to_string()])
        );

        let fallback_snap = parse_desktop_dconf_dump("[widgets]\nphotos-directory='/nonexistent-ringo-photos-dir-for-test'\n");
        assert_eq!(fallback_snap.photos_dir, resolve_photos_dir_str(""));

        let empty_snap = parse_desktop_dconf_dump("");
        assert!(empty_snap.auto_align);
        assert!(empty_snap.raw_layout.is_none());
        assert!(!empty_snap.layout.is_empty());
        assert!(empty_snap.ai_agents.is_none());
    }

    #[test]
    fn card_matches_for_reconcile_tracks_geometry_kind_size_and_context() {
        let clock = WidgetItem {
            id: "c1".into(),
            kind: "clock".into(),
            size: "small".into(),
            monitor: 0,
            x: 0.0,
            y: 0.0,
            width: None,
            height: None,
        };
        assert!(card_matches_for_reconcile(
            "c1", "clock", "small", 168.0, 168.0, false, &clock, 168.0, 168.0,
            false, true, true, true, true, true,
        ));
        assert!(!card_matches_for_reconcile(
            "c1", "clock", "small", 168.0, 168.0, false, &clock, 168.0, 168.0,
            true, false, false, false, false, false,
        ));

        let world = WidgetItem {
            id: "wc1".into(),
            kind: "world-clock".into(),
            size: "medium".into(),
            monitor: 0,
            x: 0.1,
            y: 0.1,
            width: None,
            height: None,
        };
        assert!(card_matches_for_reconcile(
            "wc1", "world-clock", "medium", 352.0, 168.0, false, &world, 352.0, 168.0,
            false, false, true, true, true, true,
        ));
        assert!(!card_matches_for_reconcile(
            "wc1", "world-clock", "medium", 352.0, 168.0, false, &world, 352.0, 168.0,
            false, true, false, false, false, false,
        ));

        let stocks = WidgetItem {
            id: "st1".into(),
            kind: "stocks".into(),
            size: "medium".into(),
            monitor: 0,
            x: 0.2,
            y: 0.1,
            width: None,
            height: None,
        };
        assert!(!card_matches_for_reconcile(
            "st1", "stocks", "medium", 352.0, 168.0, false, &stocks, 352.0, 168.0,
            false, false, true, false, false, false,
        ));
    }
}
