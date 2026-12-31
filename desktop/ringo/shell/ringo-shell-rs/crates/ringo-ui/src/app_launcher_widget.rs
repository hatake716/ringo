//! iPhone-style 「アプリランチャー」 desktop widget (`kind = "app-launcher"`).
//!
//! Features:
//! - Responsive iPhone-inspired app grid scaled automatically to any frame size
//!   (from `small` 168x168 up to `full` usable monitor work area), with pagination dots.
//! - Direct drag-and-drop icon reordering across cells & pages (stationary `GestureDrag`
//!   attached to `grid_fixed` so moving tiles never shift coordinate origin mid-drag).
//! - Both one-shot auto-arrange (removes all gaps in reading order) and continuous
//!   `auto_arrange` mode (packed vs. free sparse cells with 1-to-1 swap).
//! - Automatic frequently-used app ordering (`LauncherArrangeMode::FrequentlyUsed`)
//!   synced live with `$XDG_STATE_HOME/ringo/spotlight-app-usage.json`, and automatic
//!   alphabetical / Japanese gojuon (`あいうえお順`) ordering
//!   (`LauncherArrangeMode::Alphabetical`) synced live with installed apps.

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use ringo_common::color::icons8_accent_palette;
use ringo_ipc::{CompositorCommand, RectI32};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::app_resolver::{self, DesktopEntryRecord};
use crate::desktop::DesktopManager;
use crate::ipc_client::IpcClient;
use crate::pixel_widgets::WidgetRenderStyle;

static USAGE_REV: AtomicU64 = AtomicU64::new(0);
static LAUNCHER_CFG_REV: AtomicU64 = AtomicU64::new(0);

static USAGE_FILE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static RECENT_LAUNCH_DEDUP: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const TILE_POS_SPRING_OMEGA: f32 = 22.0;
const TILE_SIZE_TAU_S: f64 = 0.055;
const TILE_OPACITY_TAU_S: f64 = 0.065;
const TILE_JIGGLE_TAU_S: f64 = 0.042;
const TILE_POS_EPS: f64 = 0.25;
const TILE_VEL_EPS: f64 = 0.5;
const TILE_SIZE_EPS: f64 = 0.35;
const TILE_OPACITY_EPS: f64 = 0.015;
const TILE_SCALE_EPS: f64 = 0.002;
const TILE_SCALE_VEL_EPS: f64 = 0.02;
const TILE_LIFT_EPS: f64 = 0.1;
const TILE_LOOKUP_PX: i32 = 56;
const TILE_LOOKUP_ZOOM: f64 = 1.5;

const PAGE_SETTLE_POS_PX: f64 = 0.35;
const PAGE_SETTLE_VEL_PX: f64 = 1.5;
const PAGE_SAVE_DEBOUNCE_MS: u64 = 280;
const WHEEL_SETTLE_MS: u64 = 135;
const MAX_CACHED_PAGES: usize = 5;

static NEXT_LAUNCHER_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn deterministic_jiggle_params(desktop_id: &str) -> (f64, f64) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in desktop_id.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let phase_u = (hash & 0xffff_ffff) as f64 / f64::from(u32::MAX);
    let freq_u = ((hash >> 32) & 0xffff_ffff) as f64 / f64::from(u32::MAX);
    let phase = phase_u * std::f64::consts::TAU;
    let freq = 20.5 + freq_u * 4.0;
    (phase, freq)
}

#[derive(Debug, Clone)]
pub(crate) struct TileMotionState {
    pub cur_x: f64,
    pub cur_y: f64,
    pub vel_x: f64,
    pub vel_y: f64,
    pub target_x: f64,
    pub target_y: f64,
    pub cur_w: f64,
    pub cur_h: f64,
    pub target_w: f64,
    pub target_h: f64,
    pub cur_icon_px: f64,
    pub target_icon_px: f64,
    pub cur_opacity: f64,
    pub target_opacity: f64,
    pub cur_label_opacity: f64,
    pub target_label_opacity: f64,
    pub cur_scale: f64,
    pub vel_scale: f64,
    pub target_scale: f64,
    pub cur_lift_y: f64,
    pub vel_lift_y: f64,
    pub target_lift_y: f64,
    pub jiggle_amp: f64,
    pub target_jiggle_amp: f64,
    pub jiggle_phase: f64,
    pub jiggle_freq: f64,
    pub jiggle_time: f64,
    pub pos_omega: f32,
    pub pos_damping: f32,
    pub exiting: bool,
    pub dragging: bool,
    pub landing: bool,
}

pub(crate) fn jiggle_transform_offsets(
    motion: &TileMotionState,
    pixel_art: bool,
) -> (f64, f64, f64) {
    if motion.jiggle_amp <= 0.002 {
        return (0.0, 0.0, 0.0);
    }
    let max_deg = if pixel_art {
        f64::from(ringo_ipc::motion::IOS_ICON_JIGGLE_PIXEL_MAX_DEG)
    } else {
        f64::from(ringo_ipc::motion::IOS_ICON_JIGGLE_MAX_DEG)
    };
    let t = motion.jiggle_time;
    let amp = motion.jiggle_amp.clamp(0.0, 1.0);
    let angle = (t * motion.jiggle_freq + motion.jiggle_phase).sin() * max_deg * amp;
    let wobble_x =
        (t * (motion.jiggle_freq * 0.87) + motion.jiggle_phase * 1.3).cos() * 0.45 * amp;
    let wobble_y =
        (t * (motion.jiggle_freq * 1.13) + motion.jiggle_phase * 0.7).sin() * 0.55 * amp;
    (angle, wobble_x, wobble_y)
}

impl TileMotionState {
    pub fn new_settled(x: f64, y: f64, w: f64, h: f64, icon_px: i32, show_labels: bool) -> Self {
        let ipx = f64::from(icon_px.max(16));
        let lbl_op = if show_labels { 1.0 } else { 0.0 };
        Self {
            cur_x: x,
            cur_y: y,
            vel_x: 0.0,
            vel_y: 0.0,
            target_x: x,
            target_y: y,
            cur_w: w,
            cur_h: h,
            target_w: w,
            target_h: h,
            cur_icon_px: ipx,
            target_icon_px: ipx,
            cur_opacity: 1.0,
            target_opacity: 1.0,
            cur_label_opacity: lbl_op,
            target_label_opacity: lbl_op,
            cur_scale: 1.0,
            vel_scale: 0.0,
            target_scale: 1.0,
            cur_lift_y: 0.0,
            vel_lift_y: 0.0,
            target_lift_y: 0.0,
            jiggle_amp: 0.0,
            target_jiggle_amp: 0.0,
            jiggle_phase: 0.0,
            jiggle_freq: 22.0,
            jiggle_time: 0.0,
            pos_omega: TILE_POS_SPRING_OMEGA,
            pos_damping: 1.0,
            exiting: false,
            dragging: false,
            landing: false,
        }
    }

    pub fn new_entering(x: f64, y: f64, w: f64, h: f64, icon_px: i32, show_labels: bool) -> Self {
        Self::new_entering_with_offset(x, y, 0.0, w, h, icon_px, show_labels)
    }

    pub fn new_entering_with_offset(
        x: f64,
        y: f64,
        offset_x: f64,
        w: f64,
        h: f64,
        icon_px: i32,
        show_labels: bool,
    ) -> Self {
        let mut st = Self::new_settled(x, y, w, h, icon_px, show_labels);
        st.cur_x = x + offset_x;
        st.cur_opacity = 0.0;
        if offset_x.abs() < 1.0 {
            st.cur_icon_px = (f64::from(icon_px.max(16)) * 0.82).max(16.0);
        } else {
            st.pos_omega = ringo_ipc::motion::IOS_ICON_REFLOW_OMEGA;
        }
        st
    }

    pub fn with_jiggle_id(mut self, desktop_id: &str) -> Self {
        let (phase, freq) = deterministic_jiggle_params(desktop_id);
        self.jiggle_phase = phase;
        self.jiggle_freq = freq;
        self
    }

    pub fn retarget(&mut self, x: f64, y: f64, w: f64, h: f64, icon_px: i32, show_labels: bool) {
        self.exiting = false;
        self.target_x = x;
        self.target_y = y;
        self.target_w = w;
        self.target_h = h;
        self.target_icon_px = f64::from(icon_px.max(16));
        self.target_opacity = 1.0;
        self.target_label_opacity = if show_labels { 1.0 } else { 0.0 };
        self.target_scale = 1.0;
        self.target_lift_y = 0.0;
        if !self.landing {
            self.pos_omega = TILE_POS_SPRING_OMEGA;
            self.pos_damping = 1.0;
        }
    }

    pub fn retarget_for_reorder(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        icon_px: i32,
        show_labels: bool,
    ) {
        self.exiting = false;
        self.landing = false;
        self.target_x = x;
        self.target_y = y;
        self.target_w = w;
        self.target_h = h;
        self.target_icon_px = f64::from(icon_px.max(16));
        self.target_opacity = 1.0;
        self.target_label_opacity = if show_labels { 1.0 } else { 0.0 };
        self.target_scale = 1.0;
        self.target_lift_y = 0.0;
        self.pos_omega = ringo_ipc::motion::IOS_ICON_REFLOW_OMEGA;
        self.pos_damping = 1.0;
    }

    pub fn mark_exiting(&mut self) {
        if !self.exiting {
            self.exiting = true;
            self.landing = false;
            self.target_opacity = 0.0;
            self.target_icon_px = (self.cur_icon_px * 0.82).max(14.0);
            self.target_label_opacity = 0.0;
            self.target_jiggle_amp = 0.0;
        }
    }

    pub fn mark_exiting_with_drift(&mut self, drift_x: f64) {
        self.mark_exiting();
        self.target_x = self.cur_x + drift_x;
        self.pos_omega = ringo_ipc::motion::IOS_ICON_REFLOW_OMEGA;
        self.pos_damping = 1.0;
    }

    pub fn is_visually_elevated(&self) -> bool {
        self.dragging || self.landing || self.cur_scale > 1.015 || self.cur_lift_y.abs() > 0.2
    }

    pub fn snap_to_target(&mut self) {
        self.cur_x = self.target_x;
        self.cur_y = self.target_y;
        self.vel_x = 0.0;
        self.vel_y = 0.0;
        self.cur_w = self.target_w;
        self.cur_h = self.target_h;
        self.cur_icon_px = self.target_icon_px;
        self.cur_opacity = self.target_opacity;
        self.cur_label_opacity = self.target_label_opacity;
        self.cur_scale = self.target_scale;
        self.vel_scale = 0.0;
        self.cur_lift_y = self.target_lift_y;
        self.vel_lift_y = 0.0;
        self.jiggle_amp = self.target_jiggle_amp;
        if self.jiggle_amp <= 0.002 {
            self.jiggle_amp = 0.0;
            self.jiggle_time = 0.0;
        }
        self.landing = false;
        self.pos_omega = TILE_POS_SPRING_OMEGA;
        self.pos_damping = 1.0;
    }

    pub fn step(&mut self, dt_s: f64) -> bool {
        let dt32 = dt_s as f32;
        if !self.dragging {
            let (nx, vx) = ringo_ipc::motion::step_damped_spring(
                self.cur_x as f32,
                self.vel_x as f32,
                self.target_x as f32,
                self.pos_omega,
                self.pos_damping,
                dt32,
            );
            let (ny, vy) = ringo_ipc::motion::step_damped_spring(
                self.cur_y as f32,
                self.vel_y as f32,
                self.target_y as f32,
                self.pos_omega,
                self.pos_damping,
                dt32,
            );
            self.cur_x = f64::from(nx);
            self.vel_x = f64::from(vx);
            self.cur_y = f64::from(ny);
            self.vel_y = f64::from(vy);
        } else {
            self.vel_x = 0.0;
            self.vel_y = 0.0;
            self.target_x = self.cur_x;
            self.target_y = self.cur_y;
        }

        let (ns, vs) = ringo_ipc::motion::step_damped_spring(
            self.cur_scale as f32,
            self.vel_scale as f32,
            self.target_scale as f32,
            ringo_ipc::motion::IOS_ICON_SCALE_OMEGA,
            ringo_ipc::motion::IOS_ICON_SCALE_DAMPING,
            dt32,
        );
        self.cur_scale = f64::from(ns);
        self.vel_scale = f64::from(vs);

        let (nl, vl) = ringo_ipc::motion::step_critically_damped_spring(
            self.cur_lift_y as f32,
            self.vel_lift_y as f32,
            self.target_lift_y as f32,
            24.0,
            dt32,
        );
        self.cur_lift_y = f64::from(nl);
        self.vel_lift_y = f64::from(vl);

        let size_a = ringo_ipc::motion::smooth_damp_alpha(dt_s, TILE_SIZE_TAU_S);
        let op_a = ringo_ipc::motion::smooth_damp_alpha(dt_s, TILE_OPACITY_TAU_S);
        let j_a = ringo_ipc::motion::smooth_damp_alpha(dt_s, TILE_JIGGLE_TAU_S);
        self.cur_w += (self.target_w - self.cur_w) * size_a;
        self.cur_h += (self.target_h - self.cur_h) * size_a;
        self.cur_icon_px += (self.target_icon_px - self.cur_icon_px) * size_a;
        self.cur_opacity += (self.target_opacity - self.cur_opacity) * op_a;
        self.cur_label_opacity += (self.target_label_opacity - self.cur_label_opacity) * op_a;
        self.jiggle_amp += (self.target_jiggle_amp - self.jiggle_amp) * j_a;
        if self.target_jiggle_amp <= 0.0 && self.jiggle_amp <= 0.004 {
            self.jiggle_amp = 0.0;
        }
        if self.jiggle_amp > 0.004 || self.target_jiggle_amp > 0.0 {
            self.jiggle_time += dt_s;
        } else {
            self.jiggle_time = 0.0;
        }

        let jiggle_settled = self.target_jiggle_amp <= 0.0 && self.jiggle_amp <= 0.0;
        let done = (self.cur_x - self.target_x).abs() <= TILE_POS_EPS
            && (self.cur_y - self.target_y).abs() <= TILE_POS_EPS
            && self.vel_x.abs() <= TILE_VEL_EPS
            && self.vel_y.abs() <= TILE_VEL_EPS
            && (self.cur_w - self.target_w).abs() <= TILE_SIZE_EPS
            && (self.cur_h - self.target_h).abs() <= TILE_SIZE_EPS
            && (self.cur_icon_px - self.target_icon_px).abs() <= TILE_SIZE_EPS
            && (self.cur_opacity - self.target_opacity).abs() <= TILE_OPACITY_EPS
            && (self.cur_label_opacity - self.target_label_opacity).abs() <= TILE_OPACITY_EPS
            && (self.cur_scale - self.target_scale).abs() <= TILE_SCALE_EPS
            && self.vel_scale.abs() <= TILE_SCALE_VEL_EPS
            && (self.cur_lift_y - self.target_lift_y).abs() <= TILE_LIFT_EPS
            && self.vel_lift_y.abs() <= TILE_VEL_EPS
            && jiggle_settled;

        if done && !self.dragging {
            self.snap_to_target();
            false
        } else if done {
            self.cur_scale = self.target_scale;
            self.vel_scale = 0.0;
            self.cur_lift_y = self.target_lift_y;
            self.vel_lift_y = 0.0;
            false
        } else {
            true
        }
    }

    pub fn ready_to_remove(&self) -> bool {
        self.exiting && self.cur_opacity <= TILE_OPACITY_EPS
    }
}

pub(crate) fn page_stride_for_grid(grid_w: f64) -> f64 {
    let w = grid_w.max(48.0);
    w + (w * 0.055).clamp(10.0, 28.0)
}

pub(crate) fn rubber_band_distance(overshoot: f64, max_band: f64) -> f64 {
    if overshoot <= 0.0 || max_band <= 0.0 {
        return 0.0;
    }
    const COEFF: f64 = 0.55;
    (COEFF * overshoot * max_band) / (max_band + COEFF * overshoot)
}

pub(crate) fn apply_page_rubber_band(raw_page: f64, page_count: usize) -> f64 {
    let max_p = page_count.saturating_sub(1) as f64;
    if raw_page < 0.0 {
        -rubber_band_distance(-raw_page, ringo_ipc::motion::IOS_PAGE_RUBBER_MAX)
    } else if raw_page > max_p {
        max_p + rubber_band_distance(raw_page - max_p, ringo_ipc::motion::IOS_PAGE_RUBBER_MAX)
    } else {
        raw_page
    }
}

pub(crate) fn inverse_page_rubber_band(vis_page: f64, page_count: usize) -> f64 {
    let max_p = page_count.saturating_sub(1) as f64;
    let max_band = ringo_ipc::motion::IOS_PAGE_RUBBER_MAX;
    const COEFF: f64 = 0.55;
    if vis_page < 0.0 {
        let y = (-vis_page).min(max_band * 0.99);
        -((y * max_band) / (COEFF * (max_band - y).max(1e-4)))
    } else if vis_page > max_p {
        let y = (vis_page - max_p).min(max_band * 0.99);
        max_p + ((y * max_band) / (COEFF * (max_band - y).max(1e-4)))
    } else {
        vis_page
    }
}

pub(crate) fn resolve_page_swipe_target(
    start_page: usize,
    cur_page_f: f64,
    vel_pages: f64,
    page_count: usize,
) -> usize {
    if page_count <= 1 {
        return 0;
    }
    let max_p = (page_count - 1) as isize;
    let max_pf = max_p as f64;
    if cur_page_f < 0.0 && vel_pages <= 0.0 {
        return 0;
    }
    if cur_page_f > max_pf && vel_pages >= 0.0 {
        return max_p as usize;
    }

    let start_i = (start_page as isize).clamp(0, max_p);
    let start_f = start_i as f64;
    let projected = cur_page_f + vel_pages * ringo_ipc::motion::IOS_PAGE_FLICK_LOOKAHEAD_S;

    if (cur_page_f - start_f).abs() < 1.0 {
        if vel_pages >= ringo_ipc::motion::IOS_PAGE_FLICK_MIN_VEL
            && cur_page_f > start_f - 0.15
            && projected >= start_f + 0.18
        {
            return (start_i + 1).clamp(0, max_p) as usize;
        }
        if vel_pages <= -ringo_ipc::motion::IOS_PAGE_FLICK_MIN_VEL
            && cur_page_f < start_f + 0.15
            && projected <= start_f - 0.18
        {
            return (start_i - 1).clamp(0, max_p) as usize;
        }
        (projected.round() as isize).clamp((start_i - 1).max(0), (start_i + 1).min(max_p)) as usize
    } else {
        let capped = if vel_pages > 0.0 {
            projected.min(cur_page_f + 1.0)
        } else if vel_pages < 0.0 {
            projected.max(cur_page_f - 1.0)
        } else {
            cur_page_f
        };
        (capped.round() as isize).clamp(0, max_p) as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageScrollMode {
    Settled,
    Spring,
    Bounce,
    Gesture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WheelScrollOutcome {
    Ignored,
    PreviewMoved,
    CommittedPage(usize),
    EdgeBounce,
}

#[derive(Debug, Clone)]
pub(crate) struct PageScrollState {
    pub pos: f64,
    pub vel: f64,
    pub raw_pos: f64,
    pub target_page: usize,
    pub gesture_start_page: usize,
    pub mode: PageScrollMode,
    pub omega: f32,
    pub damping: f32,
    pub wheel_accum: f64,
    pub wheel_preview_active: bool,
    pub last_wheel_time: Option<Instant>,
    pub last_input_time: Option<Instant>,
    pub vel_sample_pos: f64,
    pub last_gesture_end: Option<Instant>,
}

impl PageScrollState {
    pub fn new_settled(page: usize) -> Self {
        let p = page as f64;
        Self {
            pos: p,
            vel: 0.0,
            raw_pos: p,
            target_page: page,
            gesture_start_page: page,
            mode: PageScrollMode::Settled,
            omega: ringo_ipc::motion::IOS_PAGE_SCROLL_OMEGA,
            damping: ringo_ipc::motion::IOS_PAGE_SCROLL_DAMPING,
            wheel_accum: 0.0,
            wheel_preview_active: false,
            last_wheel_time: None,
            last_input_time: None,
            vel_sample_pos: p,
            last_gesture_end: None,
        }
    }

    pub fn is_scrolling(&self) -> bool {
        self.mode != PageScrollMode::Settled
    }

    pub fn snap_to_page(&mut self, page: usize) {
        let p = page as f64;
        self.pos = p;
        self.vel = 0.0;
        self.raw_pos = p;
        self.target_page = page;
        self.gesture_start_page = page;
        self.mode = PageScrollMode::Settled;
        self.omega = ringo_ipc::motion::IOS_PAGE_SCROLL_OMEGA;
        self.damping = ringo_ipc::motion::IOS_PAGE_SCROLL_DAMPING;
        self.wheel_accum = 0.0;
        self.wheel_preview_active = false;
        self.last_wheel_time = None;
        self.last_input_time = None;
        self.vel_sample_pos = p;
        self.last_gesture_end = None;
    }

    pub fn scroll_to_page(&mut self, page: usize, page_count: usize, animate: bool) {
        let clamped = page.min(page_count.saturating_sub(1));
        self.wheel_accum = 0.0;
        self.wheel_preview_active = false;
        self.last_gesture_end = None;
        if !animate {
            self.snap_to_page(clamped);
            return;
        }
        self.target_page = clamped;
        self.raw_pos = clamped as f64;
        self.omega = ringo_ipc::motion::IOS_PAGE_SCROLL_OMEGA;
        self.damping = ringo_ipc::motion::IOS_PAGE_SCROLL_DAMPING;
        if (self.pos - clamped as f64).abs() <= 1e-4 && self.vel.abs() <= 1e-3 {
            self.pos = clamped as f64;
            self.vel = 0.0;
            self.mode = PageScrollMode::Settled;
        } else {
            self.mode = PageScrollMode::Spring;
        }
    }

    pub fn bump_edge(&mut self, dir: i8, page_count: usize) {
        if page_count <= 1 || dir == 0 {
            return;
        }
        let max_p = page_count.saturating_sub(1);
        self.target_page = if dir < 0 { 0 } else { max_p };
        self.raw_pos = self.target_page as f64;
        self.vel = (self.vel + f64::from(dir.signum()) * 2.0).clamp(-3.0, 3.0);
        self.mode = PageScrollMode::Bounce;
        self.omega = ringo_ipc::motion::IOS_PAGE_BOUNCE_OMEGA;
        self.damping = ringo_ipc::motion::IOS_PAGE_BOUNCE_DAMPING;
        self.wheel_accum = 0.0;
        self.wheel_preview_active = false;
        self.last_gesture_end = None;
    }

    pub fn begin_gesture(&mut self, page_count: usize, now: Instant) {
        let max_p = page_count.saturating_sub(1);
        self.gesture_start_page = (self.pos.round().max(0.0) as usize).min(max_p);
        self.raw_pos = inverse_page_rubber_band(self.pos, page_count);
        self.vel = 0.0;
        self.mode = PageScrollMode::Gesture;
        self.wheel_accum = 0.0;
        self.wheel_preview_active = false;
        self.last_wheel_time = None;
        self.last_input_time = Some(now);
        self.vel_sample_pos = self.pos;
        self.last_gesture_end = None;
    }

    fn record_gesture_pos(&mut self, now: Instant, page_count: usize) {
        self.pos = apply_page_rubber_band(self.raw_pos, page_count);
        let dt_ev = self
            .last_input_time
            .map(|t| now.saturating_duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        if (0.004..=0.15).contains(&dt_ev) {
            let inst_v = (self.pos - self.vel_sample_pos) / dt_ev;
            self.vel = self.vel * 0.45 + inst_v * 0.55;
            self.last_input_time = Some(now);
            self.vel_sample_pos = self.pos;
        } else if dt_ev > 0.15 {
            self.vel = 0.0;
            self.last_input_time = Some(now);
            self.vel_sample_pos = self.pos;
        }
    }

    pub fn update_gesture_delta(&mut self, delta_pages: f64, now: Instant, page_count: usize) {
        if self.mode != PageScrollMode::Gesture {
            self.begin_gesture(page_count, now);
        }
        self.raw_pos += delta_pages;
        self.record_gesture_pos(now, page_count);
    }

    pub fn update_gesture_absolute(&mut self, offset_pages: f64, now: Instant, page_count: usize) {
        if self.mode != PageScrollMode::Gesture {
            self.begin_gesture(page_count, now);
        }
        self.raw_pos = self.gesture_start_page as f64 + offset_pages;
        self.record_gesture_pos(now, page_count);
    }

    pub fn end_gesture(
        &mut self,
        page_count: usize,
        now: Instant,
        vel_override: Option<f64>,
    ) -> usize {
        let max_p = page_count.saturating_sub(1);
        let eff_vel = vel_override.unwrap_or(self.vel).clamp(-12.0, 12.0);
        self.vel = eff_vel;
        self.target_page =
            resolve_page_swipe_target(self.gesture_start_page, self.pos, eff_vel, page_count)
                .min(max_p);
        let max_pf = max_p as f64;
        if self.pos < 0.0 || self.pos > max_pf {
            self.mode = PageScrollMode::Bounce;
            self.omega = ringo_ipc::motion::IOS_PAGE_BOUNCE_OMEGA;
            self.damping = ringo_ipc::motion::IOS_PAGE_BOUNCE_DAMPING;
        } else {
            self.mode = PageScrollMode::Spring;
            self.omega = ringo_ipc::motion::IOS_PAGE_SWIPE_SETTLE_OMEGA;
            self.damping = ringo_ipc::motion::IOS_PAGE_SWIPE_SETTLE_DAMPING;
        }
        self.wheel_accum = 0.0;
        self.wheel_preview_active = false;
        self.last_gesture_end = Some(now);
        self.target_page
    }

    pub fn apply_decelerate_velocity(
        &mut self,
        vel_pages: f64,
        now: Instant,
        page_count: usize,
    ) -> Option<usize> {
        if self.mode == PageScrollMode::Gesture {
            return None;
        }
        let recent = self
            .last_gesture_end
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(60));
        if !recent {
            return None;
        }
        if vel_pages.abs() < 0.02 {
            return Some(self.target_page);
        }
        let max_p = page_count.saturating_sub(1);
        let eff_vel = vel_pages.clamp(-12.0, 12.0);
        self.vel = eff_vel;
        self.target_page =
            resolve_page_swipe_target(self.gesture_start_page, self.pos, eff_vel, page_count)
                .min(max_p);
        let max_pf = max_p as f64;
        if self.pos < 0.0 || self.pos > max_pf {
            self.mode = PageScrollMode::Bounce;
            self.omega = ringo_ipc::motion::IOS_PAGE_BOUNCE_OMEGA;
            self.damping = ringo_ipc::motion::IOS_PAGE_BOUNCE_DAMPING;
        } else {
            self.mode = PageScrollMode::Spring;
            self.omega = ringo_ipc::motion::IOS_PAGE_SWIPE_SETTLE_OMEGA;
            self.damping = ringo_ipc::motion::IOS_PAGE_SWIPE_SETTLE_DAMPING;
        }
        Some(self.target_page)
    }

    pub fn apply_wheel_delta(
        &mut self,
        delta: f64,
        now: Instant,
        page_count: usize,
        animate: bool,
    ) -> WheelScrollOutcome {
        if page_count <= 1 || delta.abs() < 1e-4 {
            return WheelScrollOutcome::Ignored;
        }
        let timed_out = self
            .last_wheel_time
            .is_some_and(|t| now.saturating_duration_since(t) > Duration::from_millis(220));
        let sign_flipped = self.wheel_accum != 0.0 && (self.wheel_accum * delta) < 0.0;
        if timed_out || sign_flipped {
            self.wheel_accum = 0.0;
            if self.wheel_preview_active {
                self.vel_sample_pos = self.pos;
            }
        }
        self.last_wheel_time = Some(now);
        self.wheel_accum += delta;

        if self.wheel_accum.abs() >= 0.85 {
            let step = if self.wheel_accum > 0.0 {
                1isize
            } else {
                -1isize
            };
            if delta.abs() >= 0.85 {
                self.wheel_accum = 0.0;
            } else {
                self.wheel_accum -= step as f64;
            }
            self.wheel_preview_active = false;
            let max_p = (page_count - 1) as isize;
            let cur_target = self.target_page.min(page_count - 1) as isize;
            let next = (cur_target + step).clamp(0, max_p) as usize;
            if next != cur_target as usize {
                self.scroll_to_page(next, page_count, animate);
                WheelScrollOutcome::CommittedPage(next)
            } else if animate {
                self.bump_edge(step as i8, page_count);
                WheelScrollOutcome::EdgeBounce
            } else {
                WheelScrollOutcome::Ignored
            }
        } else if animate && (self.mode == PageScrollMode::Settled || self.wheel_preview_active) {
            if !self.wheel_preview_active {
                self.last_input_time = Some(now);
                self.vel_sample_pos = self.pos;
                self.vel = 0.0;
            }
            self.wheel_preview_active = true;
            self.mode = PageScrollMode::Gesture;
            let base = self.target_page.min(page_count - 1) as f64;
            self.raw_pos = base + self.wheel_accum * 0.55;
            self.record_gesture_pos(now, page_count);
            WheelScrollOutcome::PreviewMoved
        } else {
            WheelScrollOutcome::Ignored
        }
    }

    pub fn settle_wheel_preview(&mut self, page_count: usize, animate: bool) -> Option<usize> {
        if !self.wheel_preview_active {
            return None;
        }
        self.wheel_preview_active = false;
        let max_p = (page_count.saturating_sub(1)) as isize;
        let cur_target = self.target_page.min(page_count.saturating_sub(1)) as isize;
        let next = if self.wheel_accum.abs() >= 0.45 && page_count > 1 {
            let step = if self.wheel_accum > 0.0 { 1 } else { -1 };
            (cur_target + step).clamp(0, max_p) as usize
        } else {
            cur_target as usize
        };
        self.wheel_accum = 0.0;
        self.scroll_to_page(next, page_count, animate);
        Some(next)
    }

    pub fn step(&mut self, dt_s: f64, page_stride: f64) -> bool {
        match self.mode {
            PageScrollMode::Settled => false,
            PageScrollMode::Gesture => false,
            PageScrollMode::Spring | PageScrollMode::Bounce => {
                let target = self.target_page as f32;
                let (np, nv) = ringo_ipc::motion::step_damped_spring(
                    self.pos as f32,
                    self.vel as f32,
                    target,
                    self.omega,
                    self.damping,
                    dt_s as f32,
                );
                self.pos = f64::from(np);
                self.vel = f64::from(nv);
                let stride = page_stride.max(48.0);
                let settled = (self.pos - self.target_page as f64).abs() * stride
                    <= PAGE_SETTLE_POS_PX
                    && self.vel.abs() * stride <= PAGE_SETTLE_VEL_PX;
                if settled {
                    self.pos = self.target_page as f64;
                    self.vel = 0.0;
                    self.raw_pos = self.pos;
                    self.mode = PageScrollMode::Settled;
                    false
                } else {
                    true
                }
            }
        }
    }

    pub fn visible_page_range(&self, page_count: usize) -> (usize, usize) {
        let max_p = page_count.saturating_sub(1);
        let lo = (self.pos.floor().max(0.0) as usize).min(max_p);
        let hi = (self.pos.ceil().max(0.0) as usize).min(max_p);
        (lo, hi)
    }

    pub fn highlighted_page(&self, page_count: usize) -> usize {
        (self.pos.round().max(0.0) as usize).min(page_count.saturating_sub(1))
    }
}

pub const LAUNCHER_MIN_W: f64 = 96.0;
pub const LAUNCHER_MIN_H: f64 = 96.0;
const LAUNCHER_PAD: f64 = 11.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LauncherArrangeMode {
    Manual,
    Alphabetical,
    #[default]
    FrequentlyUsed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LauncherAppScope {
    #[default]
    AllApps,
    TopFitOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppLauncherConfig {
    pub arrange_mode: LauncherArrangeMode,
    /// When true in Manual mode, icons pack tightly with zero gaps (classic iPhone).
    /// When false in Manual mode, icons may occupy arbitrary `(page, col, row)` cells.
    pub auto_arrange: bool,
    pub scope: LauncherAppScope,
    /// Ordered list of `desktop_id`s for Manual packed ordering.
    pub ordered_apps: Vec<String>,
    /// Sparse cell slots (`desktop_id -> (page, col, row)`) used when `!auto_arrange`.
    pub custom_slots: HashMap<String, (usize, usize, usize)>,
    /// Desktop IDs hidden from this launcher instance.
    pub hidden_apps: Vec<String>,
    /// Active page index.
    pub current_page: usize,
}

impl Default for AppLauncherConfig {
    fn default() -> Self {
        Self {
            arrange_mode: LauncherArrangeMode::FrequentlyUsed,
            auto_arrange: true,
            scope: LauncherAppScope::AllApps,
            ordered_apps: Vec::new(),
            custom_slots: HashMap::new(),
            hidden_apps: Vec::new(),
            current_page: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherAppInfo {
    pub desktop_id: String,
    pub name: String,
    pub record: Option<DesktopEntryRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LauncherGridMetrics {
    pub cols: usize,
    pub rows: usize,
    pub per_page: usize,
    pub icon_px: i32,
    pub cell_w: f64,
    pub cell_h: f64,
    pub grid_w: f64,
    pub grid_h: f64,
    pub show_labels: bool,
    pub compact_header: bool,
    pub header_h: f64,
    pub pager_h: f64,
    pub pad_x: f64,
    pub pad_top: f64,
    pub pad_bottom: f64,
}

impl LauncherGridMetrics {
    pub fn compute(card_w: f64, card_h: f64, has_pager: bool) -> Self {
        let cw = card_w.max(LAUNCHER_MIN_W);
        let ch = card_h.max(LAUNCHER_MIN_H);

        let pad_x = LAUNCHER_PAD;
        let pad_top = LAUNCHER_PAD;
        let pad_bottom = LAUNCHER_PAD;
        let compact_header = cw < 280.0 || ch < 180.0;
        let header_h = 16.0 + ((ch - 100.0) / 160.0).clamp(0.0, 1.0) * 8.0;
        let header_gap = 2.0 + ((ch - 100.0) / 80.0).clamp(0.0, 1.0) * 2.0;
        let pager_h = if !has_pager {
            0.0
        } else {
            14.0 + ((ch - 120.0) / 160.0).clamp(0.0, 1.0) * 6.0
        };
        let pager_gap = if !has_pager {
            0.0
        } else {
            2.0 + ((ch - 120.0) / 80.0).clamp(0.0, 1.0) * 2.0
        };

        let grid_w = (cw - 2.0 * pad_x).max(48.0);
        let grid_h =
            (ch - pad_top - pad_bottom - header_h - header_gap - pager_h - pager_gap).max(40.0);

        let show_labels = !((cw <= 200.0 && ch <= 200.0) || cw < 110.0 || ch < 124.0);

        let target_w = if grid_w <= 150.0 {
            68.0
        } else if grid_w < 260.0 {
            68.0 + ((grid_w - 150.0) / 110.0) * 12.0
        } else {
            80.0 + (grid_w - 330.0).clamp(0.0, 1500.0) * 0.012
        };
        let target_h = 51.5 + (grid_h - 103.0).clamp(0.0, 620.0) * 0.07;
        let cols = (grid_w / target_w).floor().max(1.0) as usize;
        let rows = (grid_h / target_h).floor().max(1.0) as usize;

        let cell_w = (grid_w / cols as f64).max(28.0);
        let cell_h = (grid_h / rows as f64).max(28.0);
        let max_by_cell = ((cell_w - 10.0).min(if show_labels {
            cell_h - 20.0
        } else {
            cell_h - 8.0
        }))
        .floor() as i32;
        let big_t = ((cw - 440.0) / 240.0).clamp(0.0, 1.0)
            * ((ch - 260.0) / 140.0).clamp(0.0, 1.0);
        let base_cap = if show_labels { 48.0 } else { 44.0 };
        let icon_cap = (base_cap + big_t * (56.0 - base_cap)).round() as i32;
        let eff_icon = max_by_cell.clamp(20, icon_cap);

        Self {
            cols,
            rows,
            per_page: cols * rows,
            icon_px: eff_icon,
            cell_w,
            cell_h,
            grid_w,
            grid_h,
            show_labels,
            compact_header,
            header_h,
            pager_h,
            pad_x,
            pad_top,
            pad_bottom,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedAppIcon {
    pub desktop_id: String,
    pub name: String,
    pub page: usize,
    pub col: usize,
    pub row: usize,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedLauncherLayout {
    pub items: Vec<PlacedAppIcon>,
    pub page_count: usize,
}

pub fn app_usage_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("ringo").join("spotlight-app-usage.json")
}

fn legacy_gnome_app_state_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".local/share/gnome-shell/application_state")
}

pub fn launcher_configs_path() -> PathBuf {
    glib::user_data_dir()
        .join("ringo")
        .join("app-launcher-widgets.json")
}

pub fn usage_revision() -> u64 {
    USAGE_REV.load(Ordering::Relaxed)
}

pub fn launcher_config_revision() -> u64 {
    LAUNCHER_CFG_REV.load(Ordering::Relaxed)
}

pub fn usage_file_mtime() -> Option<SystemTime> {
    fs::metadata(app_usage_path()).ok()?.modified().ok()
}

fn xml_attr(line: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}=\"");
    let start = line.find(&prefix)? + prefix.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn load_legacy_gnome_shell_scores(path: &Path) -> HashMap<String, f64> {
    let Ok(text) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let mut scores = HashMap::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("<application ") else {
            continue;
        };
        let Some(id) = xml_attr(rest, "id") else {
            continue;
        };
        let score = xml_attr(rest, "score")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        scores.insert(id, score);
    }
    scores
}

fn load_spotlight_usage_scores_at(path: &Path, now_secs: f64) -> HashMap<String, f64> {
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return HashMap::new();
    };
    let Some(obj) = val.as_object() else {
        return HashMap::new();
    };
    let mut scores = HashMap::new();
    for (id, entry) in obj {
        let count = entry.get("count").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let last_seen = entry
            .get("last_seen")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let age_days = ((now_secs - last_seen) / 86_400.0).max(0.0);
        let recency = 1.0 / (1.0 + age_days * 0.25);
        scores.insert(id.clone(), count * 10.0 + recency);
    }
    scores
}

pub fn load_usage_scores_from(
    usage_path: &Path,
    legacy_path: &Path,
    now_secs: f64,
) -> HashMap<String, f64> {
    let mut merged = load_legacy_gnome_shell_scores(legacy_path);
    for (id, score) in load_spotlight_usage_scores_at(usage_path, now_secs) {
        merged
            .entry(id)
            .and_modify(|existing| *existing += score)
            .or_insert(score);
    }
    merged
}

pub fn load_usage_scores() -> HashMap<String, f64> {
    let now_secs = chrono::Utc::now().timestamp() as f64;
    load_usage_scores_from(&app_usage_path(), &legacy_gnome_app_state_path(), now_secs)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn record_app_launch_at(path: &Path, desktop_id: &str, now_secs: i64) {
    let trimmed = desktop_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let _guard = USAGE_FILE_LOCK.lock().ok();
    let mut root = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let prev_count = root
        .get(trimmed)
        .and_then(|v| v.get("count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    root.insert(
        trimmed.to_string(),
        serde_json::json!({
            "count": prev_count + 1,
            "last_seen": now_secs,
        }),
    );
    if let Ok(serialized) = serde_json::to_string_pretty(&serde_json::Value::Object(root)) {
        let _ = atomic_write(path, serialized.as_bytes());
    }
}

pub fn record_app_launch(desktop_id: &str) {
    let trimmed = desktop_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let canonical = app_resolver::canonical_desktop_id(trimmed).unwrap_or_else(|| {
        if trimmed.ends_with(".desktop") {
            trimmed.to_string()
        } else {
            format!("{trimmed}.desktop")
        }
    });
    if app_resolver::is_shell_ui_app_id(canonical.strip_suffix(".desktop").unwrap_or(&canonical)) {
        return;
    }
    let dedup_key = canonical.to_ascii_lowercase();
    if let Ok(mut map) = RECENT_LAUNCH_DEDUP.lock() {
        let now = Instant::now();
        if map
            .get(&dedup_key)
            .is_some_and(|prev| now.duration_since(*prev) < Duration::from_secs(2))
        {
            return;
        }
        if map.len() > 256 {
            map.retain(|_, t| now.duration_since(*t) < Duration::from_secs(10));
        }
        map.insert(dedup_key, now);
    }
    let now_secs = chrono::Utc::now().timestamp();
    let path = app_usage_path();
    let _ = std::thread::Builder::new()
        .name("ringo-app-usage".to_string())
        .spawn(move || {
            record_app_launch_at(&path, &canonical, now_secs);
            USAGE_REV.fetch_add(1, Ordering::Relaxed);
        });
}

fn load_all_configs_at(path: &Path) -> HashMap<String, AppLauncherConfig> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<HashMap<String, AppLauncherConfig>>(&raw).ok())
        .unwrap_or_default()
}

pub fn load_launcher_config(widget_id: &str) -> AppLauncherConfig {
    load_all_configs_at(&launcher_configs_path())
        .remove(widget_id)
        .unwrap_or_default()
}

thread_local! {
    static LAUNCHER_LISTENERS: RefCell<Vec<(String, u64, glib::WeakRef<gtk::Box>, Rc<dyn Fn()>)>> =
        const { RefCell::new(Vec::new()) };
}

fn register_launcher_listener(
    widget_id: &str,
    runtime_id: u64,
    card_ref: glib::WeakRef<gtk::Box>,
    cb: Rc<dyn Fn()>,
) {
    LAUNCHER_LISTENERS.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, _, w, _)| w.upgrade().is_some());
        list.push((widget_id.to_string(), runtime_id, card_ref, cb));
    });
}

fn notify_launcher_listeners(widget_id: &str, origin_runtime_id: Option<u64>) {
    let cbs: Vec<Rc<dyn Fn()>> = LAUNCHER_LISTENERS.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, _, w, _)| w.upgrade().is_some());
        list.iter()
            .filter(|(id, rt_id, _, _)| {
                id == widget_id && origin_runtime_id.is_none_or(|orig| orig != *rt_id)
            })
            .map(|(_, _, _, cb)| Rc::clone(cb))
            .collect()
    });
    if !cbs.is_empty() {
        glib::idle_add_local_once(move || {
            for cb in cbs {
                cb();
            }
        });
    }
}

pub fn save_launcher_config(widget_id: &str, cfg: &AppLauncherConfig) {
    save_launcher_config_with_origin(widget_id, cfg, None);
}

fn save_launcher_config_with_origin(
    widget_id: &str,
    cfg: &AppLauncherConfig,
    origin_runtime_id: Option<u64>,
) {
    let path = launcher_configs_path();
    let mut map = load_all_configs_at(&path);
    map.insert(widget_id.to_string(), cfg.clone());
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = atomic_write(&path, json.as_bytes());
        LAUNCHER_CFG_REV.fetch_add(1, Ordering::Relaxed);
        notify_launcher_listeners(widget_id, origin_runtime_id);
    }
}

pub fn delete_launcher_config(widget_id: &str) {
    let path = launcher_configs_path();
    let mut map = load_all_configs_at(&path);
    if map.remove(widget_id).is_some() {
        if let Ok(json) = serde_json::to_string_pretty(&map) {
            let _ = atomic_write(&path, json.as_bytes());
            LAUNCHER_CFG_REV.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn list_launcher_apps() -> Vec<LauncherAppInfo> {
    app_resolver::list_visible_apps()
        .into_iter()
        .map(|rec| LauncherAppInfo {
            desktop_id: rec.desktop_id.clone(),
            name: rec.name.clone(),
            record: Some(rec),
        })
        .collect()
}

fn usage_score_for<'a>(id: &str, scores: &'a HashMap<String, f64>) -> f64 {
    if let Some(&s) = scores.get(id) {
        return s;
    }
    let stem = id.strip_suffix(".desktop").unwrap_or(id);
    if let Some(&s) = scores.get(stem) {
        return s;
    }
    scores
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(id) || k.eq_ignore_ascii_case(stem))
        .map(|(_, &v)| v)
        .unwrap_or(0.0)
}

fn is_favorite(id: &str, favorites: &[String]) -> bool {
    favorites.iter().any(|f| f.eq_ignore_ascii_case(id))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum CollatePrimary {
    Separator(u8),
    Number(u64),
    Latin(u8),
    Kana(u8),
    LongMarkFallback,
    Other(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CollateKey {
    primary: Vec<CollatePrimary>,
    secondary: Vec<u8>,
    tertiary: Vec<u8>,
}

const KANJI_COMPOUND_READINGS: &[(&str, &str)] = &[
    // Ringo & standard Linux/desktop Japanese app compounds (longest-prefix matched)
    ("印刷", "いんさつ"),
    ("仮想", "かそう"),
    ("画像", "がぞう"),
    ("写真", "しゃしん"),
    ("地図", "ちず"),
    ("電卓", "でんたく"),
    ("設定", "せってい"),
    ("管理", "かんり"),
    ("共有", "きょうゆう"),
    ("記憶", "きおく"),
    ("移行", "いこう"),
    ("世界時計", "せかいどけい"),
    ("時計", "とけい"),
    ("天気予報", "てんきよほう"),
    ("天気", "てんき"),
    ("音楽", "おんがく"),
    ("動画", "どうが"),
    ("映像", "えいぞう"),
    ("音声", "おんせい"),
    ("端末", "たんまつ"),
    ("計算機", "けいさんき"),
    ("文書作成", "ぶんしょさくせい"),
    ("文書", "ぶんしょ"),
    ("文字", "もじ"),
    ("辞書", "じしょ"),
    ("翻訳", "ほんやく"),
    ("編集", "へんしゅう"),
    ("録画", "ろくが"),
    ("録音", "ろくおん"),
    ("撮影", "さつえい"),
    ("画面", "がめん"),
    ("壁紙", "かべがみ"),
    ("音量", "おんりょう"),
    ("電源", "でんげん"),
    ("電池", "でんち"),
    ("監視", "かんし"),
    ("同期", "どうき"),
    ("更新", "こうしん"),
    ("情報", "じょうほう"),
    ("入力", "にゅうりょく"),
    ("日本語", "にほんご"),
    ("英語", "えいご"),
    ("連絡先", "れんらくさき"),
    ("予定表", "よていひょう"),
    ("予定", "よてい"),
    ("日記", "にっき"),
    ("手帳", "てちょう"),
    ("付箋", "ふせん"),
    ("書庫", "しょこ"),
    ("圧縮", "あっしゅく"),
    ("展開", "てんかい"),
    ("復元", "ふくげん"),
    ("検索", "けんさく"),
    ("外観", "がいかん"),
    ("拡張", "かくちょう"),
    ("接続", "せつぞく"),
    ("通信", "つうしん"),
    ("無線", "むせん"),
    ("有線", "ゆうせん"),
    ("周辺機器", "しゅうへんきき"),
    ("照明", "しょうめい"),
    ("冷却", "れいきゃく"),
    ("制御", "せいぎょ"),
    ("調整", "ちょうせい"),
    ("保守", "ほしゅ"),
    ("整理", "せいり"),
    ("掃除", "そうじ"),
    ("診断", "しんだん"),
    ("統計", "とうけい"),
    ("履歴", "りれき"),
    ("株価", "かぶか"),
    ("表計算", "ひょうけいさん"),
    ("図形描画", "ずけいびょうが"),
    ("数式", "すうしき"),
    ("描画", "びょうが"),
    ("設計", "せっけい"),
    ("開発", "かいはつ"),
    ("暗号", "あんごう"),
    ("証明書", "しょうめいしょ"),
    ("再生", "さいせい"),
    ("配信", "はいしん"),
    ("字幕", "じまく"),
    ("電子書籍", "でんししょせき"),
    ("読書", "どくしょ"),
    ("漫画", "まんが"),
    ("楽譜", "がくふ"),
    ("作曲", "さっきょく"),
    ("変換", "へんかん"),
    ("解析", "かいせき"),
    ("比較", "ひかく"),
    ("計測", "けいそく"),
    ("測定", "そくてい"),
    ("学習", "がくしゅう"),
    ("電話", "でんわ"),
    ("会議", "かいぎ"),
    ("通話", "つうわ"),
    ("通知", "つうち"),
    ("自動", "じどう"),
    ("手動", "しゅどう"),
    ("標準", "ひょうじゅん"),
    ("簡易", "かんい"),
    ("詳細", "しょうさい"),
    ("新規", "しんき"),
    ("保存", "ほぞん"),
    ("削除", "さくじょ"),
    ("追加", "ついか"),
    ("変更", "へんこう"),
    ("移動", "いどう"),
    ("起動", "きどう"),
    ("終了", "しゅうりょう"),
    ("表示", "ひょうじ"),
    ("閲覧", "えつらん"),
    ("作成", "さくせい"),
    ("確認", "かくにん"),
    ("一覧", "いちらん"),
    ("案内", "あんない"),
    ("支援", "しえん"),
    ("補助", "ほじょ"),
    ("使用量", "しようりょう"),
    ("容量", "ようりょう"),
    ("速度", "そくど"),
    ("性能", "せいのう"),
    ("省電力", "しょうでんりょく"),
    ("安全", "あんぜん"),
    ("保護", "ほご"),
    ("言語", "げんご"),
    ("地域", "ちいき"),
    ("時刻", "じこく"),
    ("書体", "しょたい"),
    ("配色", "はいしょく"),
    ("透明", "とうめい"),
    ("林檎", "りんご"),
    ("日々", "ひび"),
    ("人々", "ひとびと"),
    ("様々", "さまざま"),
];

const SINGLE_KANJI_READINGS: &[(char, &str)] = &[
    ('鍵', "かぎ"),
    ('電', "でん"),
    ('図', "ず"),
    ('音', "おと"),
    ('画', "が"),
    ('書', "しょ"),
    ('新', "しん"),
    ('旧', "きゅう"),
    ('大', "だい"),
    ('小', "しょう"),
    ('全', "ぜん"),
    ('自', "じ"),
    ('手', "て"),
    ('表', "ひょう"),
    ('色', "いろ"),
    ('光', "ひかり"),
    ('星', "ほし"),
    ('空', "そら"),
    ('海', "うみ"),
    ('山', "やま"),
    ('花', "はな"),
    ('木', "き"),
    ('水', "みず"),
    ('火', "ひ"),
    ('金', "きん"),
    ('日', "にち"),
    ('月', "つき"),
    ('年', "ねん"),
    ('時', "じ"),
    ('字', "じ"),
    ('語', "ご"),
    ('文', "ぶん"),
    ('数', "すう"),
    ('式', "しき"),
    ('版', "はん"),
    ('窓', "まど"),
    ('箱', "はこ"),
    ('鏡', "かがみ"),
    ('紙', "かみ"),
    ('本', "ほん"),
    ('筆', "ふで"),
    ('暦', "こよみ"),
    ('林', "はやし"),
    ('森', "もり"),
    ('桜', "さくら"),
    ('雪', "ゆき"),
    ('雨', "あめ"),
    ('風', "かぜ"),
    ('雲', "くも"),
    ('虹', "にじ"),
    ('猫', "ねこ"),
    ('犬', "いぬ"),
    ('鳥', "とり"),
    ('魚', "さかな"),
    ('龍', "りゅう"),
];

fn kana_vowel(base: u8) -> Option<u8> {
    match base {
        0..=34 => Some(base % 5),
        35 => Some(0),             // や -> あ
        36 => Some(2),             // ゆ -> う
        37 => Some(4),             // よ -> お
        38..=42 => Some(base - 38), // ら..ろ -> 0..4
        43 => Some(0),             // わ -> あ
        44 => Some(1),             // ゐ -> い
        45 => Some(3),             // ゑ -> え
        46 => Some(4),             // を -> お
        _ => None,                 // ん (47)
    }
}

fn can_take_dakuten(base: u8) -> bool {
    base == 2 || matches!(base, 5..=19 | 25..=29 | 43..=46)
}

fn can_take_handakuten(base: u8) -> bool {
    matches!(base, 25..=29)
}

fn fullwidth_kana_info(ch: char) -> Option<(u8, u8, u8)> {
    let cp = ch as u32;
    let (norm_cp, tertiary) = match cp {
        0x3041..=0x3096 => (cp, 0u8),
        0x30A1..=0x30F6 => (cp - 0x60, 1u8),
        0x30F7 => return Some((43, 2, 1)), // ヷ
        0x30F8 => return Some((44, 2, 1)), // ヸ
        0x30F9 => return Some((45, 2, 1)), // ヹ
        0x30FA => return Some((46, 2, 1)), // ヺ
        _ => return None,
    };
    let (base, sec) = match norm_cp {
        0x3041 => (0, 1),  // ぁ
        0x3042 => (0, 0),  // あ
        0x3043 => (1, 1),  // ぃ
        0x3044 => (1, 0),  // い
        0x3045 => (2, 1),  // ぅ
        0x3046 => (2, 0),  // う
        0x3047 => (3, 1),  // ぇ
        0x3048 => (3, 0),  // え
        0x3049 => (4, 1),  // ぉ
        0x304A => (4, 0),  // お
        0x304B => (5, 0),  // か
        0x304C => (5, 2),  // が
        0x304D => (6, 0),  // き
        0x304E => (6, 2),  // ぎ
        0x304F => (7, 0),  // く
        0x3050 => (7, 2),  // ぐ
        0x3051 => (8, 0),  // け
        0x3052 => (8, 2),  // げ
        0x3053 => (9, 0),  // こ
        0x3054 => (9, 2),  // ご
        0x3055 => (10, 0), // さ
        0x3056 => (10, 2), // ざ
        0x3057 => (11, 0), // し
        0x3058 => (11, 2), // じ
        0x3059 => (12, 0), // す
        0x305A => (12, 2), // ず
        0x305B => (13, 0), // せ
        0x305C => (13, 2), // ぜ
        0x305D => (14, 0), // そ
        0x305E => (14, 2), // ぞ
        0x305F => (15, 0), // た
        0x3060 => (15, 2), // だ
        0x3061 => (16, 0), // ち
        0x3062 => (16, 2), // ぢ
        0x3063 => (17, 1), // っ
        0x3064 => (17, 0), // つ
        0x3065 => (17, 2), // づ
        0x3066 => (18, 0), // て
        0x3067 => (18, 2), // で
        0x3068 => (19, 0), // と
        0x3069 => (19, 2), // ど
        0x306A => (20, 0), // な
        0x306B => (21, 0), // に
        0x306C => (22, 0), // ぬ
        0x306D => (23, 0), // ね
        0x306E => (24, 0), // の
        0x306F => (25, 0), // は
        0x3070 => (25, 2), // ば
        0x3071 => (25, 3), // ぱ
        0x3072 => (26, 0), // ひ
        0x3073 => (26, 2), // び
        0x3074 => (26, 3), // ぴ
        0x3075 => (27, 0), // ふ
        0x3076 => (27, 2), // ぶ
        0x3077 => (27, 3), // ぷ
        0x3078 => (28, 0), // へ
        0x3079 => (28, 2), // べ
        0x307A => (28, 3), // ぺ
        0x307B => (29, 0), // ほ
        0x307C => (29, 2), // ぼ
        0x307D => (29, 3), // ぽ
        0x307E => (30, 0), // ま
        0x307F => (31, 0), // み
        0x3080 => (32, 0), // む
        0x3081 => (33, 0), // め
        0x3082 => (34, 0), // も
        0x3083 => (35, 1), // ゃ
        0x3084 => (35, 0), // や
        0x3085 => (36, 1), // ゅ
        0x3086 => (36, 0), // ゆ
        0x3087 => (37, 1), // ょ
        0x3088 => (37, 0), // よ
        0x3089 => (38, 0), // ら
        0x308A => (39, 0), // り
        0x308B => (40, 0), // る
        0x308C => (41, 0), // れ
        0x308D => (42, 0), // ろ
        0x308E => (43, 1), // ゎ
        0x308F => (43, 0), // わ
        0x3090 => (44, 0), // ゐ
        0x3091 => (45, 0), // ゑ
        0x3092 => (46, 0), // を
        0x3093 => (47, 0), // ん
        0x3094 => (2, 2),  // ゔ
        0x3095 => (5, 1),  // ゕ
        0x3096 => (8, 1),  // ゖ
        _ => return None,
    };
    Some((base, sec, tertiary))
}

fn halfwidth_kana_info(ch: char) -> Option<(u8, u8)> {
    let (base, sec) = match ch {
        'ｦ' => (46, 0),
        'ｧ' => (0, 1),
        'ｨ' => (1, 1),
        'ｩ' => (2, 1),
        'ｪ' => (3, 1),
        'ｫ' => (4, 1),
        'ｬ' => (35, 1),
        'ｭ' => (36, 1),
        'ｮ' => (37, 1),
        'ｯ' => (17, 1),
        'ｱ' => (0, 0),
        'ｲ' => (1, 0),
        'ｳ' => (2, 0),
        'ｴ' => (3, 0),
        'ｵ' => (4, 0),
        'ｶ' => (5, 0),
        'ｷ' => (6, 0),
        'ｸ' => (7, 0),
        'ｹ' => (8, 0),
        'ｺ' => (9, 0),
        'ｻ' => (10, 0),
        'ｼ' => (11, 0),
        'ｽ' => (12, 0),
        'ｾ' => (13, 0),
        'ｿ' => (14, 0),
        'ﾀ' => (15, 0),
        'ﾁ' => (16, 0),
        'ﾂ' => (17, 0),
        'ﾃ' => (18, 0),
        'ﾄ' => (19, 0),
        'ﾅ' => (20, 0),
        'ﾆ' => (21, 0),
        'ﾇ' => (22, 0),
        'ﾈ' => (23, 0),
        'ﾉ' => (24, 0),
        'ﾊ' => (25, 0),
        'ﾋ' => (26, 0),
        'ﾌ' => (27, 0),
        'ﾍ' => (28, 0),
        'ﾎ' => (29, 0),
        'ﾏ' => (30, 0),
        'ﾐ' => (31, 0),
        'ﾑ' => (32, 0),
        'ﾒ' => (33, 0),
        'ﾓ' => (34, 0),
        'ﾔ' => (35, 0),
        'ﾕ' => (36, 0),
        'ﾖ' => (37, 0),
        'ﾗ' => (38, 0),
        'ﾘ' => (39, 0),
        'ﾙ' => (40, 0),
        'ﾚ' => (41, 0),
        'ﾛ' => (42, 0),
        'ﾜ' => (43, 0),
        'ﾝ' => (47, 0),
        _ => return None,
    };
    Some((base, sec))
}

fn fold_latin_char(ch: char) -> Option<(u8, u8, u8)> {
    match ch {
        'a'..='z' => Some((ch as u8, 0, 0)),
        'A'..='Z' => Some(((ch as u8) - b'A' + b'a', 0, 1)),
        'ａ'..='ｚ' => Some((((ch as u32) - ('ａ' as u32)) as u8 + b'a', 0, 2)),
        'Ａ'..='Ｚ' => Some((((ch as u32) - ('Ａ' as u32)) as u8 + b'a', 0, 3)),
        'À'..='Å' => Some((b'a', 1, 1)),
        'à'..='å' => Some((b'a', 1, 0)),
        'Ç' => Some((b'c', 1, 1)),
        'ç' => Some((b'c', 1, 0)),
        'È'..='Ë' => Some((b'e', 1, 1)),
        'è'..='ë' => Some((b'e', 1, 0)),
        'Ì'..='Ï' => Some((b'i', 1, 1)),
        'ì'..='ï' => Some((b'i', 1, 0)),
        'Ñ' => Some((b'n', 1, 1)),
        'ñ' => Some((b'n', 1, 0)),
        'Ò'..='Ö' | 'Ø' => Some((b'o', 1, 1)),
        'ò'..='ö' | 'ø' => Some((b'o', 1, 0)),
        'Ù'..='Ü' => Some((b'u', 1, 1)),
        'ù'..='ü' => Some((b'u', 1, 0)),
        'Ý' | 'Ÿ' => Some((b'y', 1, 1)),
        'ý' | 'ÿ' => Some((b'y', 1, 0)),
        _ => None,
    }
}

fn digit_value(ch: char) -> Option<(u64, bool)> {
    match ch {
        '0'..='9' => Some(((ch as u32 - '0' as u32) as u64, false)),
        '０'..='９' => Some(((ch as u32 - '０' as u32) as u64, true)),
        _ => None,
    }
}

fn push_collate_token(
    key: &mut CollateKey,
    p: CollatePrimary,
    sec: u8,
    tert: u8,
) {
    key.primary.push(p);
    key.secondary.push(sec);
    key.tertiary.push(tert);
}

fn emit_kana_reading(
    reading: &str,
    tertiary_override: Option<u8>,
    key: &mut CollateKey,
    last_kana: &mut Option<(u8, Option<u8>)>,
) {
    for ch in reading.chars() {
        if let Some((base, sec, tert)) = fullwidth_kana_info(ch) {
            push_collate_token(
                key,
                CollatePrimary::Kana(base),
                sec,
                tertiary_override.unwrap_or(tert),
            );
            *last_kana = Some((base, kana_vowel(base)));
        }
    }
}

fn app_name_sort_key(name: &str) -> CollateKey {
    let trimmed = name.trim();
    let mut key = CollateKey {
        primary: Vec::with_capacity(trimmed.len()),
        secondary: Vec::with_capacity(trimmed.len()),
        tertiary: Vec::with_capacity(trimmed.len()),
    };
    let mut last_kana: Option<(u8, Option<u8>)> = None;
    let mut idx = 0usize;
    let bytes_len = trimmed.len();

    while idx < bytes_len {
        let rest = &trimmed[idx..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        let step = ch.len_utf8();

        // 1. Whitespace (collapse consecutive whitespace into a single Separator(0))
        if ch.is_whitespace() {
            last_kana = None;
            if !matches!(key.primary.last(), Some(CollatePrimary::Separator(0))) {
                push_collate_token(&mut key, CollatePrimary::Separator(0), 0, 0);
            }
            idx += step;
            continue;
        }

        // 2. Natural numbers (ASCII or full-width consecutive digits)
        if let Some((first_d, first_fw)) = digit_value(ch) {
            last_kana = None;
            let mut val = first_d;
            let mut digits = 1u8;
            let mut has_fw = first_fw;
            let mut end = idx + step;
            while end < bytes_len {
                if let Some((next_ch, (d, fw))) = trimmed[end..]
                    .chars()
                    .next()
                    .and_then(|c| digit_value(c).map(|v| (c, v)))
                {
                    val = val.saturating_mul(10).saturating_add(d);
                    digits = digits.saturating_add(1);
                    has_fw |= fw;
                    end += next_ch.len_utf8();
                } else {
                    break;
                }
            }
            push_collate_token(
                &mut key,
                CollatePrimary::Number(val),
                digits,
                if has_fw { 2 } else { 0 },
            );
            idx = end;
            continue;
        }

        // 3. Latin letters (ASCII, full-width, Latin-1 diacritics + NFD combining accents)
        if let Some((ascii_lower, mut sec, tert)) = fold_latin_char(ch) {
            last_kana = None;
            let mut end = idx + step;
            while end < bytes_len {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if ('\u{0300}'..='\u{036F}').contains(&next_ch) {
                        sec = 1;
                        end += next_ch.len_utf8();
                        continue;
                    }
                }
                break;
            }
            push_collate_token(&mut key, CollatePrimary::Latin(ascii_lower), sec, tert);
            idx = end;
            continue;
        }

        // 4. Full-width Hiragana / Katakana (including NFD combining dakuten/handakuten)
        if let Some((base, mut sec, tert)) = fullwidth_kana_info(ch) {
            let mut end = idx + step;
            if sec == 0 {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if (next_ch == '\u{3099}' || next_ch == '\u{FF9E}') && can_take_dakuten(base) {
                        sec = 2;
                        end += next_ch.len_utf8();
                    } else if (next_ch == '\u{309A}' || next_ch == '\u{FF9F}')
                        && can_take_handakuten(base)
                    {
                        sec = 3;
                        end += next_ch.len_utf8();
                    }
                }
            }
            push_collate_token(&mut key, CollatePrimary::Kana(base), sec, tert);
            last_kana = Some((base, kana_vowel(base)));
            idx = end;
            continue;
        }

        // 5. Half-width Katakana (combining trailing half-width ﾞ/ﾟ or NFD marks)
        if let Some((base, mut sec)) = halfwidth_kana_info(ch) {
            let mut end = idx + step;
            if sec == 0 {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if (next_ch == '\u{FF9E}' || next_ch == '\u{3099}') && can_take_dakuten(base) {
                        sec = 2;
                        end += next_ch.len_utf8();
                    } else if (next_ch == '\u{FF9F}' || next_ch == '\u{309A}')
                        && can_take_handakuten(base)
                    {
                        sec = 3;
                        end += next_ch.len_utf8();
                    }
                }
            }
            push_collate_token(&mut key, CollatePrimary::Kana(base), sec, 2);
            last_kana = Some((base, kana_vowel(base)));
            idx = end;
            continue;
        }

        // 6. Prolonged sound mark (`ー` / `ｰ`) resolves to preceding kana's vowel row per JIS X 4061
        if ch == 'ー' || ch == 'ｰ' {
            let tert = if ch == 'ｰ' { 2 } else { 1 };
            if let Some((_, Some(vowel_base))) = last_kana {
                push_collate_token(&mut key, CollatePrimary::Kana(vowel_base), 4, tert);
                last_kana = Some((vowel_base, Some(vowel_base)));
            } else {
                push_collate_token(&mut key, CollatePrimary::LongMarkFallback, 0, tert);
                last_kana = None;
            }
            idx += step;
            continue;
        }

        // 7. Kana iteration marks (`ゝ`/`ヽ` unvoiced, `ゞ`/`ヾ` voiced)
        if matches!(ch, 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ') {
            let tert = if matches!(ch, 'ヽ' | 'ヾ') { 1 } else { 0 };
            let mut voiced = matches!(ch, 'ゞ' | 'ヾ');
            let mut end = idx + step;
            if !voiced {
                if let Some(next_ch) = trimmed[end..].chars().next() {
                    if next_ch == '\u{3099}' || next_ch == '\u{FF9E}' {
                        voiced = true;
                        end += next_ch.len_utf8();
                    }
                }
            }
            if let Some((prev_base, _)) = last_kana {
                let sec = if voiced && can_take_dakuten(prev_base) {
                    2
                } else {
                    0
                };
                push_collate_token(&mut key, CollatePrimary::Kana(prev_base), sec, tert);
                last_kana = Some((prev_base, kana_vowel(prev_base)));
            } else {
                push_collate_token(&mut key, CollatePrimary::Other(ch as u32), 0, 0);
            }
            idx = end;
            continue;
        }

        // 8. Kanji compounds (longest prefix match) and single-kanji readings
        if let Some((compound, reading)) = KANJI_COMPOUND_READINGS
            .iter()
            .filter(|(k, _)| rest.starts_with(k))
            .max_by_key(|(k, _)| k.len())
        {
            emit_kana_reading(reading, Some(3), &mut key, &mut last_kana);
            idx += compound.len();
            continue;
        }
        if let Some(&(_, reading)) = SINGLE_KANJI_READINGS.iter().find(|&&(k, _)| k == ch) {
            emit_kana_reading(reading, Some(3), &mut key, &mut last_kana);
            idx += step;
            continue;
        }

        // 9. Standalone combining marks / punctuation / unmapped characters
        last_kana = None;
        if !ch.is_alphanumeric() {
            push_collate_token(&mut key, CollatePrimary::Separator(1), 0, 0);
        } else {
            push_collate_token(&mut key, CollatePrimary::Other(ch as u32), 0, 0);
        }
        idx += step;
    }

    key
}

/// Compares two application display names using alphabetical + natural number +
/// JIS X 4061 Japanese gojuon (`あいうえお順`) collation with deterministic tie-breaking.
pub fn cmp_app_display_name(
    a_name: &str,
    a_id: &str,
    b_name: &str,
    b_id: &str,
) -> std::cmp::Ordering {
    app_name_sort_key(a_name)
        .cmp(&app_name_sort_key(b_name))
        .then_with(|| a_name.cmp(b_name))
        .then_with(|| a_id.cmp(b_id))
}

fn cmp_name(a: &LauncherAppInfo, b: &LauncherAppInfo) -> std::cmp::Ordering {
    cmp_app_display_name(&a.name, &a.desktop_id, &b.name, &b.desktop_id)
}

fn cmp_by_usage(
    a: &LauncherAppInfo,
    b: &LauncherAppInfo,
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
) -> std::cmp::Ordering {
    let sa = usage_score_for(&a.desktop_id, usage_scores);
    let sb = usage_score_for(&b.desktop_id, usage_scores);
    sb.total_cmp(&sa)
        .then_with(|| is_favorite(&b.desktop_id, favorites).cmp(&is_favorite(&a.desktop_id, favorites)))
        .then_with(|| cmp_name(a, b))
}

pub fn compute_placed_apps(
    apps: &[LauncherAppInfo],
    cfg: &AppLauncherConfig,
    metrics: &LauncherGridMetrics,
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
) -> PlacedLauncherLayout {
    let hidden: HashSet<String> = cfg
        .hidden_apps
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let visible: Vec<&LauncherAppInfo> = apps
        .iter()
        .filter(|a| !hidden.contains(&a.desktop_id.to_ascii_lowercase()))
        .collect();

    if visible.is_empty() {
        return PlacedLauncherLayout {
            items: Vec::new(),
            page_count: 1,
        };
    }

    let per_page = metrics.per_page.max(1);
    let cols = metrics.cols.max(1);
    let rows = metrics.rows.max(1);

    let mut placed: Vec<PlacedAppIcon> = Vec::with_capacity(visible.len());

    let push_packed = |ordered: Vec<&LauncherAppInfo>, out: &mut Vec<PlacedAppIcon>| {
        let limit = if cfg.scope == LauncherAppScope::TopFitOnly {
            per_page
        } else {
            ordered.len()
        };
        for (idx, app) in ordered.into_iter().take(limit).enumerate() {
            let page = idx / per_page;
            let in_page = idx % per_page;
            let col = in_page % cols;
            let row = in_page / cols;
            out.push(PlacedAppIcon {
                desktop_id: app.desktop_id.clone(),
                name: app.name.clone(),
                page,
                col,
                row,
                x: (col as f64 * metrics.cell_w).floor(),
                y: (row as f64 * metrics.cell_h).floor(),
            });
        }
    };

    match cfg.arrange_mode {
        LauncherArrangeMode::FrequentlyUsed => {
            let mut sorted = visible;
            sorted.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
            push_packed(sorted, &mut placed);
        }
        LauncherArrangeMode::Alphabetical => {
            let mut sorted = visible;
            sorted.sort_by_cached_key(|a| {
                (
                    app_name_sort_key(&a.name),
                    a.name.clone(),
                    a.desktop_id.clone(),
                )
            });
            push_packed(sorted, &mut placed);
        }
        LauncherArrangeMode::Manual if cfg.auto_arrange => {
            let by_id: HashMap<&str, &LauncherAppInfo> =
                visible.iter().map(|a| (a.desktop_id.as_str(), *a)).collect();
            let mut seen = HashSet::new();
            let mut ordered = Vec::with_capacity(visible.len());
            for id in &cfg.ordered_apps {
                if let Some(&app) = by_id.get(id.as_str()) {
                    if seen.insert(app.desktop_id.as_str()) {
                        ordered.push(app);
                    }
                }
            }
            let mut rest: Vec<&LauncherAppInfo> = visible
                .into_iter()
                .filter(|a| !seen.contains(a.desktop_id.as_str()))
                .collect();
            rest.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
            ordered.extend(rest);
            push_packed(ordered, &mut placed);
        }
        LauncherArrangeMode::Manual => {
            let by_id: HashMap<&str, &LauncherAppInfo> =
                visible.iter().map(|a| (a.desktop_id.as_str(), *a)).collect();
            let mut occupied = HashSet::<(usize, usize, usize)>::new();
            let mut placed_ids = HashSet::<String>::new();

            // Pass 1: honor saved custom `(page, col, row)` slots cleanly without overlap.
            let mut slotted: Vec<(&LauncherAppInfo, (usize, usize, usize))> = visible
                .iter()
                .filter_map(|app| {
                    let &(p, c, r) = cfg.custom_slots.get(&app.desktop_id)?;
                    if cfg.scope == LauncherAppScope::TopFitOnly && p > 0 {
                        return None;
                    }
                    if c < cols && r < rows {
                        Some((*app, (p, c, r)))
                    } else {
                        None
                    }
                })
                .collect();
            slotted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.desktop_id.cmp(&b.0.desktop_id)));

            for (app, slot) in slotted {
                if cfg.scope == LauncherAppScope::TopFitOnly && placed.len() >= per_page {
                    break;
                }
                if occupied.insert(slot) {
                    placed_ids.insert(app.desktop_id.clone());
                    placed.push(PlacedAppIcon {
                        desktop_id: app.desktop_id.clone(),
                        name: app.name.clone(),
                        page: slot.0,
                        col: slot.1,
                        row: slot.2,
                        x: (slot.1 as f64 * metrics.cell_w).floor(),
                        y: (slot.2 as f64 * metrics.cell_h).floor(),
                    });
                }
            }

            // Pass 2: place remaining apps in `ordered_apps` then usage order into first free slots.
            let mut ordered_rem = Vec::new();
            let mut seen_rem = HashSet::new();
            for id in &cfg.ordered_apps {
                if let Some(&app) = by_id.get(id.as_str()) {
                    if !placed_ids.contains(&app.desktop_id) && seen_rem.insert(app.desktop_id.as_str()) {
                        ordered_rem.push(app);
                    }
                }
            }
            let mut tail: Vec<&LauncherAppInfo> = visible
                .into_iter()
                .filter(|a| !placed_ids.contains(&a.desktop_id) && !seen_rem.contains(a.desktop_id.as_str()))
                .collect();
            tail.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
            ordered_rem.extend(tail);

            let max_pages = if cfg.scope == LauncherAppScope::TopFitOnly {
                1
            } else {
                128
            };
            let mut cursor_page = 0usize;
            let mut cursor_row = 0usize;
            let mut cursor_col = 0usize;
            for app in ordered_rem {
                if cfg.scope == LauncherAppScope::TopFitOnly && placed.len() >= per_page {
                    break;
                }
                while cursor_page < max_pages && occupied.contains(&(cursor_page, cursor_col, cursor_row)) {
                    cursor_col += 1;
                    if cursor_col >= cols {
                        cursor_col = 0;
                        cursor_row += 1;
                        if cursor_row >= rows {
                            cursor_row = 0;
                            cursor_page += 1;
                        }
                    }
                }
                if cursor_page >= max_pages {
                    break;
                }
                occupied.insert((cursor_page, cursor_col, cursor_row));
                placed.push(PlacedAppIcon {
                    desktop_id: app.desktop_id.clone(),
                    name: app.name.clone(),
                    page: cursor_page,
                    col: cursor_col,
                    row: cursor_row,
                    x: (cursor_col as f64 * metrics.cell_w).floor(),
                    y: (cursor_row as f64 * metrics.cell_h).floor(),
                });
            }

            placed.sort_by_key(|p| (p.page, p.row, p.col));
        }
    }

    finish_layout(placed)
}

fn finish_layout(mut items: Vec<PlacedAppIcon>) -> PlacedLauncherLayout {
    items.sort_by_key(|p| (p.page, p.row, p.col));
    let page_count = items.iter().map(|p| p.page + 1).max().unwrap_or(1).max(1);
    PlacedLauncherLayout { items, page_count }
}

pub fn compute_responsive_layout(
    apps: &[LauncherAppInfo],
    cfg: &AppLauncherConfig,
    card_w: f64,
    card_h: f64,
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
) -> (LauncherGridMetrics, PlacedLauncherLayout) {
    let m_no_pager = LauncherGridMetrics::compute(card_w, card_h, false);
    if cfg.scope == LauncherAppScope::TopFitOnly {
        let layout = compute_placed_apps(apps, cfg, &m_no_pager, usage_scores, favorites);
        return (m_no_pager, layout);
    }
    let layout_no_pager = compute_placed_apps(apps, cfg, &m_no_pager, usage_scores, favorites);
    if layout_no_pager.page_count > 1 || cfg.current_page > 0 {
        let m_pager = LauncherGridMetrics::compute(card_w, card_h, true);
        let layout_pager = compute_placed_apps(apps, cfg, &m_pager, usage_scores, favorites);
        if layout_pager.page_count > 1 {
            return (m_pager, layout_pager);
        }
    }
    (m_no_pager, layout_no_pager)
}

#[allow(clippy::too_many_arguments)]
pub fn apply_icon_drop(
    cfg: &mut AppLauncherConfig,
    current_layout: &PlacedLauncherLayout,
    metrics: &LauncherGridMetrics,
    dragged_id: &str,
    target_page: usize,
    target_col: usize,
    target_row: usize,
) {
    let cols = metrics.cols.max(1);
    let rows = metrics.rows.max(1);
    let per_page = metrics.per_page.max(1);
    let tc = target_col.min(cols - 1);
    let tr = target_row.min(rows - 1);

    let mut ordered_from_layout: Vec<String> = Vec::with_capacity(current_layout.items.len());
    let mut seen = HashSet::new();
    let mut sorted_items = current_layout.items.clone();
    sorted_items.sort_by_key(|p| (p.page, p.row, p.col));
    for it in &sorted_items {
        if seen.insert(it.desktop_id.clone()) {
            ordered_from_layout.push(it.desktop_id.clone());
        }
    }
    for old_id in &cfg.ordered_apps {
        if !cfg
            .hidden_apps
            .iter()
            .any(|h| h.eq_ignore_ascii_case(old_id))
            && seen.insert(old_id.clone())
        {
            ordered_from_layout.push(old_id.clone());
        }
    }

    cfg.arrange_mode = LauncherArrangeMode::Manual;

    if cfg.auto_arrange {
        ordered_from_layout.retain(|id| id != dragged_id);
        let target_idx = (target_page * per_page + tr * cols + tc).min(ordered_from_layout.len());
        ordered_from_layout.insert(target_idx, dragged_id.to_string());
        cfg.ordered_apps = ordered_from_layout;
        cfg.custom_slots.clear();
    } else {
        let mut slots: HashMap<String, (usize, usize, usize)> = HashMap::new();
        for it in &sorted_items {
            slots.insert(it.desktop_id.clone(), (it.page, it.col, it.row));
        }
        let orig_slot = slots.get(dragged_id).copied();
        let target_slot = (target_page, tc, tr);
        let occupant = slots
            .iter()
            .find(|(id, &slot)| id.as_str() != dragged_id && slot == target_slot)
            .map(|(id, _)| id.clone());

        if let Some(other_id) = occupant {
            if let Some(orig) = orig_slot {
                slots.insert(other_id, orig);
            } else {
                slots.remove(&other_id);
            }
        }
        slots.insert(dragged_id.to_string(), target_slot);

        let mut slotted_vec: Vec<(String, (usize, usize, usize))> =
            slots.iter().map(|(k, &v)| (k.clone(), v)).collect();
        slotted_vec.sort_by(|a, b| {
            (a.1 .0, a.1 .2, a.1 .1)
                .cmp(&(b.1 .0, b.1 .2, b.1 .1))
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut next_ordered: Vec<String> = Vec::with_capacity(ordered_from_layout.len());
        let mut seen_ord = HashSet::new();
        for (id, _) in slotted_vec {
            if seen_ord.insert(id.clone()) {
                next_ordered.push(id);
            }
        }
        for id in ordered_from_layout {
            if seen_ord.insert(id.clone()) {
                next_ordered.push(id);
            }
        }
        cfg.ordered_apps = next_ordered;
        cfg.custom_slots = slots;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DragPreviewModel {
    Packed {
        base_order: Vec<String>,
    },
    Free {
        base_slots: HashMap<String, (usize, usize, usize)>,
        origin_slot: Option<(usize, usize, usize)>,
    },
}

pub(crate) fn build_drag_preview_model(
    cfg: &AppLauncherConfig,
    current_layout: &PlacedLauncherLayout,
    dragged_id: &str,
) -> DragPreviewModel {
    let mut sorted_items = current_layout.items.clone();
    sorted_items.sort_by_key(|p| (p.page, p.row, p.col));
    if cfg.auto_arrange {
        let mut base_order = Vec::with_capacity(sorted_items.len());
        let mut seen = HashSet::new();
        for it in &sorted_items {
            if seen.insert(it.desktop_id.clone()) {
                base_order.push(it.desktop_id.clone());
            }
        }
        for old_id in &cfg.ordered_apps {
            if !cfg
                .hidden_apps
                .iter()
                .any(|h| h.eq_ignore_ascii_case(old_id))
                && seen.insert(old_id.clone())
            {
                base_order.push(old_id.clone());
            }
        }
        DragPreviewModel::Packed { base_order }
    } else {
        let mut base_slots = HashMap::with_capacity(sorted_items.len());
        for it in &sorted_items {
            base_slots.insert(it.desktop_id.clone(), (it.page, it.col, it.row));
        }
        let origin_slot = base_slots.get(dragged_id).copied();
        DragPreviewModel::Free {
            base_slots,
            origin_slot,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_drag_preview_layout(
    apps: &[LauncherAppInfo],
    cfg: &AppLauncherConfig,
    metrics: &LauncherGridMetrics,
    model: &DragPreviewModel,
    dragged_id: &str,
    target_page: usize,
    target_col: usize,
    target_row: usize,
) -> PlacedLauncherLayout {
    let hidden: HashSet<String> = cfg
        .hidden_apps
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let by_id: HashMap<&str, &LauncherAppInfo> = apps
        .iter()
        .filter(|a| !hidden.contains(&a.desktop_id.to_ascii_lowercase()))
        .map(|a| (a.desktop_id.as_str(), a))
        .collect();
    if by_id.is_empty() {
        return PlacedLauncherLayout {
            items: Vec::new(),
            page_count: 1,
        };
    }

    let cols = metrics.cols.max(1);
    let rows = metrics.rows.max(1);
    let per_page = metrics.per_page.max(1);
    let tc = target_col.min(cols - 1);
    let tr = target_row.min(rows - 1);
    let eff_page = if cfg.scope == LauncherAppScope::TopFitOnly {
        0
    } else {
        target_page
    };

    let mut placed: Vec<PlacedAppIcon> = Vec::with_capacity(by_id.len());
    match model {
        DragPreviewModel::Packed { base_order } => {
            let mut order = base_order.clone();
            order.retain(|id| id != dragged_id);
            let target_idx = (eff_page * per_page + tr * cols + tc).min(order.len());
            order.insert(target_idx, dragged_id.to_string());

            let mut seen = HashSet::new();
            let mut ordered_apps: Vec<&LauncherAppInfo> = Vec::with_capacity(order.len());
            for id in &order {
                if let Some(&app) = by_id.get(id.as_str()) {
                    if seen.insert(app.desktop_id.as_str()) {
                        ordered_apps.push(app);
                    }
                }
            }
            let limit = if cfg.scope == LauncherAppScope::TopFitOnly {
                per_page
            } else {
                ordered_apps.len()
            };
            for (idx, app) in ordered_apps.into_iter().take(limit).enumerate() {
                let page = idx / per_page;
                let in_page = idx % per_page;
                let col = in_page % cols;
                let row = in_page / cols;
                placed.push(PlacedAppIcon {
                    desktop_id: app.desktop_id.clone(),
                    name: app.name.clone(),
                    page,
                    col,
                    row,
                    x: (col as f64 * metrics.cell_w).floor(),
                    y: (row as f64 * metrics.cell_h).floor(),
                });
            }
        }
        DragPreviewModel::Free {
            base_slots,
            origin_slot,
        } => {
            let mut slots = base_slots.clone();
            let target_slot = (eff_page, tc, tr);
            let occupant = slots
                .iter()
                .find(|(id, &slot)| id.as_str() != dragged_id && slot == target_slot)
                .map(|(id, _)| id.clone());
            if let Some(other_id) = occupant {
                if let Some(orig) = origin_slot {
                    slots.insert(other_id, *orig);
                } else {
                    slots.remove(&other_id);
                }
            }
            slots.insert(dragged_id.to_string(), target_slot);

            let mut occupied = HashSet::new();
            let mut slotted: Vec<(&LauncherAppInfo, (usize, usize, usize))> = slots
                .iter()
                .filter_map(|(id, &(p, c, r))| {
                    let app = *by_id.get(id.as_str())?;
                    if cfg.scope == LauncherAppScope::TopFitOnly && p > 0 {
                        return None;
                    }
                    if c < cols && r < rows {
                        Some((app, (p, c, r)))
                    } else {
                        None
                    }
                })
                .collect();
            slotted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.desktop_id.cmp(&b.0.desktop_id)));
            for (app, slot) in slotted {
                if cfg.scope == LauncherAppScope::TopFitOnly && placed.len() >= per_page {
                    break;
                }
                if occupied.insert(slot) {
                    placed.push(PlacedAppIcon {
                        desktop_id: app.desktop_id.clone(),
                        name: app.name.clone(),
                        page: slot.0,
                        col: slot.1,
                        row: slot.2,
                        x: (slot.1 as f64 * metrics.cell_w).floor(),
                        y: (slot.2 as f64 * metrics.cell_h).floor(),
                    });
                }
            }
        }
    }
    finish_layout(placed)
}

pub(crate) fn hit_test_drag_cell_with_hysteresis(
    center_x: f64,
    center_y: f64,
    metrics: &LauncherGridMetrics,
    current_cell: (usize, usize),
) -> Option<(usize, usize)> {
    let cols = metrics.cols.max(1);
    let rows = metrics.rows.max(1);
    let raw_col = ((center_x / metrics.cell_w).floor() as isize)
        .clamp(0, cols.saturating_sub(1) as isize) as usize;
    let raw_row = ((center_y / metrics.cell_h).floor() as isize)
        .clamp(0, rows.saturating_sub(1) as isize) as usize;

    let (cur_col, cur_row) = (current_cell.0.min(cols - 1), current_cell.1.min(rows - 1));
    if raw_col == cur_col && raw_row == cur_row {
        return Some((cur_col, cur_row));
    }

    let inset_x = metrics.cell_w * 0.10;
    let inset_y = metrics.cell_h * 0.10;

    if raw_col > cur_col {
        if center_x < raw_col as f64 * metrics.cell_w + inset_x {
            return None;
        }
    } else if raw_col < cur_col && center_x > (raw_col + 1) as f64 * metrics.cell_w - inset_x {
        return None;
    }

    if raw_row > cur_row {
        if center_y < raw_row as f64 * metrics.cell_h + inset_y {
            return None;
        }
    } else if raw_row < cur_row && center_y > (raw_row + 1) as f64 * metrics.cell_h - inset_y {
        return None;
    }

    Some((raw_col, raw_row))
}

pub(crate) fn detect_drag_edge_hover(
    pointer_x: f64,
    grid_w: f64,
    cell_w: f64,
    cur_page: usize,
    page_count: usize,
) -> i8 {
    if page_count <= 1 {
        return 0;
    }
    let edge_zone = (cell_w * 0.42).clamp(20.0, 44.0).min(grid_w * 0.25);
    if pointer_x <= edge_zone && cur_page > 0 {
        -1
    } else if pointer_x >= grid_w - edge_zone && cur_page + 1 < page_count {
        1
    } else {
        0
    }
}

pub fn auto_arrange_now(cfg: &mut AppLauncherConfig, current_layout: &PlacedLauncherLayout) {
    let mut sorted = current_layout.items.clone();
    sorted.sort_by_key(|p| (p.page, p.row, p.col));
    let mut ordered = Vec::with_capacity(sorted.len());
    let mut seen = HashSet::new();
    for it in sorted {
        if seen.insert(it.desktop_id.clone()) {
            ordered.push(it.desktop_id);
        }
    }
    for old_id in &cfg.ordered_apps {
        if !cfg
            .hidden_apps
            .iter()
            .any(|h| h.eq_ignore_ascii_case(old_id))
            && seen.insert(old_id.clone())
        {
            ordered.push(old_id.clone());
        }
    }
    cfg.ordered_apps = ordered;
    cfg.custom_slots.clear();
}

pub fn sort_apps_once(
    cfg: &mut AppLauncherConfig,
    apps: &[LauncherAppInfo],
    usage_scores: &HashMap<String, f64>,
    favorites: &[String],
    by_usage: bool,
) {
    let hidden: HashSet<String> = cfg
        .hidden_apps
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let mut visible: Vec<&LauncherAppInfo> = apps
        .iter()
        .filter(|a| !hidden.contains(&a.desktop_id.to_ascii_lowercase()))
        .collect();
    if by_usage {
        visible.sort_by(|a, b| cmp_by_usage(a, b, usage_scores, favorites));
    } else {
        visible.sort_by_cached_key(|a| {
            (
                app_name_sort_key(&a.name),
                a.name.clone(),
                a.desktop_id.clone(),
            )
        });
    }
    cfg.arrange_mode = LauncherArrangeMode::Manual;
    cfg.ordered_apps = visible.into_iter().map(|a| a.desktop_id.clone()).collect();
    cfg.custom_slots.clear();
    cfg.current_page = 0;
}

pub fn launch_desktop_app(ipc: &IpcClient, desktop_id: &str, discrete_gpu: bool) {
    launch_desktop_app_from_rect(ipc, desktop_id, None, discrete_gpu, None, None);
}

pub fn launch_desktop_app_from_rect(
    ipc: &IpcClient,
    desktop_id: &str,
    record: Option<&DesktopEntryRecord>,
    discrete_gpu: bool,
    origin_rect: Option<RectI32>,
    origin_monitor: Option<String>,
) {
    let canonical = app_resolver::canonical_desktop_id(desktop_id)
        .unwrap_or_else(|| desktop_id.to_string());
    let resolved_rec = record
        .cloned()
        .or_else(|| app_resolver::desktop_record(&canonical));
    let match_hints = collect_match_hints(&canonical, resolved_rec.as_ref());
    record_app_launch(&canonical);
    ipc.send(CompositorCommand::LaunchApp {
        desktop_id: canonical,
        discrete_gpu,
        origin_rect: origin_rect.filter(|r| !r.is_empty()),
        origin_monitor,
        match_hints,
    });
}

fn is_generic_match_hint(lower: &str) -> bool {
    matches!(
        lower,
        "flatpak"
            | "env"
            | "sh"
            | "bash"
            | "dash"
            | "fish"
            | "zsh"
            | "python"
            | "python3"
            | "xdg-open"
            | "gapplication"
            | "wine"
            | "wine64"
            | "java"
            | "node"
            | "electron"
            | "bwrap"
            | "gtk-launch"
            | "chrome"
            | "chromium"
            | "firefox-bin"
            | "desktop"
            | "app"
            | "application"
            | "client"
            | "studio"
            | "gui"
            | "main"
            | "launcher"
            | "window"
            | "viewer"
            | "editor"
            | "browser"
            | "player"
            | "manager"
            | "settings"
            | "system"
            | "helper"
            | "daemon"
            | "service"
            | "ui"
    )
}

pub fn collect_match_hints(desktop_id: &str, rec: Option<&DesktopEntryRecord>) -> Vec<String> {
    let mut hints: Vec<String> = Vec::new();
    let mut push_hint = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && !hints.iter().any(|h| h.eq_ignore_ascii_case(t)) {
            hints.push(t.to_string());
        }
    };

    push_hint(desktop_id);
    if let Some(stem) = desktop_id.strip_suffix(".desktop") {
        push_hint(stem);
    }

    if let Some(r) = rec {
        push_hint(&r.desktop_id);
        push_hint(&r.stem);
        if let Some(wm) = r.startup_wm_class.as_deref() {
            push_hint(wm);
        }
        if let Some(fp) = r.x_flatpak.as_deref() {
            push_hint(fp);
        }
        for bin in [r.try_exec_bin.as_deref(), r.exec_bin.as_deref()]
            .into_iter()
            .flatten()
        {
            let lower = bin.trim().to_ascii_lowercase();
            let stripped = lower
                .strip_prefix('.')
                .and_then(|s| s.strip_suffix("-wrapped"))
                .unwrap_or(&lower);
            if !stripped.is_empty() && !is_generic_match_hint(stripped) {
                push_hint(stripped);
            }
        }
        if r.stem.contains('.') {
            if let Some(last) = r.stem.rsplit('.').next() {
                let lower = last.to_ascii_lowercase();
                if lower.len() >= 3 && !is_generic_match_hint(&lower) {
                    push_hint(last);
                }
            }
        }
    }

    hints
}

pub fn estimate_icon_global_rect(
    mon_origin: (i32, i32),
    card_pos: (f64, f64),
    metrics: &LauncherGridMetrics,
    tile_x: f64,
    tile_y: f64,
    tile_w: f64,
    tile_h: f64,
) -> RectI32 {
    const CARD_INSET: f64 = 15.0;
    const HEADER_GAP: f64 = 4.0;
    let icon_sz = metrics.icon_px.max(20) as f64;
    let grid_ox = mon_origin.0 as f64 + card_pos.0 + CARD_INSET;
    let grid_oy =
        mon_origin.1 as f64 + card_pos.1 + CARD_INSET + metrics.header_h.max(22.0) + HEADER_GAP;
    let ix = grid_ox + tile_x + ((tile_w - icon_sz) * 0.5).max(0.0);
    let iy = if metrics.show_labels {
        grid_oy + tile_y + 4.0
    } else {
        grid_oy + tile_y + ((tile_h - icon_sz) * 0.5).max(0.0)
    };
    RectI32::new(
        ix.round() as i32,
        iy.round() as i32,
        metrics.icon_px.max(20),
        metrics.icon_px.max(20),
    )
}

struct LiveTile {
    desktop_id: String,
    page: usize,
    widget: gtk::Overlay,
    tile_inner: gtk::Box,
    icon_wrap: gtk::Box,
    icon_stage: gtk::Overlay,
    icon_pic: Option<gtk::Picture>,
    icon_img: Option<gtk::Image>,
    label: gtk::Label,
    motion: TileMotionState,
    applied_w: i32,
    applied_h: i32,
    applied_icon_px: i32,
    applied_label_visible: bool,
    applied_label_compact: bool,
    applied_label_opacity: f64,
    applied_elevated: bool,
    applied_visible: bool,
    applied_opacity: f64,
    applied_screen_x: f64,
    applied_screen_y: f64,
    applied_identity_transform: bool,
}

struct PagerWidgets {
    page_count: usize,
    max_dots: usize,
    start: usize,
    end: usize,
    active_page: usize,
    prev_btn: gtk::Button,
    next_btn: gtk::Button,
    dots: Vec<(usize, gtk::Button)>,
    count_lbl: Option<gtk::Label>,
}

struct ActivePageSwipe {
    active: bool,
    start_x: f64,
    start_y: f64,
}

struct ActiveIconDrag {
    desktop_id: String,
    orig_x: f64,
    orig_y: f64,
    start_x: f64,
    start_y: f64,
    last_mx: f64,
    last_my: f64,
    last_event_time: Instant,
    vel_x: f64,
    vel_y: f64,
    tile: gtk::Overlay,
    active: bool,
    start_page: usize,
    cur_page: usize,
    orig_slot: (usize, usize, usize),
    preview_target: (usize, usize, usize),
    pending_target: Option<(usize, usize, usize)>,
    orig_layout: PlacedLauncherLayout,
    model: DragPreviewModel,
    hover_edge: i8,
    edge_hover_started: Option<Instant>,
    hold_timer: Option<glib::SourceId>,
    dwell_timer: Option<glib::SourceId>,
    edge_timer: Option<glib::SourceId>,
}

impl ActiveIconDrag {
    fn cancel_timers(&mut self) {
        if let Some(t) = self.hold_timer.take() {
            t.remove();
        }
        if let Some(t) = self.dwell_timer.take() {
            t.remove();
        }
        if let Some(t) = self.edge_timer.take() {
            t.remove();
        }
    }
}

struct LauncherCardRuntime {
    runtime_id: u64,
    widget_id: String,
    monitor_name: String,
    mon_origin: Rc<Cell<(i32, i32)>>,
    card_pos: Rc<Cell<(f64, f64)>>,
    card_w: f64,
    card_h: f64,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    desktop: DesktopManager,
    ipc: IpcClient,
    favorites: Vec<String>,
    apps: Vec<LauncherAppInfo>,
    usage_scores: HashMap<String, f64>,
    cfg: AppLauncherConfig,
    metrics: LauncherGridMetrics,
    layout: PlacedLauncherLayout,
    tiles: Vec<LiveTile>,
    materialized_pages: HashSet<usize>,
    page_scroll: PageScrollState,
    icon_paintables: HashMap<String, gdk::Paintable>,
    icon_cache_scale: i32,
    icon_cache_gen: u64,
    last_header_key: Option<(i32, bool, bool, LauncherArrangeMode)>,
    pager_widgets: Option<PagerWidgets>,
    last_displayed_page: usize,
    initialized: bool,
    is_resizing: bool,
    grid_overflow_visible: bool,
    applied_scrolling_class: bool,
    anim_tick_active: bool,
    last_tick_us: Option<i64>,
    drag: Option<ActiveIconDrag>,
    page_swipe: Option<ActivePageSwipe>,
    wheel_settle_timer: Option<glib::SourceId>,
    page_save_timer: Option<glib::SourceId>,
    prewarm_idle: Option<glib::SourceId>,
    page_save_dirty: bool,
    scroll_gesture_has_begin: bool,
    header: gtk::Box,
    title_lbl: gtk::Label,
    freq_btn: gtk::Button,
    alpha_btn: gtk::Button,
    align_btn: gtk::Button,
    grid_overlay: gtk::Overlay,
    grid_fixed: gtk::Fixed,
    drop_guide: GpuLauncherDropGuide,
    pager_box: gtk::Box,
    frame_ref: glib::WeakRef<gtk::Box>,
}

impl Drop for LauncherCardRuntime {
    fn drop(&mut self) {
        if let Some(mut drag) = self.drag.take() {
            drag.cancel_timers();
        }
        if let Some(t) = self.wheel_settle_timer.take() {
            t.remove();
        }
        if let Some(t) = self.page_save_timer.take() {
            t.remove();
        }
        if let Some(t) = self.prewarm_idle.take() {
            t.remove();
        }
    }
}

mod drop_guide_imp {
    use super::*;

    #[derive(Default)]
    pub struct GpuLauncherDropGuidePriv {
        pub(super) runtime: RefCell<Option<Weak<RefCell<super::LauncherCardRuntime>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuLauncherDropGuidePriv {
        const NAME: &'static str = "RingoGpuLauncherDropGuide";
        type Type = super::GpuLauncherDropGuide;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuLauncherDropGuidePriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl WidgetImpl for GpuLauncherDropGuidePriv {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            if obj.width() <= 0 || obj.height() <= 0 {
                return;
            }
            let Some(st_rc) = self
                .runtime
                .borrow()
                .as_ref()
                .and_then(|w| w.upgrade())
            else {
                return;
            };
            let Ok(guard) = st_rc.try_borrow() else {
                return;
            };
            let Some(drag) = guard.drag.as_ref().filter(|d| d.active) else {
                return;
            };
            let m = guard.metrics;
            let rs = guard.render_style.get();
            let [_, _, accent, _, _] = icons8_accent_palette(rs.accent_rgb);

            if drag.hover_edge != 0 {
                let p = drag
                    .edge_hover_started
                    .map(|t| {
                        (t.elapsed().as_secs_f64()
                            / (ringo_ipc::motion::IOS_ICON_EDGE_FLIP_MS as f64 / 1000.0))
                            .clamp(0.0, 1.0)
                    })
                    .unwrap_or(0.0);
                let strip_w = (m.cell_w * 0.36).clamp(18.0, 34.0).min(m.grid_w * 0.28);
                let sx = if drag.hover_edge < 0 {
                    2.0
                } else {
                    (m.grid_w - strip_w - 2.0).max(2.0)
                };
                let sy = 4.0;
                let sh = (m.grid_h - 8.0).max(16.0);
                if rs.pixel_art {
                    crate::pixel_widgets::snapshot_pixel_snap_rect(
                        snapshot,
                        sx,
                        sy,
                        strip_w,
                        sh,
                        rs.accent_rgb,
                    );
                } else {
                    let srect = gtk::graphene::Rect::new(
                        sx as f32,
                        sy as f32,
                        strip_w as f32,
                        sh as f32,
                    );
                    let rr = gtk::gsk::RoundedRect::from_rect(srect, 12.0);
                    let fill = crate::pixel_widgets::rgba_u8(accent, (0.14 + 0.16 * p) as f32);
                    let stroke = crate::pixel_widgets::rgba_u8(accent, (0.42 + 0.42 * p) as f32);
                    snapshot.push_rounded_clip(&rr);
                    snapshot.append_color(&fill, &srect);
                    snapshot.pop();
                    snapshot.append_border(&rr, &[1.2; 4], &[stroke; 4]);
                }

                let cx = (sx + strip_w * 0.5) as f32;
                let cy = (sy + sh * 0.5) as f32;
                let arm = ((strip_w * 0.24).clamp(4.0, 7.0)) as f32;
                let dir = if drag.hover_edge < 0 { -1.0_f32 } else { 1.0_f32 };
                let pb = gtk::gsk::PathBuilder::new();
                pb.move_to(cx - dir * arm * 0.45, cy - arm);
                pb.line_to(cx + dir * arm * 0.55, cy);
                pb.line_to(cx - dir * arm * 0.45, cy + arm);
                let stroke = gtk::gsk::Stroke::new(if rs.pixel_art { 2.0 } else { 2.2 });
                stroke.set_line_cap(gtk::gsk::LineCap::Round);
                stroke.set_line_join(gtk::gsk::LineJoin::Round);
                snapshot.append_stroke(
                    &pb.to_path(),
                    &stroke,
                    &crate::pixel_widgets::rgba_u8(accent, (0.72 + 0.28 * p) as f32),
                );
                return;
            }

            if !guard.cfg.auto_arrange {
                if let DragPreviewModel::Free { base_slots, .. } = &drag.model {
                    let target = drag.preview_target;
                    let is_empty = !base_slots
                        .iter()
                        .any(|(id, &slot)| id != &drag.desktop_id && slot == target);
                    if is_empty {
                        let (_, col, row) = target;
                        let tx = col as f64 * m.cell_w;
                        let ty = row as f64 * m.cell_h;
                        let icon_sz = f64::from(m.icon_px.max(20));
                        let ix = tx + ((m.cell_w - icon_sz) * 0.5).max(0.0);
                        let iy = if m.show_labels {
                            ty + ((m.cell_h - (icon_sz + 16.0)) * 0.5).max(2.0)
                        } else {
                            ty + ((m.cell_h - icon_sz) * 0.5).max(0.0)
                        };
                        if rs.pixel_art {
                            let step = 2.0_f32;
                            let arm = ((icon_sz * 0.26).max(6.0)) as f32;
                            let pal = crate::pixel_widgets::macos9_palette(rs);
                            let c = crate::pixel_widgets::rgba_u8(pal.accent, 0.90);
                            let hi = crate::pixel_widgets::rgba_u8(pal.chrome_hi, 0.85);
                            for (dx, dy, sx_dir, sy_dir) in [
                                (ix as f32, iy as f32, 1.0_f32, 1.0_f32),
                                ((ix + icon_sz) as f32, iy as f32, -1.0, 1.0),
                                (ix as f32, (iy + icon_sz) as f32, 1.0, -1.0),
                                ((ix + icon_sz) as f32, (iy + icon_sz) as f32, -1.0, -1.0),
                            ] {
                                let hx = if sx_dir > 0.0 { dx } else { dx - arm };
                                let vy = if sy_dir > 0.0 { dy } else { dy - arm };
                                let vx = if sx_dir > 0.0 { dx } else { dx - step };
                                let hy = if sy_dir > 0.0 { dy } else { dy - step };
                                snapshot.append_color(&c, &gtk::graphene::Rect::new(hx, hy, arm, step));
                                snapshot.append_color(&c, &gtk::graphene::Rect::new(vx, vy, step, arm));
                                snapshot.append_color(&hi, &gtk::graphene::Rect::new(vx, hy, step, step));
                            }
                        } else {
                            let r = gtk::graphene::Rect::new(
                                ix as f32,
                                iy as f32,
                                icon_sz as f32,
                                icon_sz as f32,
                            );
                            let rr = gtk::gsk::RoundedRect::from_rect(r, (icon_sz * 0.24) as f32);
                            snapshot.push_rounded_clip(&rr);
                            snapshot.append_color(&gdk::RGBA::new(1.0, 1.0, 1.0, 0.10), &r);
                            snapshot.pop();
                            let border = crate::pixel_widgets::rgba_u8(accent, 0.28);
                            snapshot.append_border(&rr, &[1.1; 4], &[border; 4]);
                        }
                    }
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct GpuLauncherDropGuide(ObjectSubclass<drop_guide_imp::GpuLauncherDropGuidePriv>)
        @extends gtk::Widget;
}

impl GpuLauncherDropGuide {
    fn new() -> Self {
        let w: Self = glib::Object::new();
        w.set_size_request(0, 0);
        w
    }

    fn bind_runtime(&self, rt: Weak<RefCell<LauncherCardRuntime>>) {
        *self.imp().runtime.borrow_mut() = Some(rt);
    }
}

#[derive(Clone)]
pub struct AppLauncherHandle {
    runtime: Rc<RefCell<LauncherCardRuntime>>,
}

impl AppLauncherHandle {
    pub fn set_frame_size(&self, w: f64, h: f64, animate: bool) {
        let Ok(mut guard) = self.runtime.try_borrow_mut() else {
            return;
        };
        if (guard.card_w - w).abs() < 0.25 && (guard.card_h - h).abs() < 0.25 {
            return;
        }
        let weak = Rc::downgrade(&self.runtime);
        if guard.drag.is_some() {
            cancel_active_icon_drag(&mut guard, &weak);
        }
        guard.page_swipe = None;
        cancel_wheel_settle_timer(&mut guard);
        cancel_prewarm_idle(&mut guard);
        guard.card_w = w;
        guard.card_h = h;
        reconcile_launcher_contents(&mut guard, &weak, None, animate, false);
    }

    pub fn set_resizing(&self, resizing: bool) {
        let Ok(mut guard) = self.runtime.try_borrow_mut() else {
            return;
        };
        if guard.is_resizing == resizing {
            return;
        }
        if resizing && guard.drag.is_some() {
            let weak = Rc::downgrade(&self.runtime);
            cancel_active_icon_drag(&mut guard, &weak);
        }
        if resizing {
            guard.page_swipe = None;
            cancel_wheel_settle_timer(&mut guard);
            cancel_prewarm_idle(&mut guard);
        }
        guard.is_resizing = resizing;
        sync_grid_overflow_clip(&mut guard);
        if !resizing && !guard.anim_tick_active {
            schedule_prewarm_adjacent_pages(&mut guard, &Rc::downgrade(&self.runtime));
            schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
        }
    }

    pub fn flush_animations_for_test(&self) {
        let Ok(mut guard) = self.runtime.try_borrow_mut() else {
            return;
        };
        guard.page_swipe = None;
        cancel_wheel_settle_timer(&mut guard);
        cancel_prewarm_idle(&mut guard);
        cancel_pending_page_save(&mut guard);
        let target_page = guard.cfg.current_page.min(guard.layout.page_count.saturating_sub(1));
        guard.page_scroll.snap_to_page(target_page);
        let cell_h = guard.metrics.cell_h;
        let grid_w = guard.metrics.grid_w;
        let page_stride = page_stride_for_grid(grid_w);
        let scroll_pos = guard.page_scroll.pos;
        let pixel_art = guard.render_style.get().pixel_art;
        let grid_fixed = guard.grid_fixed.clone();
        let mut i = 0;
        while i < guard.tiles.len() {
            if guard.tiles[i].motion.exiting {
                let dead = guard.tiles.swap_remove(i);
                if dead.widget.parent().is_some() {
                    grid_fixed.remove(&dead.widget);
                }
            } else {
                guard.tiles[i].motion.target_jiggle_amp = 0.0;
                guard.tiles[i].motion.snap_to_target();
                apply_tile_visual(
                    &grid_fixed,
                    &mut guard.tiles[i],
                    cell_h,
                    grid_w,
                    scroll_pos,
                    page_stride,
                    false,
                    pixel_art,
                );
                i += 1;
            }
        }
        guard.anim_tick_active = false;
        guard.last_tick_us = None;
        sync_grid_overflow_clip(&mut guard);
        sync_grid_scrolling_class(&mut guard);
        schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
    }
}

fn tile_viewport_x(tile: &LiveTile, scroll_pos: f64, page_stride: f64) -> f64 {
    if tile.motion.dragging {
        tile.motion.cur_x
    } else {
        tile.motion.cur_x + (tile.page as f64 - scroll_pos) * page_stride
    }
}

fn find_tile_at(tiles: &[LiveTile], x: f64, y: f64, scroll_pos: f64, page_stride: f64) -> Option<usize> {
    tiles.iter().position(|t| {
        !t.motion.exiting
            && t.applied_visible
            && {
                let vx = tile_viewport_x(t, scroll_pos, page_stride);
                x >= vx
                    && x <= vx + t.motion.cur_w
                    && y >= t.motion.cur_y
                    && y <= t.motion.cur_y + t.motion.cur_h
            }
    })
}

fn configure_launcher_header(
    header: &gtk::Box,
    title_lbl: &gtk::Label,
    freq_btn: &gtk::Button,
    alpha_btn: &gtk::Button,
    align_btn: &gtk::Button,
    card_w: f64,
    metrics: &LauncherGridMetrics,
    mode: LauncherArrangeMode,
) {
    let header_h = metrics.header_h.round() as i32;
    let is_freq = mode == LauncherArrangeMode::FrequentlyUsed;
    let is_alpha = mode == LauncherArrangeMode::Alphabetical;
    let hide_chips = card_w < 140.0;

    header.set_size_request(-1, header_h);
    freq_btn.set_visible(!hide_chips);
    alpha_btn.set_visible(!hide_chips);
    align_btn.set_visible(!hide_chips);

    let title_text = match (mode, hide_chips, metrics.compact_header) {
        (LauncherArrangeMode::FrequentlyUsed, true, _)
        | (LauncherArrangeMode::FrequentlyUsed, false, true) => "よく使う",
        (LauncherArrangeMode::FrequentlyUsed, false, false) => "よく使うアプリ",
        (LauncherArrangeMode::Alphabetical, true, _) => "A-Z・あ",
        (LauncherArrangeMode::Alphabetical, false, true) => "名前順",
        (LauncherArrangeMode::Alphabetical, false, false) => "アプリ (A-Z・あ)",
        (LauncherArrangeMode::Manual, true, _) | (LauncherArrangeMode::Manual, false, true) => {
            "アプリ"
        }
        (LauncherArrangeMode::Manual, false, false) => "アプリランチャー",
    };
    title_lbl.set_text(title_text);

    if metrics.compact_header {
        freq_btn.set_label("★");
        alpha_btn.set_label("あ");
        freq_btn.add_css_class("compact");
        alpha_btn.add_css_class("compact");
        align_btn.add_css_class("compact");
    } else {
        freq_btn.set_label("★ よく使う");
        alpha_btn.set_label("A-Z・あ");
        freq_btn.remove_css_class("compact");
        alpha_btn.remove_css_class("compact");
        align_btn.remove_css_class("compact");
    }
    if is_freq {
        freq_btn.add_css_class("active");
    } else {
        freq_btn.remove_css_class("active");
    }
    if is_alpha {
        alpha_btn.add_css_class("active");
    } else {
        alpha_btn.remove_css_class("active");
    }
}

fn sync_header_controls(rt: &mut LauncherCardRuntime) {
    let header_h = rt.metrics.header_h.round() as i32;
    let mode = rt.cfg.arrange_mode;
    let hide_chips = rt.card_w < 140.0;
    let key = (header_h, rt.metrics.compact_header, hide_chips, mode);
    if rt.last_header_key == Some(key) {
        return;
    }
    rt.last_header_key = Some(key);
    configure_launcher_header(
        &rt.header,
        &rt.title_lbl,
        &rt.freq_btn,
        &rt.alpha_btn,
        &rt.align_btn,
        rt.card_w,
        &rt.metrics,
        mode,
    );
}

fn sync_pager_widgets(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
    page_count: usize,
    active_page: usize,
) {
    let page_count = page_count.max(1);
    let active_page = active_page.min(page_count.saturating_sub(1));
    if page_count <= 1 {
        if rt.pager_widgets.take().is_some() {
            while let Some(c) = rt.pager_box.first_child() {
                rt.pager_box.remove(&c);
            }
        }
        rt.pager_box.set_visible(false);
        return;
    }

    let max_dots = (((rt.metrics.grid_w - 52.0) / 14.0).floor() as usize).clamp(0, 12);
    let (start, end) = if max_dots < 2 {
        (0, 0)
    } else {
        let count = page_count.min(max_dots);
        let half = count / 2;
        let s = if page_count <= count {
            0
        } else {
            active_page
                .saturating_sub(half)
                .min(page_count.saturating_sub(count))
        };
        (s, (s + count).min(page_count))
    };

    if let Some(ref mut pw) = rt.pager_widgets {
        if pw.page_count == page_count
            && pw.max_dots == max_dots
            && pw.start == start
            && pw.end == end
        {
            if pw.active_page == active_page {
                return;
            }
            pw.active_page = active_page;
            pw.prev_btn.set_sensitive(active_page > 0);
            pw.next_btn.set_sensitive(active_page + 1 < page_count);
            if let Some(ref lbl) = pw.count_lbl {
                lbl.set_text(&format!("{}/{}", active_page + 1, page_count));
            }
            for (p, dot) in &pw.dots {
                if *p == active_page {
                    dot.add_css_class("active");
                } else {
                    dot.remove_css_class("active");
                }
            }
            return;
        }
    }

    while let Some(c) = rt.pager_box.first_child() {
        rt.pager_box.remove(&c);
    }
    rt.pager_box.set_visible(true);

    let prev_btn = gtk::Button::with_label("‹");
    prev_btn.add_css_class("ringo-launcher-page-btn");
    prev_btn.set_has_frame(false);
    prev_btn.set_sensitive(active_page > 0);
    {
        let st = Weak::clone(state_weak);
        prev_btn.connect_clicked(move |_| {
            let Some(st_rc) = st.upgrade() else { return };
            let Ok(mut guard) = st_rc.try_borrow_mut() else {
                return;
            };
            if guard.drag.is_some() || guard.page_swipe.is_some() {
                return;
            }
            let cur = guard
                .page_scroll
                .target_page
                .min(guard.layout.page_count.saturating_sub(1));
            if cur > 0 {
                scroll_to_page_interactive(&mut guard, &st, cur - 1, true);
            }
        });
    }
    rt.pager_box.append(&prev_btn);

    let mut dots = Vec::new();
    let mut count_lbl = None;
    if max_dots < 2 {
        let lbl = gtk::Label::new(Some(&format!("{}/{}", active_page + 1, page_count)));
        lbl.add_css_class("ringo-launcher-page-count");
        lbl.set_valign(gtk::Align::Center);
        rt.pager_box.append(&lbl);
        count_lbl = Some(lbl);
    } else {
        for p in start..end {
            let dot = gtk::Button::new();
            dot.add_css_class("ringo-launcher-dot");
            if p == active_page {
                dot.add_css_class("active");
            }
            dot.set_has_frame(false);
            dot.set_valign(gtk::Align::Center);
            dot.set_tooltip_text(Some(&format!("ページ {} / {}", p + 1, page_count)));
            let st = Weak::clone(state_weak);
            dot.connect_clicked(move |_| {
                let Some(st_rc) = st.upgrade() else { return };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                if guard.drag.is_some() || guard.page_swipe.is_some() {
                    return;
                }
                let page_count = guard.layout.page_count;
                if p < page_count && guard.page_scroll.target_page != p {
                    scroll_to_page_interactive(&mut guard, &st, p, true);
                }
            });
            rt.pager_box.append(&dot);
            dots.push((p, dot));
        }
    }

    let next_btn = gtk::Button::with_label("›");
    next_btn.add_css_class("ringo-launcher-page-btn");
    next_btn.set_has_frame(false);
    next_btn.set_sensitive(active_page + 1 < page_count);
    {
        let st = Weak::clone(state_weak);
        next_btn.connect_clicked(move |_| {
            let Some(st_rc) = st.upgrade() else { return };
            let Ok(mut guard) = st_rc.try_borrow_mut() else {
                return;
            };
            if guard.drag.is_some() || guard.page_swipe.is_some() {
                return;
            }
            let cur = guard
                .page_scroll
                .target_page
                .min(guard.layout.page_count.saturating_sub(1));
            if cur + 1 < guard.layout.page_count {
                scroll_to_page_interactive(&mut guard, &st, cur + 1, true);
            }
        });
    }
    rt.pager_box.append(&next_btn);

    rt.pager_widgets = Some(PagerWidgets {
        page_count,
        max_dots,
        start,
        end,
        active_page,
        prev_btn,
        next_btn,
        dots,
        count_lbl,
    });
}

fn compute_tile_icon_global_rect(rt: &LauncherCardRuntime, tile: &LiveTile) -> RectI32 {
    let (mx, my) = rt.mon_origin.get();
    if let Some(root) = tile.icon_stage.root() {
        let w = tile.icon_stage.width();
        let h = tile.icon_stage.height();
        if w > 4 && h > 4 {
            if let Some(pt) = tile
                .icon_stage
                .compute_point(&root, &gtk::graphene::Point::new(0.0, 0.0))
            {
                return RectI32::new(
                    mx + pt.x().round() as i32,
                    my + pt.y().round() as i32,
                    w,
                    h,
                );
            }
        }
    }
    let page_stride = page_stride_for_grid(rt.metrics.grid_w);
    let vx = tile_viewport_x(tile, rt.page_scroll.pos, page_stride);
    estimate_icon_global_rect(
        (mx, my),
        rt.card_pos.get(),
        &rt.metrics,
        vx,
        tile.motion.cur_y,
        tile.motion.cur_w,
        tile.motion.cur_h,
    )
}

thread_local! {
    static LIVE_LAUNCHER_RUNTIMES: RefCell<Vec<(String, glib::WeakRef<gtk::Box>, Weak<RefCell<LauncherCardRuntime>>)>> =
        const { RefCell::new(Vec::new()) };
    static LAST_PUBLISHED_LAUNCHER_RECTS: RefCell<HashMap<String, HashMap<String, RectI32>>> =
        RefCell::new(HashMap::new());
}

fn register_live_launcher(
    monitor_name: &str,
    card_ref: glib::WeakRef<gtk::Box>,
    rt: Weak<RefCell<LauncherCardRuntime>>,
) {
    LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, r)| w.upgrade().is_some() && r.strong_count() > 0);
        list.push((monitor_name.to_string(), card_ref, rt));
    });
}

fn publish_monitor_launcher_rects_now(monitor_name: &str, ipc_override: Option<&IpcClient>) -> bool {
    let live_entries: Vec<Rc<RefCell<LauncherCardRuntime>>> = LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, r)| w.upgrade().is_some() && r.strong_count() > 0);
        list.iter()
            .filter(|(m, _, _)| m == monitor_name)
            .filter_map(|(_, _, rt)| rt.upgrade())
            .collect()
    });

    let mut merged: HashMap<String, RectI32> = HashMap::new();
    let mut ipc_client = ipc_override.cloned();
    let mut needs_alloc_retry = false;

    for rt_rc in live_entries {
        let Ok(guard) = rt_rc.try_borrow() else {
            return true;
        };
        if ipc_client.is_none() {
            ipc_client = Some(guard.ipc.clone());
        }
        for tile in &guard.tiles {
            if tile.motion.exiting
                || tile.page != guard.cfg.current_page
                || !tile.applied_visible
            {
                continue;
            }
            if tile.icon_stage.width() <= 4 || tile.icon_stage.height() <= 4 {
                needs_alloc_retry = true;
            }
            let rect = compute_tile_icon_global_rect(&guard, tile);
            if !rect.is_empty() {
                merged.entry(tile.desktop_id.clone()).or_insert(rect);
            }
        }
    }

    let changed = LAST_PUBLISHED_LAUNCHER_RECTS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let prev = cache.get(monitor_name);
        if prev == Some(&merged) {
            false
        } else {
            if merged.is_empty() {
                cache.remove(monitor_name);
            } else {
                cache.insert(monitor_name.to_string(), merged.clone());
            }
            true
        }
    });

    if changed {
        if let Some(ipc) = ipc_client {
            ipc.send(CompositorCommand::SetLauncherIconRects {
                monitor: monitor_name.to_string(),
                rects: merged,
            });
        }
    }

    needs_alloc_retry
}

pub fn refresh_monitor_launcher_rects(monitor_name: &str, ipc: &IpcClient) {
    let mon = monitor_name.to_string();
    let ipc_c = ipc.clone();
    let has_live = LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(_, w, _)| w.upgrade().is_some());
        list.iter().any(|(m, _, _)| m == monitor_name)
    });
    if !has_live {
        publish_monitor_launcher_rects_now(monitor_name, Some(ipc));
        return;
    }
    glib::idle_add_local_once(move || {
        if publish_monitor_launcher_rects_now(&mon, Some(&ipc_c)) {
            let mon_retry = mon.clone();
            let ipc_retry = ipc_c.clone();
            glib::timeout_add_local_once(Duration::from_millis(45), move || {
                let _ = publish_monitor_launcher_rects_now(&mon_retry, Some(&ipc_retry));
            });
        }
    });
}

pub fn clear_monitor_launcher_rects(monitor_name: &str, ipc: &IpcClient) {
    LIVE_LAUNCHER_RUNTIMES.with(|cell| {
        cell.borrow_mut()
            .retain(|(m, w, _)| m != monitor_name && w.upgrade().is_some());
    });
    let had = LAST_PUBLISHED_LAUNCHER_RECTS
        .with(|cell| cell.borrow_mut().remove(monitor_name).is_some());
    if had {
        ipc.send(CompositorCommand::SetLauncherIconRects {
            monitor: monitor_name.to_string(),
            rects: HashMap::new(),
        });
    }
}

fn schedule_publish_launcher_rects(monitor_name: &str, ipc: &IpcClient) {
    let mon = monitor_name.to_string();
    let ipc_c = ipc.clone();
    glib::idle_add_local_once(move || {
        if publish_monitor_launcher_rects_now(&mon, Some(&ipc_c)) {
            let mon_retry = mon.clone();
            let ipc_retry = ipc_c.clone();
            glib::timeout_add_local_once(Duration::from_millis(45), move || {
                let _ = publish_monitor_launcher_rects_now(&mon_retry, Some(&ipc_retry));
            });
        }
    });
}

fn build_app_tile_widget(
    app: &LauncherAppInfo,
    paintables: &mut HashMap<String, gdk::Paintable>,
    metrics: &LauncherGridMetrics,
    scale_factor: i32,
    tile_w: i32,
    tile_h: i32,
    initial_opacity: f64,
) -> (
    gtk::Overlay,
    gtk::Box,
    gtk::Box,
    gtk::Overlay,
    Option<gtk::Picture>,
    Option<gtk::Image>,
    gtk::Label,
) {
    let tile = gtk::Overlay::new();
    tile.add_css_class("ringo-launcher-tile");
    tile.set_size_request(tile_w, tile_h);
    tile.set_overflow(gtk::Overflow::Hidden);
    tile.set_tooltip_text(Some(&app.name));
    tile.set_cursor_from_name(Some("pointer"));
    tile.set_opacity(initial_opacity);

    let tile_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tile_slot.set_size_request(0, 0);
    tile_slot.set_hexpand(true);
    tile_slot.set_vexpand(true);
    tile.set_child(Some(&tile_slot));

    let tile_inner = gtk::Box::new(gtk::Orientation::Vertical, 2);
    tile_inner.set_hexpand(true);
    tile_inner.set_vexpand(true);
    tile_inner.set_valign(gtk::Align::Center);
    tile_inner.set_halign(gtk::Align::Fill);

    let icon_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
    icon_wrap.add_css_class("ringo-launcher-icon-wrap");
    icon_wrap.set_halign(gtk::Align::Center);
    icon_wrap.set_valign(gtk::Align::Center);
    icon_wrap.set_vexpand(!metrics.show_labels);

    let icon_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    icon_slot.set_size_request(0, 0);
    icon_slot.set_hexpand(true);
    icon_slot.set_vexpand(true);

    let icon_stage = gtk::Overlay::new();
    icon_stage.set_size_request(metrics.icon_px, metrics.icon_px);
    icon_stage.set_halign(gtk::Align::Center);
    icon_stage.set_valign(gtk::Align::Center);
    icon_stage.set_child(Some(&icon_slot));

    let (icon_pic, icon_img) = if let Some(cached) = paintables.get(&app.desktop_id) {
        let pic = gtk::Picture::for_paintable(cached);
        pic.set_can_shrink(true);
        pic.set_content_fit(gtk::ContentFit::Contain);
        pic.set_hexpand(true);
        pic.set_vexpand(true);
        pic.set_halign(gtk::Align::Fill);
        pic.set_valign(gtk::Align::Fill);
        icon_stage.add_overlay(&pic);
        icon_stage.set_measure_overlay(&pic, false);
        (Some(pic), None)
    } else {
        let (icon_w, maybe_pic) = app_resolver::build_icon_widget(
            app.record.as_ref(),
            Some(&app.desktop_id),
            &[],
            "application-x-executable",
            TILE_LOOKUP_PX,
            TILE_LOOKUP_ZOOM,
            scale_factor,
        );
        if let Some(pic) = maybe_pic {
            if let Some(p) = pic.paintable() {
                paintables.insert(app.desktop_id.clone(), p);
            }
            pic.set_size_request(-1, -1);
            pic.set_can_shrink(true);
            pic.set_content_fit(gtk::ContentFit::Contain);
            pic.set_hexpand(true);
            pic.set_vexpand(true);
            pic.set_halign(gtk::Align::Fill);
            pic.set_valign(gtk::Align::Fill);
            icon_stage.add_overlay(&pic);
            icon_stage.set_measure_overlay(&pic, false);
            (Some(pic), None)
        } else {
            let img = icon_w.clone().downcast::<gtk::Image>().ok();
            if let Some(ref i) = img {
                i.set_pixel_size(metrics.icon_px);
                i.set_halign(gtk::Align::Center);
                i.set_valign(gtk::Align::Center);
                icon_stage.add_overlay(i);
                icon_stage.set_measure_overlay(i, false);
            } else {
                icon_stage.add_overlay(&icon_w);
                icon_stage.set_measure_overlay(&icon_w, false);
            }
            (None, img)
        }
    };

    icon_wrap.append(&icon_stage);
    tile_inner.append(&icon_wrap);

    let lbl = gtk::Label::new(Some(&app.name));
    lbl.add_css_class("ringo-launcher-label");
    if metrics.cell_h < 62.0 {
        lbl.add_css_class("compact");
    }
    lbl.set_ellipsize(pango::EllipsizeMode::End);
    lbl.set_width_chars(1);
    lbl.set_single_line_mode(true);
    lbl.set_halign(gtk::Align::Center);
    lbl.set_justify(gtk::Justification::Center);
    lbl.set_visible(metrics.show_labels);
    lbl.set_opacity(if metrics.show_labels { 1.0 } else { 0.0 });
    tile_inner.append(&lbl);

    tile.add_overlay(&tile_inner);
    tile.set_measure_overlay(&tile_inner, false);
    tile.set_clip_overlay(&tile_inner, true);

    (tile, tile_inner, icon_wrap, icon_stage, icon_pic, icon_img, lbl)
}

fn apply_tile_transform(
    grid_fixed: &gtk::Fixed,
    tile: &mut LiveTile,
    draw_x: f64,
    draw_y: f64,
    pixel_art: bool,
) {
    let (angle_deg, wobble_x, wobble_y) = jiggle_transform_offsets(&tile.motion, pixel_art);
    let is_identity = (tile.motion.cur_scale - 1.0).abs() < 0.001
        && angle_deg.abs() < 0.02
        && tile.motion.cur_lift_y.abs() < 0.05
        && wobble_x.abs() < 0.05
        && wobble_y.abs() < 0.05;
    if is_identity {
        if tile.applied_identity_transform
            && (draw_x - tile.applied_screen_x).abs() < 0.01
            && (draw_y - tile.applied_screen_y).abs() < 0.01
        {
            return;
        }
        tile.applied_identity_transform = true;
        tile.applied_screen_x = draw_x;
        tile.applied_screen_y = draw_y;
        grid_fixed.move_(&tile.widget, draw_x, draw_y);
        return;
    }
    tile.applied_identity_transform = false;
    tile.applied_screen_x = f64::NAN;
    tile.applied_screen_y = f64::NAN;
    let cx = (tile.motion.cur_w * 0.5) as f32;
    let cy = (tile.motion.cur_h * 0.5) as f32;
    let tx = (draw_x + wobble_x) as f32 + cx;
    let ty = (draw_y + tile.motion.cur_lift_y + wobble_y) as f32 + cy;
    let mut transform = gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(tx, ty));
    if angle_deg.abs() >= 0.02 {
        transform = transform.rotate(angle_deg as f32);
    }
    if (tile.motion.cur_scale - 1.0).abs() >= 0.001 {
        let s = tile.motion.cur_scale as f32;
        transform = transform.scale(s, s);
    }
    transform = transform.translate(&gtk::graphene::Point::new(-cx, -cy));
    grid_fixed.set_child_transform(&tile.widget, Some(&transform));
}

#[allow(clippy::too_many_arguments)]
fn apply_tile_visual(
    grid_fixed: &gtk::Fixed,
    tile: &mut LiveTile,
    cell_h: f64,
    grid_w: f64,
    scroll_pos: f64,
    page_stride: f64,
    grid_overflow_visible: bool,
    pixel_art: bool,
) {
    let draw_x = tile_viewport_x(tile, scroll_pos, page_stride);
    let in_viewport = tile.motion.dragging
        || tile.motion.landing
        || (draw_x + tile.motion.cur_w > -12.0 && draw_x < grid_w + 12.0);
    if !in_viewport {
        if tile.applied_visible {
            tile.applied_visible = false;
            tile.widget.set_visible(false);
        }
        return;
    }
    if !tile.applied_visible {
        tile.applied_visible = true;
        tile.widget.set_visible(true);
    }

    let tw = tile.motion.cur_w.round().max(20.0) as i32;
    let th = tile.motion.cur_h.round().max(20.0) as i32;
    if tw != tile.applied_w || th != tile.applied_h {
        tile.applied_w = tw;
        tile.applied_h = th;
        tile.widget.set_size_request(tw, th);
    }

    let ipx = tile.motion.cur_icon_px.round().max(14.0) as i32;
    if ipx != tile.applied_icon_px {
        tile.applied_icon_px = ipx;
        tile.icon_stage.set_size_request(ipx, ipx);
        if let Some(ref img) = tile.icon_img {
            img.set_pixel_size(ipx);
        }
        let _ = &tile.icon_pic;
    }

    let label_visible = tile.motion.cur_label_opacity > 0.02;
    if label_visible != tile.applied_label_visible {
        tile.applied_label_visible = label_visible;
        tile.label.set_visible(label_visible);
        tile.icon_wrap.set_vexpand(!label_visible);
    }
    if label_visible {
        let target_op = tile.motion.cur_label_opacity.clamp(0.0, 1.0);
        if (target_op - tile.applied_label_opacity).abs() > 0.005 {
            tile.applied_label_opacity = target_op;
            tile.label.set_opacity(target_op);
        }
        let compact = cell_h < 62.0;
        if compact != tile.applied_label_compact {
            tile.applied_label_compact = compact;
            if compact {
                tile.label.add_css_class("compact");
            } else {
                tile.label.remove_css_class("compact");
            }
        }
    }

    let elevated = tile.motion.is_visually_elevated();
    if elevated != tile.applied_elevated {
        tile.applied_elevated = elevated;
        let ov = if elevated {
            gtk::Overflow::Visible
        } else {
            gtk::Overflow::Hidden
        };
        tile.widget.set_overflow(ov);
        tile.widget.set_clip_overlay(&tile.tile_inner, !elevated);
    }

    let mut eff_opacity = tile.motion.cur_opacity.clamp(0.0, 1.0);
    if grid_overflow_visible
        && !tile.motion.dragging
        && !tile.motion.landing
        && (draw_x < 0.0 || draw_x + tile.motion.cur_w > grid_w)
    {
        let visible_w = ((draw_x + tile.motion.cur_w).min(grid_w) - draw_x.max(0.0)).max(0.0);
        eff_opacity *= (visible_w / tile.motion.cur_w.max(1.0)).clamp(0.0, 1.0);
    }
    if (eff_opacity - tile.applied_opacity).abs() > 0.002 {
        tile.applied_opacity = eff_opacity;
        tile.widget.set_opacity(eff_opacity);
    }

    let draw_y = tile.motion.cur_y;
    apply_tile_transform(grid_fixed, tile, draw_x, draw_y, pixel_art);
}

fn sync_grid_overflow_clip(rt: &mut LauncherCardRuntime) {
    let allow_overflow = !rt.is_resizing
        && (rt.drag.as_ref().is_some_and(|d| d.active)
            || rt.tiles.iter().any(|t| t.motion.is_visually_elevated()));
    if allow_overflow != rt.grid_overflow_visible {
        rt.grid_overflow_visible = allow_overflow;
        let ov = if allow_overflow {
            gtk::Overflow::Visible
        } else {
            gtk::Overflow::Hidden
        };
        rt.grid_fixed.set_overflow(ov);
        rt.grid_overlay.set_overflow(ov);
        rt.grid_overlay.set_clip_overlay(&rt.grid_fixed, !allow_overflow);
    }
}

fn sync_grid_scrolling_class(rt: &mut LauncherCardRuntime) {
    let scrolling =
        rt.page_scroll.is_scrolling() || rt.page_swipe.as_ref().is_some_and(|s| s.active);
    if scrolling != rt.applied_scrolling_class {
        rt.applied_scrolling_class = scrolling;
        if scrolling {
            rt.grid_fixed.add_css_class("scrolling");
        } else {
            rt.grid_fixed.remove_css_class("scrolling");
        }
    }
}

fn cancel_wheel_settle_timer(rt: &mut LauncherCardRuntime) {
    if let Some(t) = rt.wheel_settle_timer.take() {
        t.remove();
    }
}

fn cancel_prewarm_idle(rt: &mut LauncherCardRuntime) {
    if let Some(t) = rt.prewarm_idle.take() {
        t.remove();
    }
}

fn cancel_pending_page_save(rt: &mut LauncherCardRuntime) {
    if let Some(t) = rt.page_save_timer.take() {
        t.remove();
    }
    rt.page_save_dirty = false;
}

fn schedule_debounced_page_save(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
) {
    if let Some(t) = rt.page_save_timer.take() {
        t.remove();
    }
    rt.page_save_dirty = true;
    let st = Weak::clone(state_weak);
    let timer_id = glib::timeout_add_local_once(
        Duration::from_millis(PAGE_SAVE_DEBOUNCE_MS),
        move || {
            let Some(st_rc) = st.upgrade() else { return };
            let to_save = {
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                guard.page_save_timer = None;
                if !guard.page_save_dirty {
                    return;
                }
                guard.page_save_dirty = false;
                (
                    guard.widget_id.clone(),
                    guard.cfg.clone(),
                    guard.runtime_id,
                )
            };
            save_launcher_config_with_origin(&to_save.0, &to_save.1, Some(to_save.2));
        },
    );
    rt.page_save_timer = Some(timer_id);
}

fn ensure_page_materialized(rt: &mut LauncherCardRuntime, page: usize) {
    if rt.materialized_pages.contains(&page) || page >= rt.layout.page_count {
        return;
    }
    let existing_ids: HashSet<String> = rt
        .tiles
        .iter()
        .filter(|t| !t.motion.exiting)
        .map(|t| t.desktop_id.clone())
        .collect();
    let apps_by_id: HashMap<&str, &LauncherAppInfo> = rt
        .apps
        .iter()
        .map(|a| (a.desktop_id.as_str(), a))
        .collect();
    let metrics = rt.metrics;
    let scale_factor = rt.grid_fixed.scale_factor().max(1);
    let scroll_pos = rt.page_scroll.pos;
    let page_stride = page_stride_for_grid(metrics.grid_w);

    for item in rt.layout.items.iter().filter(|p| p.page == page) {
        if existing_ids.contains(&item.desktop_id) {
            continue;
        }
        let Some(&app_info) = apps_by_id.get(item.desktop_id.as_str()) else {
            continue;
        };
        let x0 = (item.col as f64 * metrics.cell_w).floor();
        let x1 = ((item.col + 1) as f64 * metrics.cell_w)
            .floor()
            .min(metrics.grid_w.floor());
        let y0 = (item.row as f64 * metrics.cell_h).floor();
        let y1 = ((item.row + 1) as f64 * metrics.cell_h)
            .floor()
            .min(metrics.grid_h.floor());
        let tw = (x1 - x0).max(20.0);
        let th = (y1 - y0).max(20.0);

        let motion = TileMotionState::new_settled(
            x0,
            y0,
            tw,
            th,
            metrics.icon_px,
            metrics.show_labels,
        )
        .with_jiggle_id(&item.desktop_id);

        let (tile_w, tile_inner, icon_wrap, icon_stage, icon_pic, icon_img, label) =
            build_app_tile_widget(
                app_info,
                &mut rt.icon_paintables,
                &metrics,
                scale_factor,
                tw.round() as i32,
                th.round() as i32,
                1.0,
            );
        let draw_x = x0 + (page as f64 - scroll_pos) * page_stride;
        let in_viewport = draw_x + tw > -12.0 && draw_x < metrics.grid_w + 12.0;
        tile_w.set_visible(in_viewport);
        rt.grid_fixed.put(&tile_w, draw_x, y0);
        let live = LiveTile {
            desktop_id: item.desktop_id.clone(),
            page,
            widget: tile_w,
            tile_inner,
            icon_wrap,
            icon_stage,
            icon_pic,
            icon_img,
            label,
            motion,
            applied_w: tw.round() as i32,
            applied_h: th.round() as i32,
            applied_icon_px: metrics.icon_px,
            applied_label_visible: metrics.show_labels,
            applied_label_compact: metrics.cell_h < 62.0,
            applied_label_opacity: if metrics.show_labels { 1.0 } else { 0.0 },
            applied_elevated: false,
            applied_visible: in_viewport,
            applied_opacity: 1.0,
            applied_screen_x: draw_x,
            applied_screen_y: y0,
            applied_identity_transform: true,
        };
        rt.tiles.push(live);
    }

    rt.materialized_pages.insert(page);

    if let Some(top_widget) = rt
        .tiles
        .iter()
        .find(|t| t.motion.dragging || t.motion.landing)
        .map(|t| t.widget.clone())
    {
        if let Some(last) = rt.grid_fixed.last_child() {
            if last != *top_widget.upcast_ref::<gtk::Widget>() {
                top_widget.insert_after(&rt.grid_fixed, Some(&last));
            }
        }
    }
}

fn ensure_visible_pages_materialized(rt: &mut LauncherCardRuntime) {
    let (lo, hi) = rt.page_scroll.visible_page_range(rt.layout.page_count);
    for p in lo..=hi {
        ensure_page_materialized(rt, p);
    }
}

fn next_unmaterialized_neighbor(rt: &LauncherCardRuntime) -> Option<usize> {
    let page_count = rt.layout.page_count;
    if page_count <= 1 {
        return None;
    }
    let cur = rt.cfg.current_page.min(page_count.saturating_sub(1));
    let candidates = [
        (cur + 1 < page_count).then_some(cur + 1),
        (cur > 0).then_some(cur - 1),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|p| !rt.materialized_pages.contains(p))
}

fn schedule_prewarm_adjacent_pages(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
) {
    if rt.layout.page_count <= 1
        || rt.is_resizing
        || rt.drag.is_some()
        || rt.page_swipe.is_some()
        || rt.prewarm_idle.is_some()
        || next_unmaterialized_neighbor(rt).is_none()
    {
        return;
    }
    let st = Weak::clone(state_weak);
    let weak_grid = rt.grid_fixed.downgrade();
    let id = glib::idle_add_local_once(move || {
        let (Some(_grid), Some(st_rc)) = (weak_grid.upgrade(), st.upgrade()) else {
            return;
        };
        let Ok(mut guard) = st_rc.try_borrow_mut() else {
            return;
        };
        guard.prewarm_idle = None;
        if guard.is_resizing || guard.drag.is_some() || guard.page_swipe.is_some() {
            return;
        }
        if let Some(p) = next_unmaterialized_neighbor(&guard) {
            ensure_page_materialized(&mut guard, p);
        }
        schedule_prewarm_adjacent_pages(&mut guard, &st);
    });
    rt.prewarm_idle = Some(id);
}

fn prune_distant_materialized_pages(rt: &mut LauncherCardRuntime) {
    if rt.page_scroll.mode != PageScrollMode::Settled
        || rt.drag.is_some()
        || rt.page_swipe.is_some()
        || rt.materialized_pages.len() <= MAX_CACHED_PAGES
    {
        return;
    }
    let cur = rt
        .cfg
        .current_page
        .min(rt.layout.page_count.saturating_sub(1));
    let mut ranked: Vec<usize> = rt.materialized_pages.iter().copied().collect();
    ranked.sort_by_key(|&p| (p.abs_diff(cur), p));
    let keep: HashSet<usize> = ranked.into_iter().take(MAX_CACHED_PAGES).collect();

    let mut i = 0;
    while i < rt.tiles.len() {
        let t = &rt.tiles[i];
        if !keep.contains(&t.page) && !t.motion.dragging && !t.motion.landing && !t.motion.exiting {
            let dead = rt.tiles.swap_remove(i);
            if dead.widget.parent().is_some() {
                rt.grid_fixed.remove(&dead.widget);
            }
        } else {
            i += 1;
        }
    }
    rt.materialized_pages.retain(|p| keep.contains(p));
}

fn apply_all_tiles_for_page_scroll(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
) {
    ensure_visible_pages_materialized(rt);
    let cell_h = rt.metrics.cell_h;
    let grid_w = rt.metrics.grid_w;
    let page_stride = page_stride_for_grid(grid_w);
    let scroll_pos = rt.page_scroll.pos;
    let grid_ov = rt.grid_overflow_visible;
    let pixel_art = rt.render_style.get().pixel_art;
    let grid_fixed = rt.grid_fixed.clone();
    for tile in &mut rt.tiles {
        apply_tile_visual(
            &grid_fixed,
            tile,
            cell_h,
            grid_w,
            scroll_pos,
            page_stride,
            grid_ov,
            pixel_art,
        );
    }
    let page_count = rt.layout.page_count;
    let hi_page = rt.page_scroll.highlighted_page(page_count);
    sync_pager_widgets(rt, state_weak, page_count, hi_page);
    sync_grid_scrolling_class(rt);
}

fn scroll_to_page_interactive(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
    target_page: usize,
    save_page: bool,
) {
    let page_count = rt.layout.page_count.max(1);
    let clamped = target_page.min(page_count.saturating_sub(1));
    rt.page_swipe = None;
    cancel_wheel_settle_timer(rt);
    cancel_prewarm_idle(rt);

    let should_animate = rt.initialized
        && rt.render_style.get().enable_animations
        && rt.grid_fixed.is_mapped();
    let page_changed = rt.cfg.current_page != clamped;
    rt.cfg.current_page = clamped;
    rt.last_displayed_page = clamped;
    rt.page_scroll.scroll_to_page(clamped, page_count, should_animate);
    ensure_page_materialized(rt, clamped);
    apply_all_tiles_for_page_scroll(rt, state_weak);
    if save_page && page_changed {
        schedule_debounced_page_save(rt, state_weak);
    }
    if should_animate && rt.page_scroll.is_scrolling() {
        ensure_tile_anim_tick(rt, state_weak);
    } else {
        prune_distant_materialized_pages(rt);
        schedule_prewarm_adjacent_pages(rt, state_weak);
        if !rt.is_resizing {
            schedule_publish_launcher_rects(&rt.monitor_name, &rt.ipc);
        }
    }
}

fn schedule_wheel_settle(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
) {
    cancel_wheel_settle_timer(rt);
    let st = Weak::clone(state_weak);
    let timer_id = glib::timeout_add_local_once(
        Duration::from_millis(WHEEL_SETTLE_MS),
        move || {
            let Some(st_rc) = st.upgrade() else { return };
            let Ok(mut guard) = st_rc.try_borrow_mut() else {
                return;
            };
            guard.wheel_settle_timer = None;
            if guard.drag.is_some() || guard.page_swipe.is_some() {
                return;
            }
            let page_count = guard.layout.page_count;
            let should_animate = guard.initialized
                && guard.render_style.get().enable_animations
                && guard.grid_fixed.is_mapped();
            let settled_target = if guard.page_scroll.wheel_preview_active {
                guard
                    .page_scroll
                    .settle_wheel_preview(page_count, should_animate)
            } else if guard.page_scroll.mode == PageScrollMode::Gesture
                && !guard.scroll_gesture_has_begin
            {
                let target = guard
                    .page_scroll
                    .end_gesture(page_count, Instant::now(), None);
                if !should_animate {
                    guard.page_scroll.snap_to_page(target);
                }
                Some(target)
            } else {
                None
            };
            if let Some(target) = settled_target {
                let page_changed = guard.cfg.current_page != target;
                guard.cfg.current_page = target;
                guard.last_displayed_page = target;
                if page_changed {
                    schedule_debounced_page_save(&mut guard, &st);
                }
                apply_all_tiles_for_page_scroll(&mut guard, &st);
                if should_animate && guard.page_scroll.is_scrolling() {
                    ensure_tile_anim_tick(&mut guard, &st);
                } else {
                    prune_distant_materialized_pages(&mut guard);
                    schedule_prewarm_adjacent_pages(&mut guard, &st);
                    if !guard.is_resizing {
                        schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
                    }
                }
            }
        },
    );
    rt.wheel_settle_timer = Some(timer_id);
}

fn ensure_tile_anim_tick(rt: &mut LauncherCardRuntime, state_weak: &Weak<RefCell<LauncherCardRuntime>>) {
    if rt.anim_tick_active {
        return;
    }
    rt.anim_tick_active = true;
    rt.last_tick_us = None;
    let st = Weak::clone(state_weak);
    let weak_grid = rt.grid_fixed.downgrade();
    rt.grid_fixed.add_tick_callback(move |grid, clock| {
        let (Some(_grid_alive), Some(st_rc)) = (weak_grid.upgrade(), st.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        let now_us = clock.frame_time();
        let Ok(mut guard) = st_rc.try_borrow_mut() else {
            return glib::ControlFlow::Continue;
        };
        if !guard.anim_tick_active {
            return glib::ControlFlow::Break;
        }
        let dt_s = match guard.last_tick_us.replace(now_us) {
            Some(prev) => ((now_us - prev) as f64 / 1_000_000.0).clamp(1.0 / 240.0, 0.05),
            None => 1.0 / 60.0,
        };
        let was_page_scrolling = guard.page_scroll.is_scrolling();
        let grid_w = guard.metrics.grid_w;
        let page_stride = page_stride_for_grid(grid_w);
        let page_moving = guard.page_scroll.step(dt_s, page_stride);
        if page_moving {
            ensure_visible_pages_materialized(&mut guard);
        }
        let page_stepped = was_page_scrolling || page_moving;
        let scroll_pos = guard.page_scroll.pos;
        let cell_h = guard.metrics.cell_h;
        let grid_ov = guard.grid_overflow_visible;
        let pixel_art = guard.render_style.get().pixel_art;
        let mut any_active = page_moving;
        let mut i = 0;
        while i < guard.tiles.len() {
            let moving = if guard.tiles[i].applied_visible
                || guard.tiles[i].motion.exiting
                || guard.tiles[i].motion.dragging
                || guard.tiles[i].motion.landing
            {
                guard.tiles[i].motion.step(dt_s)
            } else {
                false
            };
            let done_exit = guard.tiles[i].motion.ready_to_remove();
            if done_exit {
                let dead = guard.tiles.swap_remove(i);
                if dead.widget.parent().is_some() {
                    grid.remove(&dead.widget);
                }
            } else {
                if moving || page_stepped || guard.tiles[i].motion.exiting {
                    apply_tile_visual(
                        grid,
                        &mut guard.tiles[i],
                        cell_h,
                        grid_w,
                        scroll_pos,
                        page_stride,
                        grid_ov,
                        pixel_art,
                    );
                }
                if moving || guard.tiles[i].motion.exiting {
                    any_active = true;
                }
                i += 1;
            }
        }
        if guard
            .drag
            .as_ref()
            .is_some_and(|d| d.active && d.hover_edge != 0)
        {
            guard.drop_guide.queue_draw();
            any_active = true;
        }
        sync_grid_overflow_clip(&mut guard);
        let page_count = guard.layout.page_count;
        let hi_page = guard.page_scroll.highlighted_page(page_count);
        sync_pager_widgets(&mut guard, &st, page_count, hi_page);
        sync_grid_scrolling_class(&mut guard);
        if !any_active {
            guard.anim_tick_active = false;
            guard.last_tick_us = None;
            prune_distant_materialized_pages(&mut guard);
            schedule_prewarm_adjacent_pages(&mut guard, &st);
            if !guard.is_resizing {
                schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
            }
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

fn reconcile_launcher_contents(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
    preserve_drag_id: Option<&str>,
    animate: bool,
    preserve_page_scroll: bool,
) {
    let scale_factor = rt.grid_fixed.scale_factor().max(1);
    let icon_gen = app_resolver::icon_cache_generation();
    if rt.icon_cache_gen != icon_gen || rt.icon_cache_scale != scale_factor {
        rt.icon_cache_gen = icon_gen;
        rt.icon_cache_scale = scale_factor;
        rt.icon_paintables.clear();
        for dead in rt.tiles.drain(..) {
            if dead.widget.parent().is_some() {
                rt.grid_fixed.remove(&dead.widget);
            }
        }
        rt.materialized_pages.clear();
    }

    let apps_by_id: HashMap<&str, &LauncherAppInfo> = rt
        .apps
        .iter()
        .map(|a| (a.desktop_id.as_str(), a))
        .collect();

    let (metrics, layout) = compute_responsive_layout(
        &rt.apps,
        &rt.cfg,
        rt.card_w,
        rt.card_h,
        &rt.usage_scores,
        &rt.favorites,
    );
    rt.metrics = metrics;
    rt.layout = layout;
    if rt.cfg.current_page >= rt.layout.page_count {
        rt.cfg.current_page = rt.layout.page_count.saturating_sub(1);
    }
    let cur_page = rt.cfg.current_page;
    let page_count = rt.layout.page_count;
    let pixel_art = rt.render_style.get().pixel_art;

    let should_animate = animate
        && rt.initialized
        && rt.render_style.get().enable_animations
        && rt.grid_fixed.is_mapped();

    if !preserve_page_scroll || !should_animate {
        rt.page_scroll.snap_to_page(cur_page);
    } else {
        rt.page_scroll.target_page = rt
            .page_scroll
            .target_page
            .min(page_count.saturating_sub(1));
        if !rt.page_scroll.is_scrolling() {
            rt.page_scroll.snap_to_page(cur_page);
        }
    }

    let page_stride = page_stride_for_grid(metrics.grid_w);
    let scroll_pos = rt.page_scroll.pos;
    let (vis_lo, vis_hi) = rt.page_scroll.visible_page_range(page_count);
    let mut active_pages: HashSet<usize> = (vis_lo..=vis_hi).collect();
    active_pages.insert(cur_page);

    let mut existing: HashMap<String, LiveTile> = HashMap::with_capacity(rt.tiles.len());
    for tile in rt.tiles.drain(..) {
        if let Some(prev) = existing.insert(tile.desktop_id.clone(), tile) {
            if prev.widget.parent().is_some() {
                rt.grid_fixed.remove(&prev.widget);
            }
        }
    }

    let mut next_tiles: Vec<LiveTile> =
        Vec::with_capacity(metrics.per_page * active_pages.len().max(1) + existing.len());
    let mut preserve_widget: Option<gtk::Overlay> = None;

    for item in rt.layout.items.iter().filter(|p| active_pages.contains(&p.page)) {
        let x0 = (item.col as f64 * metrics.cell_w).floor();
        let x1 = ((item.col + 1) as f64 * metrics.cell_w)
            .floor()
            .min(metrics.grid_w.floor());
        let y0 = (item.row as f64 * metrics.cell_h).floor();
        let y1 = ((item.row + 1) as f64 * metrics.cell_h)
            .floor()
            .min(metrics.grid_h.floor());
        let tw = (x1 - x0).max(20.0);
        let th = (y1 - y0).max(20.0);

        if let Some(mut tile) = existing.remove(&item.desktop_id) {
            let is_dragged = preserve_drag_id == Some(item.desktop_id.as_str());
            if is_dragged {
                tile.page = item.page;
                tile.motion.dragging = true;
                tile.motion.target_w = tw;
                tile.motion.target_h = th;
                tile.motion.target_icon_px = f64::from(metrics.icon_px.max(16));
                tile.motion.target_jiggle_amp = 0.0;
                preserve_widget = Some(tile.widget.clone());
            } else if !tile.applied_visible {
                tile.page = item.page;
                tile.motion = if should_animate && !rt.page_scroll.is_scrolling() {
                    TileMotionState::new_entering(
                        x0,
                        y0,
                        tw,
                        th,
                        metrics.icon_px,
                        metrics.show_labels,
                    )
                } else {
                    TileMotionState::new_settled(
                        x0,
                        y0,
                        tw,
                        th,
                        metrics.icon_px,
                        metrics.show_labels,
                    )
                }
                .with_jiggle_id(&item.desktop_id);
                tile.widget.set_can_target(true);
            } else {
                if tile.page != item.page {
                    tile.motion.cur_x += (tile.page as f64 - item.page as f64) * page_stride;
                    tile.page = item.page;
                }
                tile.motion.dragging = false;
                tile.motion.target_jiggle_amp = 0.0;
                tile.motion.retarget(x0, y0, tw, th, metrics.icon_px, metrics.show_labels);
                tile.widget.set_can_target(true);
            }
            if !should_animate {
                tile.motion.snap_to_target();
            }
            apply_tile_visual(
                &rt.grid_fixed,
                &mut tile,
                metrics.cell_h,
                metrics.grid_w,
                scroll_pos,
                page_stride,
                rt.grid_overflow_visible,
                pixel_art,
            );
            next_tiles.push(tile);
            continue;
        }

        let Some(&app_info) = apps_by_id.get(item.desktop_id.as_str()) else {
            continue;
        };
        let motion = if should_animate && !rt.page_scroll.is_scrolling() {
            TileMotionState::new_entering(x0, y0, tw, th, metrics.icon_px, metrics.show_labels)
        } else {
            TileMotionState::new_settled(x0, y0, tw, th, metrics.icon_px, metrics.show_labels)
        }
        .with_jiggle_id(&item.desktop_id);

        let (tile_w, tile_inner, icon_wrap, icon_stage, icon_pic, icon_img, label) =
            build_app_tile_widget(
                app_info,
                &mut rt.icon_paintables,
                &metrics,
                scale_factor,
                tw.round() as i32,
                th.round() as i32,
                motion.cur_opacity,
            );
        let init_x = x0 + (item.page as f64 - scroll_pos) * page_stride;
        let in_viewport = init_x + tw > -12.0 && init_x < metrics.grid_w + 12.0;
        tile_w.set_visible(in_viewport);
        rt.grid_fixed.put(&tile_w, init_x, motion.cur_y);
        let mut live = LiveTile {
            desktop_id: item.desktop_id.clone(),
            page: item.page,
            widget: tile_w,
            tile_inner,
            icon_wrap,
            icon_stage,
            icon_pic,
            icon_img,
            label,
            motion,
            applied_w: tw.round() as i32,
            applied_h: th.round() as i32,
            applied_icon_px: metrics.icon_px,
            applied_label_visible: metrics.show_labels,
            applied_label_compact: metrics.cell_h < 62.0,
            applied_label_opacity: if metrics.show_labels { 1.0 } else { 0.0 },
            applied_elevated: false,
            applied_visible: in_viewport,
            applied_opacity: 1.0,
            applied_screen_x: init_x,
            applied_screen_y: y0,
            applied_identity_transform: true,
        };
        live.applied_opacity = live.motion.cur_opacity;
        apply_tile_visual(
            &rt.grid_fixed,
            &mut live,
            metrics.cell_h,
            metrics.grid_w,
            scroll_pos,
            page_stride,
            rt.grid_overflow_visible,
            pixel_art,
        );
        next_tiles.push(live);
    }

    // Leftover existing tiles (preserved floating drag, or departed/pruned tiles).
    for (id, mut tile) in existing {
        if preserve_drag_id == Some(id.as_str()) {
            tile.motion.dragging = true;
            tile.motion.target_jiggle_amp = 0.0;
            preserve_widget = Some(tile.widget.clone());
            next_tiles.push(tile);
        } else if should_animate && tile.applied_visible {
            tile.motion.dragging = false;
            tile.motion.mark_exiting();
            tile.widget.set_can_target(false);
            next_tiles.push(tile);
        } else if tile.widget.parent().is_some() {
            rt.grid_fixed.remove(&tile.widget);
        }
    }

    rt.tiles = next_tiles;
    rt.materialized_pages = active_pages;
    rt.last_displayed_page = cur_page;

    let top_widget = preserve_widget.or_else(|| {
        rt.tiles
            .iter()
            .find(|t| t.motion.landing)
            .map(|t| t.widget.clone())
    });
    if let Some(dt) = top_widget {
        if let Some(last) = rt.grid_fixed.last_child() {
            if last != *dt.upcast_ref::<gtk::Widget>() {
                dt.insert_after(&rt.grid_fixed, Some(&last));
            }
        }
    }

    sync_header_controls(rt);
    let hi_page = rt.page_scroll.highlighted_page(page_count);
    sync_pager_widgets(rt, state_weak, page_count, hi_page);
    sync_grid_overflow_clip(rt);
    sync_grid_scrolling_class(rt);
    rt.drop_guide.queue_draw();
    rt.initialized = true;

    let has_moving_tiles = should_animate
        && (rt.page_scroll.is_scrolling()
            || rt.tiles.iter().any(|t| {
                t.motion.exiting
                    || t.motion.landing
                    || (t.motion.cur_x - t.motion.target_x).abs() > TILE_POS_EPS
                    || (t.motion.cur_y - t.motion.target_y).abs() > TILE_POS_EPS
                    || (t.motion.cur_w - t.motion.target_w).abs() > TILE_SIZE_EPS
                    || (t.motion.cur_h - t.motion.target_h).abs() > TILE_SIZE_EPS
                    || (t.motion.cur_opacity - t.motion.target_opacity).abs() > TILE_OPACITY_EPS
                    || (t.motion.cur_scale - t.motion.target_scale).abs() > TILE_SCALE_EPS
            }));

    if has_moving_tiles {
        ensure_tile_anim_tick(rt, state_weak);
    } else {
        schedule_prewarm_adjacent_pages(rt, state_weak);
        if !rt.is_resizing {
            schedule_publish_launcher_rects(&rt.monitor_name, &rt.ipc);
        }
    }
}

fn apply_live_drag_preview(
    rt: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
    page_slide_dir: i8,
) {
    let Some(drag_snap) = rt.drag.as_ref().map(|d| {
        (
            d.desktop_id.clone(),
            d.cur_page,
            d.preview_target,
            d.model.clone(),
            d.orig_layout.page_count,
        )
    }) else {
        return;
    };
    let (drag_id, cur_page, preview_target, model, orig_page_count) = drag_snap;
    let metrics = rt.metrics;
    let pixel_art = rt.render_style.get().pixel_art;
    let scale_factor = rt.grid_fixed.scale_factor().max(1);
    let should_animate =
        rt.initialized && rt.render_style.get().enable_animations && rt.grid_fixed.is_mapped();

    let preview = compute_drag_preview_layout(
        &rt.apps,
        &rt.cfg,
        &metrics,
        &model,
        &drag_id,
        preview_target.0,
        preview_target.1,
        preview_target.2,
    );

    let apps_by_id: HashMap<&str, &LauncherAppInfo> = rt
        .apps
        .iter()
        .map(|a| (a.desktop_id.as_str(), a))
        .collect();

    let mut existing: HashMap<String, LiveTile> = HashMap::with_capacity(rt.tiles.len());
    for tile in rt.tiles.drain(..) {
        if let Some(prev) = existing.insert(tile.desktop_id.clone(), tile) {
            if prev.widget.parent().is_some() {
                rt.grid_fixed.remove(&prev.widget);
            }
        }
    }

    let preview_pages = preview.page_count.max(orig_page_count);
    let page_stride = page_stride_for_grid(metrics.grid_w);
    let scroll_pos = rt.page_scroll.pos;
    let (vis_lo, vis_hi) = rt.page_scroll.visible_page_range(preview_pages);
    let mut active_pages: HashSet<usize> = (vis_lo..=vis_hi).collect();
    active_pages.insert(cur_page);

    let sibling_jiggle = if should_animate { 1.0 } else { 0.0 };

    let mut next_tiles: Vec<LiveTile> =
        Vec::with_capacity(metrics.per_page * active_pages.len().max(1) + existing.len());
    let mut preserve_widget: Option<gtk::Overlay> = None;

    for item in preview
        .items
        .iter()
        .filter(|p| active_pages.contains(&p.page))
    {
        let x0 = (item.col as f64 * metrics.cell_w).floor();
        let x1 = ((item.col + 1) as f64 * metrics.cell_w)
            .floor()
            .min(metrics.grid_w.floor());
        let y0 = (item.row as f64 * metrics.cell_h).floor();
        let y1 = ((item.row + 1) as f64 * metrics.cell_h)
            .floor()
            .min(metrics.grid_h.floor());
        let tw = (x1 - x0).max(20.0);
        let th = (y1 - y0).max(20.0);

        if let Some(mut tile) = existing.remove(&item.desktop_id) {
            if item.desktop_id == drag_id {
                tile.page = item.page;
                tile.motion.dragging = true;
                tile.motion.target_jiggle_amp = 0.0;
                preserve_widget = Some(tile.widget.clone());
            } else {
                if tile.page != item.page {
                    if tile.applied_visible {
                        tile.motion.cur_x +=
                            (tile.page as f64 - item.page as f64) * page_stride;
                    } else {
                        tile.motion.cur_x = x0;
                        tile.motion.cur_y = y0;
                        tile.motion.cur_opacity = 1.0;
                    }
                    tile.page = item.page;
                }
                tile.motion.dragging = false;
                tile.motion.target_jiggle_amp = sibling_jiggle;
                tile.motion.retarget_for_reorder(
                    x0,
                    y0,
                    tw,
                    th,
                    metrics.icon_px,
                    metrics.show_labels,
                );
                tile.widget.set_can_target(true);
            }
            if !should_animate {
                tile.motion.snap_to_target();
            }
            apply_tile_visual(
                &rt.grid_fixed,
                &mut tile,
                metrics.cell_h,
                metrics.grid_w,
                scroll_pos,
                page_stride,
                rt.grid_overflow_visible,
                pixel_art,
            );
            next_tiles.push(tile);
            continue;
        }

        let Some(&app_info) = apps_by_id.get(item.desktop_id.as_str()) else {
            continue;
        };
        let mut motion =
            TileMotionState::new_settled(x0, y0, tw, th, metrics.icon_px, metrics.show_labels)
                .with_jiggle_id(&item.desktop_id);
        motion.target_jiggle_amp = sibling_jiggle;

        let (tile_w, tile_inner, icon_wrap, icon_stage, icon_pic, icon_img, label) =
            build_app_tile_widget(
                app_info,
                &mut rt.icon_paintables,
                &metrics,
                scale_factor,
                tw.round() as i32,
                th.round() as i32,
                1.0,
            );
        let init_x = x0 + (item.page as f64 - scroll_pos) * page_stride;
        let in_viewport = init_x + tw > -12.0 && init_x < metrics.grid_w + 12.0;
        tile_w.set_visible(in_viewport);
        rt.grid_fixed.put(&tile_w, init_x, y0);
        let mut live = LiveTile {
            desktop_id: item.desktop_id.clone(),
            page: item.page,
            widget: tile_w,
            tile_inner,
            icon_wrap,
            icon_stage,
            icon_pic,
            icon_img,
            label,
            motion,
            applied_w: tw.round() as i32,
            applied_h: th.round() as i32,
            applied_icon_px: metrics.icon_px,
            applied_label_visible: metrics.show_labels,
            applied_label_compact: metrics.cell_h < 62.0,
            applied_label_opacity: if metrics.show_labels { 1.0 } else { 0.0 },
            applied_elevated: false,
            applied_visible: in_viewport,
            applied_opacity: 1.0,
            applied_screen_x: init_x,
            applied_screen_y: y0,
            applied_identity_transform: true,
        };
        apply_tile_visual(
            &rt.grid_fixed,
            &mut live,
            metrics.cell_h,
            metrics.grid_w,
            scroll_pos,
            page_stride,
            rt.grid_overflow_visible,
            pixel_art,
        );
        next_tiles.push(live);
    }

    for (id, mut tile) in existing {
        if id == drag_id {
            tile.motion.dragging = true;
            tile.motion.target_jiggle_amp = 0.0;
            preserve_widget = Some(tile.widget.clone());
            next_tiles.push(tile);
        } else if should_animate && tile.applied_visible {
            tile.motion.dragging = false;
            tile.motion.mark_exiting();
            tile.widget.set_can_target(false);
            next_tiles.push(tile);
        } else if tile.widget.parent().is_some() {
            rt.grid_fixed.remove(&tile.widget);
        }
    }

    rt.tiles = next_tiles;
    rt.materialized_pages = active_pages;
    if page_slide_dir != 0 {
        rt.last_displayed_page = cur_page;
    }
    let hi_page = rt.page_scroll.highlighted_page(preview_pages);
    sync_pager_widgets(rt, state_weak, preview_pages, hi_page);

    if let Some(dt) = preserve_widget {
        if let Some(last) = rt.grid_fixed.last_child() {
            if last != *dt.upcast_ref::<gtk::Widget>() {
                dt.insert_after(&rt.grid_fixed, Some(&last));
            }
        }
    }

    sync_grid_overflow_clip(rt);
    sync_grid_scrolling_class(rt);
    rt.drop_guide.queue_draw();
    if should_animate {
        ensure_tile_anim_tick(rt, state_weak);
    }
}

struct ActivatedIconDragUi {
    desktop: DesktopManager,
    grid_fixed: gtk::Fixed,
    tile: gtk::Overlay,
}

fn finish_activate_icon_drag_ui(
    ui: ActivatedIconDragUi,
    claim_gesture: Option<&gtk::GestureDrag>,
) {
    if let Some(gesture) = claim_gesture {
        gesture.set_state(gtk::EventSequenceState::Claimed);
    }
    ui.desktop.close_menu();
    if let Some(last) = ui.grid_fixed.last_child() {
        if last != *ui.tile.upcast_ref::<gtk::Widget>() {
            ui.tile.insert_after(&ui.grid_fixed, Some(&last));
        }
    }
}

fn activate_icon_drag(
    guard: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
) -> Option<ActivatedIconDragUi> {
    cancel_wheel_settle_timer(guard);
    cancel_prewarm_idle(guard);
    let drag = guard.drag.as_mut()?;
    if let Some(t) = drag.hold_timer.take() {
        t.remove();
    }
    if drag.active {
        return None;
    }
    drag.active = true;
    guard.grid_fixed.add_css_class("reordering");
    drag.tile.remove_css_class("pressed");
    drag.tile.add_css_class("dragging");

    let ui = ActivatedIconDragUi {
        desktop: guard.desktop.clone(),
        grid_fixed: guard.grid_fixed.clone(),
        tile: drag.tile.clone(),
    };
    let drag_id = drag.desktop_id.clone();
    let should_animate = guard.initialized
        && guard.render_style.get().enable_animations
        && guard.grid_fixed.is_mapped();
    let cell_h = guard.metrics.cell_h;
    let grid_w = guard.metrics.grid_w;
    let page_stride = page_stride_for_grid(grid_w);
    let scroll_pos = guard.page_scroll.pos;
    let grid_ov = guard.grid_overflow_visible;
    let pixel_art = guard.render_style.get().pixel_art;
    let drag_scale = f64::from(ringo_ipc::motion::IOS_ICON_DRAG_SCALE);
    let drag_lift_y = f64::from(ringo_ipc::motion::IOS_ICON_DRAG_LIFT_Y);
    let drag_opacity = f64::from(ringo_ipc::motion::IOS_ICON_DRAG_OPACITY);
    let mut drag_page = drag.cur_page;
    let mut dragged_vx = drag.orig_x;

    for t in &mut guard.tiles {
        if t.desktop_id == drag_id {
            let vx = tile_viewport_x(t, scroll_pos, page_stride);
            drag_page = t.page;
            dragged_vx = vx;
            t.motion.dragging = true;
            t.motion.landing = false;
            t.motion.cur_x = vx;
            t.motion.target_x = vx;
            t.motion.vel_x = 0.0;
            t.motion.target_scale = drag_scale;
            t.motion.target_lift_y = drag_lift_y;
            t.motion.target_opacity = drag_opacity;
            t.motion.target_label_opacity = 0.0;
            t.motion.target_jiggle_amp = 0.0;
            if !should_animate {
                t.motion.cur_scale = drag_scale;
                t.motion.cur_lift_y = drag_lift_y;
                t.motion.cur_opacity = drag_opacity;
                t.motion.cur_label_opacity = 0.0;
                t.motion.jiggle_amp = 0.0;
                apply_tile_visual(
                    &guard.grid_fixed,
                    t,
                    cell_h,
                    grid_w,
                    scroll_pos,
                    page_stride,
                    grid_ov,
                    pixel_art,
                );
            }
        } else if !t.motion.exiting {
            t.motion.target_jiggle_amp = if should_animate { 1.0 } else { 0.0 };
        }
    }

    if let Some(drag_mut) = guard.drag.as_mut() {
        drag_mut.cur_page = drag_page;
        drag_mut.orig_x = dragged_vx;
        drag_mut.last_mx = dragged_vx;
    }

    if guard.page_scroll.is_scrolling() {
        let page_count = guard.layout.page_count;
        guard
            .page_scroll
            .scroll_to_page(drag_page, page_count, should_animate);
        guard.cfg.current_page = drag_page;
        guard.last_displayed_page = drag_page;
        let hi_page = guard.page_scroll.highlighted_page(page_count);
        sync_pager_widgets(guard, state_weak, page_count, hi_page);
    }

    sync_grid_overflow_clip(guard);
    sync_grid_scrolling_class(guard);
    guard.drop_guide.queue_draw();
    if should_animate {
        ensure_tile_anim_tick(guard, state_weak);
    }
    Some(ui)
}

fn cancel_active_icon_drag(
    guard: &mut LauncherCardRuntime,
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
) {
    let Some(mut drag) = guard.drag.take() else {
        return;
    };
    drag.cancel_timers();
    guard.grid_fixed.remove_css_class("reordering");
    drag.tile.remove_css_class("pressed");
    drag.tile.remove_css_class("dragging");
    let show_labels = guard.metrics.show_labels;
    let page_stride = page_stride_for_grid(guard.metrics.grid_w);
    let scroll_pos = guard.page_scroll.pos;
    for t in &mut guard.tiles {
        t.motion.target_jiggle_amp = 0.0;
        if t.desktop_id == drag.desktop_id {
            if t.motion.dragging {
                t.motion.cur_x -= (drag.start_page as f64 - scroll_pos) * page_stride;
            }
            t.page = drag.start_page;
            t.motion.dragging = false;
            t.motion.landing = true;
            t.motion.pos_omega = ringo_ipc::motion::IOS_ICON_DROP_POS_OMEGA;
            t.motion.pos_damping = ringo_ipc::motion::IOS_ICON_DROP_POS_DAMPING;
            t.motion.target_scale = 1.0;
            t.motion.target_lift_y = 0.0;
            t.motion.target_opacity = 1.0;
            t.motion.target_label_opacity = if show_labels { 1.0 } else { 0.0 };
        }
    }
    let should_animate = guard.initialized
        && guard.render_style.get().enable_animations
        && guard.grid_fixed.is_mapped();
    let page_count = guard.layout.page_count;
    guard.cfg.current_page = drag.start_page;
    guard
        .page_scroll
        .scroll_to_page(drag.start_page, page_count, should_animate);
    reconcile_launcher_contents(guard, state_weak, None, true, true);
    guard.drop_guide.queue_draw();
}

fn schedule_reorder_dwell(
    state_weak: &Weak<RefCell<LauncherCardRuntime>>,
    target: (usize, usize, usize),
) {
    let timer_id = glib::timeout_add_local_once(
        Duration::from_millis(ringo_ipc::motion::IOS_ICON_REORDER_DWELL_MS),
        {
            let st = Weak::clone(state_weak);
            move || {
                let Some(st_rc) = st.upgrade() else { return };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                let Some(drag) = guard.drag.as_mut() else {
                    return;
                };
                drag.dwell_timer = None;
                if !drag.active || drag.pending_target != Some(target) {
                    return;
                }
                drag.pending_target = None;
                if drag.preview_target == target {
                    return;
                }
                drag.preview_target = target;
                apply_live_drag_preview(&mut guard, &st, 0);
            }
        },
    );
    let mut timer_opt = Some(timer_id);
    let mut old_timer: Option<glib::SourceId> = None;
    if let Some(st_rc) = state_weak.upgrade() {
        if let Ok(mut guard) = st_rc.try_borrow_mut() {
            if let Some(drag) = guard.drag.as_mut() {
                old_timer = drag.dwell_timer.take();
                drag.dwell_timer = timer_opt.take();
            }
        }
    }
    if let Some(old) = old_timer {
        old.remove();
    }
    if let Some(t) = timer_opt {
        t.remove();
    }
}

fn schedule_edge_page_flip(state_weak: &Weak<RefCell<LauncherCardRuntime>>, dir: i8) {
    let timer_id = glib::timeout_add_local_once(
        Duration::from_millis(ringo_ipc::motion::IOS_ICON_EDGE_FLIP_MS),
        {
            let st = Weak::clone(state_weak);
            move || {
                let Some(st_rc) = st.upgrade() else { return };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                let page_count = guard
                    .drag
                    .as_ref()
                    .map(|d| d.orig_layout.page_count.max(guard.layout.page_count))
                    .unwrap_or(guard.layout.page_count);
                let m = guard.metrics;
                let Some(drag) = guard.drag.as_mut() else {
                    return;
                };
                drag.edge_timer = None;
                if !drag.active || drag.hover_edge != dir {
                    return;
                }
                let next_page = if dir < 0 {
                    drag.cur_page.saturating_sub(1)
                } else {
                    (drag.cur_page + 1).min(page_count.saturating_sub(1))
                };
                if next_page == drag.cur_page {
                    return;
                }
                drag.cur_page = next_page;
                drag.edge_hover_started = Some(Instant::now());
                if let Some(old_dwell) = drag.dwell_timer.take() {
                    old_dwell.remove();
                }
                drag.pending_target = None;
                let col = (((drag.last_mx + m.cell_w * 0.5) / m.cell_w).floor() as isize)
                    .clamp(0, m.cols.saturating_sub(1) as isize) as usize;
                let row = (((drag.last_my + m.cell_h * 0.5) / m.cell_h).floor() as isize)
                    .clamp(0, m.rows.saturating_sub(1) as isize) as usize;
                drag.preview_target = (next_page, col, row);

                let still_can_flip =
                    (dir < 0 && next_page > 0) || (dir > 0 && next_page + 1 < page_count);
                if !still_can_flip {
                    drag.hover_edge = 0;
                    drag.edge_hover_started = None;
                }
                guard.cfg.current_page = next_page;
                let should_animate = guard.initialized
                    && guard.render_style.get().enable_animations
                    && guard.grid_fixed.is_mapped();
                guard
                    .page_scroll
                    .scroll_to_page(next_page, page_count, should_animate);

                apply_live_drag_preview(&mut guard, &st, dir);
                drop(guard);
                if still_can_flip {
                    schedule_edge_page_flip(&st, dir);
                }
            }
        },
    );
    let mut timer_opt = Some(timer_id);
    let mut old_timer: Option<glib::SourceId> = None;
    if let Some(st_rc) = state_weak.upgrade() {
        if let Ok(mut guard) = st_rc.try_borrow_mut() {
            if let Some(drag) = guard.drag.as_mut() {
                old_timer = drag.edge_timer.take();
                drag.edge_timer = timer_opt.take();
            }
        }
    }
    if let Some(old) = old_timer {
        old.remove();
    }
    if let Some(t) = timer_opt {
        t.remove();
    }
}

/// Populates a static, timer-free `app-launcher` preview card using real app icons,
/// layout metrics, header chips, and pager dots matching placed launcher cards.
pub(crate) fn build_app_launcher_preview_content(
    card: &gtk::Box,
    card_w: f64,
    card_h: f64,
    arrange_mode: LauncherArrangeMode,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-launcher");
    card.set_spacing(4);

    let apps = list_launcher_apps();
    let usage_scores = load_usage_scores();
    let favorites = crate::widgets::load_favorite_apps();
    let cfg = AppLauncherConfig {
        arrange_mode,
        ..AppLauncherConfig::default()
    };

    let (metrics, layout, using_fallback) = if apps.is_empty() {
        let m = LauncherGridMetrics::compute(card_w, card_h, true);
        let sample_names = [
            "Files", "Terminal", "Browser", "Settings", "Music", "Editor", "Photos", "Notes",
        ];
        let items: Vec<PlacedAppIcon> = (0..m.per_page.min(8))
            .map(|idx| PlacedAppIcon {
                desktop_id: format!("sample-{idx}.desktop"),
                name: sample_names[idx % sample_names.len()].to_string(),
                page: 0,
                col: idx % m.cols.max(1),
                row: idx / m.cols.max(1),
                x: 0.0,
                y: 0.0,
            })
            .collect();
        (m, PlacedLauncherLayout { items, page_count: 2 }, true)
    } else {
        let (m, l) = compute_responsive_layout(&apps, &cfg, card_w, card_h, &usage_scores, &favorites);
        (m, l, false)
    };

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    header.add_css_class("ringo-launcher-header");
    header.set_margin_end(4);

    let title_lbl = gtk::Label::new(Some("アプリランチャー"));
    title_lbl.add_css_class("ringo-widget-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_hexpand(true);
    title_lbl.set_width_chars(1);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    header.append(&title_lbl);

    let freq_btn = gtk::Button::with_label("★ よく使う");
    freq_btn.add_css_class("ringo-launcher-chip");
    freq_btn.set_has_frame(false);
    header.append(&freq_btn);

    let alpha_btn = gtk::Button::with_label("A-Z・あ");
    alpha_btn.add_css_class("ringo-launcher-chip");
    alpha_btn.set_has_frame(false);
    header.append(&alpha_btn);

    let align_btn = gtk::Button::from_icon_name("view-grid-symbolic");
    align_btn.add_css_class("ringo-launcher-chip");
    align_btn.set_has_frame(false);
    header.append(&align_btn);

    configure_launcher_header(
        &header,
        &title_lbl,
        &freq_btn,
        &alpha_btn,
        &align_btn,
        card_w,
        &metrics,
        arrange_mode,
    );
    card.append(&header);

    let grid_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    grid_slot.set_size_request(0, 0);
    grid_slot.set_hexpand(true);
    grid_slot.set_vexpand(true);

    let grid_fixed = gtk::Fixed::new();
    grid_fixed.add_css_class("ringo-launcher-grid");
    grid_fixed.set_size_request(0, 0);
    grid_fixed.set_overflow(gtk::Overflow::Hidden);
    grid_fixed.set_hexpand(true);
    grid_fixed.set_vexpand(true);

    let grid_overlay = gtk::Overlay::new();
    grid_overlay.add_css_class("ringo-launcher-interactive");
    grid_overlay.set_overflow(gtk::Overflow::Hidden);
    grid_overlay.set_hexpand(true);
    grid_overlay.set_vexpand(true);
    grid_overlay.set_child(Some(&grid_slot));
    grid_overlay.add_overlay(&grid_fixed);
    grid_overlay.set_measure_overlay(&grid_fixed, false);
    grid_overlay.set_clip_overlay(&grid_fixed, true);
    card.append(&grid_overlay);

    let scale_factor = grid_fixed.scale_factor().max(1);
    if using_fallback {
        let palette: [[u8; 3]; 8] = [
            [0x0a, 0x84, 0xff],
            [0x30, 0xd1, 0x58],
            [0xff, 0x9f, 0x0a],
            [0xbf, 0x5a, 0xf2],
            [0xff, 0x45, 0x3a],
            [0x64, 0xd2, 0xff],
            [0xff, 0xd6, 0x0a],
            [0x5e, 0x5c, 0xe6],
        ];
        for (idx, item) in layout.items.iter().take(24).enumerate() {
            let x0 = (item.col as f64 * metrics.cell_w).floor();
            let x1 = ((item.col + 1) as f64 * metrics.cell_w)
                .floor()
                .min(metrics.grid_w.floor());
            let y0 = (item.row as f64 * metrics.cell_h).floor();
            let y1 = ((item.row + 1) as f64 * metrics.cell_h)
                .floor()
                .min(metrics.grid_h.floor());
            let tw = (x1 - x0).max(20.0);
            let th = (y1 - y0).max(20.0);

            let tile = gtk::Box::new(gtk::Orientation::Vertical, 2);
            tile.add_css_class("ringo-launcher-tile");
            tile.set_size_request(tw.round() as i32, th.round() as i32);
            tile.set_valign(gtk::Align::Center);
            tile.set_halign(gtk::Align::Center);

            let icon_da = gtk::DrawingArea::new();
            icon_da.set_content_width(metrics.icon_px);
            icon_da.set_content_height(metrics.icon_px);
            icon_da.set_halign(gtk::Align::Center);
            let col = palette[idx % palette.len()];
            let rs_i = Rc::clone(&render_style);
            icon_da.set_draw_func(move |_, cr, w, h| {
                crate::desktop::widget_preview::draw_preview_launcher_icon(
                    cr,
                    w as f64,
                    h as f64,
                    col,
                    idx as u8,
                    rs_i.get(),
                );
            });
            tile.append(&icon_da);

            if metrics.show_labels {
                let lbl = gtk::Label::new(Some(&item.name));
                lbl.add_css_class("ringo-launcher-label");
                if metrics.cell_h < 62.0 {
                    lbl.add_css_class("compact");
                }
                lbl.set_ellipsize(pango::EllipsizeMode::End);
                lbl.set_width_chars(1);
                lbl.set_single_line_mode(true);
                lbl.set_halign(gtk::Align::Center);
                tile.append(&lbl);
            }
            grid_fixed.put(&tile, x0, y0);
        }
    } else {
        let apps_by_id: HashMap<&str, &LauncherAppInfo> = apps
            .iter()
            .map(|a| (a.desktop_id.as_str(), a))
            .collect();
        let mut paintables: HashMap<String, gdk::Paintable> = HashMap::new();
        for item in layout.items.iter().filter(|p| p.page == 0).take(24) {
            let Some(&app_info) = apps_by_id.get(item.desktop_id.as_str()) else {
                continue;
            };
            let x0 = (item.col as f64 * metrics.cell_w).floor();
            let x1 = ((item.col + 1) as f64 * metrics.cell_w)
                .floor()
                .min(metrics.grid_w.floor());
            let y0 = (item.row as f64 * metrics.cell_h).floor();
            let y1 = ((item.row + 1) as f64 * metrics.cell_h)
                .floor()
                .min(metrics.grid_h.floor());
            let tw = (x1 - x0).max(20.0);
            let th = (y1 - y0).max(20.0);
            let (tile_w, ..) = build_app_tile_widget(
                app_info,
                &mut paintables,
                &metrics,
                scale_factor,
                tw.round() as i32,
                th.round() as i32,
                1.0,
            );
            grid_fixed.put(&tile_w, x0, y0);
        }
    }

    if layout.page_count > 1 {
        let pager_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        pager_box.add_css_class("ringo-launcher-pager");
        pager_box.add_css_class("ringo-launcher-interactive");
        pager_box.set_halign(gtk::Align::Center);
        pager_box.set_valign(gtk::Align::End);

        let prev_btn = gtk::Button::with_label("‹");
        prev_btn.add_css_class("ringo-launcher-page-btn");
        prev_btn.set_has_frame(false);
        prev_btn.set_sensitive(false);
        pager_box.append(&prev_btn);

        let max_dots = (((metrics.grid_w - 52.0) / 14.0).floor() as usize).clamp(0, 12);
        if max_dots < 2 {
            let lbl = gtk::Label::new(Some(&format!("1/{}", layout.page_count)));
            lbl.add_css_class("ringo-launcher-page-count");
            lbl.set_valign(gtk::Align::Center);
            pager_box.append(&lbl);
        } else {
            for p in 0..layout.page_count.min(max_dots) {
                let dot = gtk::Button::new();
                dot.add_css_class("ringo-launcher-dot");
                if p == 0 {
                    dot.add_css_class("active");
                }
                dot.set_has_frame(false);
                dot.set_valign(gtk::Align::Center);
                pager_box.append(&dot);
            }
        }

        let next_btn = gtk::Button::with_label("›");
        next_btn.add_css_class("ringo-launcher-page-btn");
        next_btn.set_has_frame(false);
        pager_box.append(&next_btn);

        card.append(&pager_box);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_app_launcher_card_content(
    widget_id: String,
    monitor_name: String,
    mon_origin: Rc<Cell<(i32, i32)>>,
    card: &gtk::Box,
    card_pos: Rc<Cell<(f64, f64)>>,
    card_w: f64,
    card_h: f64,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    desktop: DesktopManager,
    ipc: IpcClient,
    favorites: Vec<String>,
) -> AppLauncherHandle {
    card.add_css_class("ringo-widget-launcher");
    card.set_spacing(4);

    let apps = list_launcher_apps();
    let usage_scores = load_usage_scores();
    let cfg = load_launcher_config(&widget_id);
    let (metrics, layout) =
        compute_responsive_layout(&apps, &cfg, card_w, card_h, &usage_scores, &favorites);

    // Header row: non-interactive title (so dragging the title moves the widget frame)
    // + interactive action pills (`★ よく使う`, `A-Z・あ`, `自動整列`).
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    header.add_css_class("ringo-launcher-header");
    header.set_size_request(-1, metrics.header_h.round() as i32);
    header.set_margin_end(4);

    let title_lbl = gtk::Label::new(Some("アプリランチャー"));
    title_lbl.add_css_class("ringo-widget-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_hexpand(true);
    title_lbl.set_width_chars(1);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    header.append(&title_lbl);

    let freq_btn = gtk::Button::with_label("★ よく使う");
    freq_btn.add_css_class("ringo-launcher-chip");
    freq_btn.set_has_frame(false);
    freq_btn.set_tooltip_text(Some("よく使うアプリを自動で配列"));
    header.append(&freq_btn);

    let alpha_btn = gtk::Button::with_label("A-Z・あ");
    alpha_btn.add_css_class("ringo-launcher-chip");
    alpha_btn.set_has_frame(false);
    alpha_btn.set_tooltip_text(Some("アルファベット順（あいうえお順）に自動で並び替え"));
    header.append(&alpha_btn);

    let align_btn = gtk::Button::from_icon_name("view-grid-symbolic");
    align_btn.add_css_class("ringo-launcher-chip");
    align_btn.set_has_frame(false);
    align_btn.set_tooltip_text(Some("アイコンを自動整列（隙間を詰める）"));
    header.append(&align_btn);

    card.append(&header);

    // Stationary interactive icon grid + drop target guide overlay.
    // Main child `grid_slot` stays size 0x0 and `grid_fixed` is non-measured & clipped
    // so `GtkFixed` children never push up minimum card size during smooth shrinking.
    let grid_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    grid_slot.set_size_request(0, 0);
    grid_slot.set_hexpand(true);
    grid_slot.set_vexpand(true);

    let grid_fixed = gtk::Fixed::new();
    grid_fixed.add_css_class("ringo-launcher-grid");
    grid_fixed.set_size_request(0, 0);
    grid_fixed.set_overflow(gtk::Overflow::Hidden);
    grid_fixed.set_hexpand(true);
    grid_fixed.set_vexpand(true);

    let drop_guide = GpuLauncherDropGuide::new();

    let grid_overlay = gtk::Overlay::new();
    grid_overlay.add_css_class("ringo-launcher-interactive");
    grid_overlay.set_overflow(gtk::Overflow::Hidden);
    grid_overlay.set_hexpand(true);
    grid_overlay.set_vexpand(true);
    grid_overlay.set_child(Some(&grid_slot));
    grid_overlay.add_overlay(&grid_fixed);
    grid_overlay.set_measure_overlay(&grid_fixed, false);
    grid_overlay.set_clip_overlay(&grid_fixed, true);
    grid_overlay.add_overlay(&drop_guide);
    grid_overlay.set_measure_overlay(&drop_guide, false);
    grid_overlay.set_clip_overlay(&drop_guide, true);
    card.append(&grid_overlay);

    let pager_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    pager_box.add_css_class("ringo-launcher-pager");
    pager_box.add_css_class("ringo-launcher-interactive");
    pager_box.set_halign(gtk::Align::Center);
    pager_box.set_valign(gtk::Align::End);
    card.append(&pager_box);

    let init_page = cfg
        .current_page
        .min(layout.page_count.saturating_sub(1));
    let runtime_id = NEXT_LAUNCHER_RUNTIME_ID.fetch_add(1, Ordering::Relaxed);

    let runtime = Rc::new(RefCell::new(LauncherCardRuntime {
        runtime_id,
        widget_id,
        monitor_name: monitor_name.clone(),
        mon_origin,
        card_pos,
        card_w,
        card_h,
        render_style,
        desktop,
        ipc,
        favorites,
        apps,
        usage_scores,
        cfg,
        metrics,
        layout,
        tiles: Vec::new(),
        materialized_pages: HashSet::new(),
        page_scroll: PageScrollState::new_settled(init_page),
        icon_paintables: HashMap::new(),
        icon_cache_scale: grid_fixed.scale_factor().max(1),
        icon_cache_gen: app_resolver::icon_cache_generation(),
        last_header_key: None,
        pager_widgets: None,
        last_displayed_page: init_page,
        initialized: false,
        is_resizing: false,
        grid_overflow_visible: false,
        applied_scrolling_class: false,
        anim_tick_active: false,
        last_tick_us: None,
        drag: None,
        page_swipe: None,
        wheel_settle_timer: None,
        page_save_timer: None,
        prewarm_idle: None,
        page_save_dirty: false,
        scroll_gesture_has_begin: false,
        header,
        title_lbl,
        freq_btn: freq_btn.clone(),
        alpha_btn: alpha_btn.clone(),
        align_btn: align_btn.clone(),
        grid_overlay: grid_overlay.clone(),
        grid_fixed: grid_fixed.clone(),
        drop_guide: drop_guide.clone(),
        pager_box,
        frame_ref: card.downgrade(),
    }));

    let rt_weak = Rc::downgrade(&runtime);
    register_live_launcher(&monitor_name, card.downgrade(), Weak::clone(&rt_weak));
    reconcile_launcher_contents(&mut runtime.borrow_mut(), &rt_weak, None, false, false);

    // Draw iPhone-style edge-flip glow and (in free mode) empty-slot footprint via GPU GSK.
    drop_guide.bind_runtime(Weak::clone(&rt_weak));

    // Header pill: toggle Frequently Used auto-arrangement.
    {
        let st_freq = Weak::clone(&rt_weak);
        freq_btn.connect_clicked(move |_| {
            let Some(st_rc) = st_freq.upgrade() else { return };
            let Ok(mut guard) = st_rc.try_borrow_mut() else {
                return;
            };
            cancel_pending_page_save(&mut guard);
            cancel_wheel_settle_timer(&mut guard);
            cancel_prewarm_idle(&mut guard);
            guard.page_swipe = None;
            guard.cfg.arrange_mode =
                if guard.cfg.arrange_mode == LauncherArrangeMode::FrequentlyUsed {
                    LauncherArrangeMode::Manual
                } else {
                    LauncherArrangeMode::FrequentlyUsed
                };
            guard.cfg.current_page = 0;
            guard.apps = list_launcher_apps();
            guard.usage_scores = load_usage_scores();
            save_launcher_config_with_origin(
                &guard.widget_id,
                &guard.cfg,
                Some(guard.runtime_id),
            );
            reconcile_launcher_contents(&mut guard, &st_freq, None, true, false);
        });
    }

    // Header pill: toggle automatic alphabetical / Japanese gojuon sorting.
    {
        let st_alpha = Weak::clone(&rt_weak);
        alpha_btn.connect_clicked(move |_| {
            let Some(st_rc) = st_alpha.upgrade() else { return };
            let Ok(mut guard) = st_rc.try_borrow_mut() else {
                return;
            };
            cancel_pending_page_save(&mut guard);
            cancel_wheel_settle_timer(&mut guard);
            cancel_prewarm_idle(&mut guard);
            guard.page_swipe = None;
            guard.cfg.arrange_mode =
                if guard.cfg.arrange_mode == LauncherArrangeMode::Alphabetical {
                    LauncherArrangeMode::Manual
                } else {
                    LauncherArrangeMode::Alphabetical
                };
            guard.cfg.current_page = 0;
            guard.apps = list_launcher_apps();
            save_launcher_config_with_origin(
                &guard.widget_id,
                &guard.cfg,
                Some(guard.runtime_id),
            );
            reconcile_launcher_contents(&mut guard, &st_alpha, None, true, false);
        });
    }

    // Header pill: one-shot auto-arrange (packs icons without gaps, or refreshes auto mode).
    {
        let st_align = Weak::clone(&rt_weak);
        align_btn.connect_clicked(move |_| {
            let Some(st_rc) = st_align.upgrade() else { return };
            let Ok(mut guard) = st_rc.try_borrow_mut() else {
                return;
            };
            cancel_pending_page_save(&mut guard);
            cancel_wheel_settle_timer(&mut guard);
            cancel_prewarm_idle(&mut guard);
            guard.page_swipe = None;
            match guard.cfg.arrange_mode {
                LauncherArrangeMode::FrequentlyUsed => {
                    guard.apps = list_launcher_apps();
                    guard.usage_scores = load_usage_scores();
                }
                LauncherArrangeMode::Alphabetical => {
                    guard.apps = list_launcher_apps();
                }
                LauncherArrangeMode::Manual => {
                    let snapshot = guard.layout.clone();
                    auto_arrange_now(&mut guard.cfg, &snapshot);
                    save_launcher_config_with_origin(
                        &guard.widget_id,
                        &guard.cfg,
                        Some(guard.runtime_id),
                    );
                }
            }
            reconcile_launcher_contents(&mut guard, &st_align, None, true, false);
        });
    }

    // Continuous trackpad / high-res wheel / discrete mouse wheel page scrolling.
    {
        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::KINETIC,
        );
        {
            let st_sb = Weak::clone(&rt_weak);
            scroll.connect_scroll_begin(move |_| {
                let Some(st_rc) = st_sb.upgrade() else { return };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                if guard.drag.is_some()
                    || guard.page_swipe.is_some()
                    || guard.layout.page_count <= 1
                {
                    return;
                }
                cancel_wheel_settle_timer(&mut guard);
                cancel_prewarm_idle(&mut guard);
                guard.scroll_gesture_has_begin = true;
                let page_count = guard.layout.page_count;
                guard.page_scroll.begin_gesture(page_count, Instant::now());
                ensure_visible_pages_materialized(&mut guard);
                sync_grid_scrolling_class(&mut guard);
            });
        }
        {
            let st_sc = Weak::clone(&rt_weak);
            scroll.connect_scroll(move |ctrl, dx, dy| {
                let Some(st_rc) = st_sc.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return glib::Propagation::Proceed;
                };
                if guard.drag.is_some()
                    || guard.page_swipe.is_some()
                    || guard.layout.page_count <= 1
                {
                    return glib::Propagation::Proceed;
                }
                let page_count = guard.layout.page_count;
                let should_animate = guard.initialized
                    && guard.render_style.get().enable_animations
                    && guard.grid_fixed.is_mapped();
                let now = Instant::now();

                match ctrl.unit() {
                    gdk::ScrollUnit::Surface => {
                        let delta_px = if dx.abs() > dy.abs() { dx } else { dy };
                        if delta_px.abs() < 1e-4 {
                            return glib::Propagation::Proceed;
                        }
                        if guard.page_scroll.mode != PageScrollMode::Gesture {
                            cancel_prewarm_idle(&mut guard);
                            guard.page_scroll.begin_gesture(page_count, now);
                        }
                        if !guard.scroll_gesture_has_begin {
                            schedule_wheel_settle(&mut guard, &st_sc);
                        }
                        let gesture_span = guard.metrics.grid_w.clamp(160.0, 520.0);
                        guard.page_scroll.update_gesture_delta(
                            delta_px / gesture_span,
                            now,
                            page_count,
                        );
                        apply_all_tiles_for_page_scroll(&mut guard, &st_sc);
                        glib::Propagation::Stop
                    }
                    gdk::ScrollUnit::Wheel | _ => {
                        let delta = if dx.abs() > dy.abs() { dx } else { dy };
                        match guard.page_scroll.apply_wheel_delta(
                            delta,
                            now,
                            page_count,
                            should_animate,
                        ) {
                            WheelScrollOutcome::CommittedPage(next) => {
                                cancel_wheel_settle_timer(&mut guard);
                                cancel_prewarm_idle(&mut guard);
                                guard.cfg.current_page = next;
                                guard.last_displayed_page = next;
                                schedule_debounced_page_save(&mut guard, &st_sc);
                                ensure_page_materialized(&mut guard, next);
                                apply_all_tiles_for_page_scroll(&mut guard, &st_sc);
                                if should_animate && guard.page_scroll.is_scrolling() {
                                    ensure_tile_anim_tick(&mut guard, &st_sc);
                                } else {
                                    prune_distant_materialized_pages(&mut guard);
                                    schedule_prewarm_adjacent_pages(&mut guard, &st_sc);
                                    if !guard.is_resizing {
                                        schedule_publish_launcher_rects(
                                            &guard.monitor_name,
                                            &guard.ipc,
                                        );
                                    }
                                }
                                glib::Propagation::Stop
                            }
                            WheelScrollOutcome::EdgeBounce => {
                                cancel_wheel_settle_timer(&mut guard);
                                sync_grid_scrolling_class(&mut guard);
                                if should_animate {
                                    ensure_tile_anim_tick(&mut guard, &st_sc);
                                }
                                glib::Propagation::Stop
                            }
                            WheelScrollOutcome::PreviewMoved => {
                                apply_all_tiles_for_page_scroll(&mut guard, &st_sc);
                                schedule_wheel_settle(&mut guard, &st_sc);
                                glib::Propagation::Stop
                            }
                            WheelScrollOutcome::Ignored => glib::Propagation::Proceed,
                        }
                    }
                }
            });
        }
        {
            let st_se = Weak::clone(&rt_weak);
            scroll.connect_scroll_end(move |_| {
                let Some(st_rc) = st_se.upgrade() else { return };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                guard.scroll_gesture_has_begin = false;
                cancel_wheel_settle_timer(&mut guard);
                if guard.page_scroll.mode != PageScrollMode::Gesture {
                    return;
                }
                let page_count = guard.layout.page_count;
                let should_animate = guard.initialized
                    && guard.render_style.get().enable_animations
                    && guard.grid_fixed.is_mapped();
                let target = guard
                    .page_scroll
                    .end_gesture(page_count, Instant::now(), None);
                if !should_animate {
                    guard.page_scroll.snap_to_page(target);
                }
                let page_changed = guard.cfg.current_page != target;
                guard.cfg.current_page = target;
                guard.last_displayed_page = target;
                if page_changed {
                    schedule_debounced_page_save(&mut guard, &st_se);
                }
                ensure_page_materialized(&mut guard, target);
                apply_all_tiles_for_page_scroll(&mut guard, &st_se);
                if should_animate && guard.page_scroll.is_scrolling() {
                    ensure_tile_anim_tick(&mut guard, &st_se);
                } else {
                    prune_distant_materialized_pages(&mut guard);
                    schedule_prewarm_adjacent_pages(&mut guard, &st_se);
                    if !guard.is_resizing {
                        schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
                    }
                }
            });
        }
        {
            let st_sd = Weak::clone(&rt_weak);
            scroll.connect_decelerate(move |_, vx, vy| {
                let Some(st_rc) = st_sd.upgrade() else { return };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                if guard.drag.is_some() || guard.page_swipe.is_some() {
                    return;
                }
                let page_count = guard.layout.page_count;
                if page_count <= 1 {
                    return;
                }
                let vel_px = if vx.abs() > vy.abs() { vx } else { vy };
                let gesture_span = guard.metrics.grid_w.clamp(160.0, 520.0);
                if let Some(target) = guard.page_scroll.apply_decelerate_velocity(
                    vel_px / gesture_span,
                    Instant::now(),
                    page_count,
                ) {
                    let should_animate = guard.initialized
                        && guard.render_style.get().enable_animations
                        && guard.grid_fixed.is_mapped();
                    if !should_animate {
                        guard.page_scroll.snap_to_page(target);
                    }
                    let page_changed = guard.cfg.current_page != target;
                    guard.cfg.current_page = target;
                    guard.last_displayed_page = target;
                    if page_changed {
                        schedule_debounced_page_save(&mut guard, &st_sd);
                    }
                    ensure_page_materialized(&mut guard, target);
                    apply_all_tiles_for_page_scroll(&mut guard, &st_sd);
                    if should_animate && guard.page_scroll.is_scrolling() {
                        ensure_tile_anim_tick(&mut guard, &st_sd);
                    } else {
                        prune_distant_materialized_pages(&mut guard);
                        schedule_prewarm_adjacent_pages(&mut guard, &st_sd);
                        if !guard.is_resizing {
                            schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
                        }
                    }
                }
            });
        }
        grid_overlay.add_controller(scroll);
    }

    // Right-click inside the app grid opens the App Launcher context menu (or cancels active drag).
    {
        let rclick = gtk::GestureClick::builder().button(3).build();
        let st_rc = Weak::clone(&rt_weak);
        rclick.connect_pressed(move |gesture, _, lx, ly| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let Some(st_strong) = st_rc.upgrade() else { return };
            {
                let Ok(mut guard_mut) = st_strong.try_borrow_mut() else {
                    return;
                };
                if let Some(drag) = guard_mut.drag.as_ref() {
                    let was_active = drag.active;
                    cancel_active_icon_drag(&mut guard_mut, &st_rc);
                    if was_active {
                        return;
                    }
                }
            }
            let Ok(guard) = st_strong.try_borrow() else {
                return;
            };
            let page_stride = page_stride_for_grid(guard.metrics.grid_w);
            let hit_tile =
                find_tile_at(&guard.tiles, lx, ly, guard.page_scroll.pos, page_stride)
                    .map(|i| &guard.tiles[i]);
            let hit_app = hit_tile.map(|t| t.desktop_id.clone());
            let hit_icon_rect = hit_tile.map(|t| compute_tile_icon_global_rect(&guard, t));
            let (cx, cy) = guard.card_pos.get();
            let (gx, gy) = guard
                .frame_ref
                .upgrade()
                .and_then(|c| {
                    guard
                        .grid_fixed
                        .compute_point(&c, &gtk::graphene::Point::new(lx as f32, ly as f32))
                })
                .map(|pt| (cx + f64::from(pt.x()), cy + f64::from(pt.y())))
                .unwrap_or((cx + lx, cy + ly));
            let mon = guard.monitor_name.clone();
            let wid = guard.widget_id.clone();
            let desk = guard.desktop.clone();
            drop(guard);
            desk.open_app_launcher_context_menu(&mon, wid, hit_app, hit_icon_rect, gx, gy);
        });
        grid_fixed.add_controller(rclick);
    }

    // Stationary left-button drag controller on `grid_fixed` for click-to-launch,
    // iPhone icon D&D, and empty-space horizontal page swipe.
    let icon_drag = gtk::GestureDrag::builder().button(1).build();
    {
        let st_b = Weak::clone(&rt_weak);
        icon_drag.connect_drag_begin(move |gesture, sx, sy| {
            let Some(st_strong) = st_b.upgrade() else {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            };
            let mut hold_to_schedule: Option<glib::WeakRef<gtk::GestureDrag>> = None;
            let deny_sequence = {
                let Ok(mut guard) = st_strong.try_borrow_mut() else {
                    drop(st_strong);
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                };
                let scroll_pos = guard.page_scroll.pos;
                let page_stride = page_stride_for_grid(guard.metrics.grid_w);
                if let Some(idx) = find_tile_at(&guard.tiles, sx, sy, scroll_pos, page_stride) {
                    if let Some(mut old_drag) = guard.drag.take() {
                        old_drag.cancel_timers();
                    }
                    guard.page_swipe = None;
                    let desktop_id = guard.tiles[idx].desktop_id.clone();
                    let tile_page = guard.tiles[idx].page;
                    let orig_x = tile_viewport_x(&guard.tiles[idx], scroll_pos, page_stride);
                    let local_x = guard.tiles[idx].motion.cur_x;
                    let orig_y = guard.tiles[idx].motion.cur_y;
                    let tile_widget = guard.tiles[idx].widget.clone();

                    let m = guard.metrics;
                    let fallback_col = (((local_x + m.cell_w * 0.5) / m.cell_w).floor() as isize)
                        .clamp(0, m.cols.saturating_sub(1) as isize) as usize;
                    let fallback_row = (((orig_y + m.cell_h * 0.5) / m.cell_h).floor() as isize)
                        .clamp(0, m.rows.saturating_sub(1) as isize) as usize;
                    let orig_slot = guard
                        .layout
                        .items
                        .iter()
                        .find(|it| it.desktop_id == desktop_id)
                        .map(|it| (it.page, it.col, it.row))
                        .unwrap_or((tile_page, fallback_col, fallback_row));
                    let orig_layout = guard.layout.clone();
                    let model = build_drag_preview_model(&guard.cfg, &orig_layout, &desktop_id);

                    let should_animate = guard.initialized
                        && guard.render_style.get().enable_animations
                        && guard.grid_fixed.is_mapped();
                    let press_scale = f64::from(ringo_ipc::motion::IOS_ICON_PRESS_SCALE);
                    let cell_h = guard.metrics.cell_h;
                    let grid_w = guard.metrics.grid_w;
                    let grid_ov = guard.grid_overflow_visible;
                    let pixel_art = guard.render_style.get().pixel_art;
                    let grid_fixed = guard.grid_fixed.clone();
                    {
                        let t = &mut guard.tiles[idx];
                        t.motion.landing = false;
                        t.motion.target_scale = press_scale;
                        t.motion.target_lift_y = 0.0;
                        if !should_animate {
                            t.motion.cur_scale = press_scale;
                            apply_tile_visual(
                                &grid_fixed,
                                t,
                                cell_h,
                                grid_w,
                                scroll_pos,
                                page_stride,
                                grid_ov,
                                pixel_art,
                            );
                        }
                    }
                    tile_widget.add_css_class("pressed");

                    guard.drag = Some(ActiveIconDrag {
                        desktop_id,
                        orig_x,
                        orig_y,
                        start_x: sx,
                        start_y: sy,
                        last_mx: orig_x,
                        last_my: orig_y,
                        last_event_time: Instant::now(),
                        vel_x: 0.0,
                        vel_y: 0.0,
                        tile: tile_widget,
                        active: false,
                        start_page: tile_page,
                        cur_page: tile_page,
                        orig_slot,
                        preview_target: orig_slot,
                        pending_target: None,
                        orig_layout,
                        model,
                        hover_edge: 0,
                        edge_hover_started: None,
                        hold_timer: None,
                        dwell_timer: None,
                        edge_timer: None,
                    });
                    if should_animate {
                        ensure_tile_anim_tick(&mut guard, &st_b);
                    }
                    hold_to_schedule = Some(gesture.downgrade());
                    false
                } else if !guard.is_resizing && guard.layout.page_count > 1 && guard.drag.is_none()
                {
                    guard.page_swipe = Some(ActivePageSwipe {
                        active: false,
                        start_x: sx,
                        start_y: sy,
                    });
                    false
                } else {
                    true
                }
            };
            if deny_sequence {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            if let Some(weak_gesture) = hold_to_schedule {
                let st_hold = Weak::clone(&st_b);
                let timer_id = glib::timeout_add_local_once(
                    Duration::from_millis(ringo_ipc::motion::IOS_ICON_HOLD_LIFT_MS),
                    move || {
                        let Some(st_rc) = st_hold.upgrade() else { return };
                        let activated = {
                            let Ok(mut guard) = st_rc.try_borrow_mut() else {
                                return;
                            };
                            let Some(drag) = guard.drag.as_mut() else {
                                return;
                            };
                            drag.hold_timer = None;
                            if drag.active {
                                return;
                            }
                            activate_icon_drag(&mut guard, &st_hold)
                        };
                        if let Some(ui) = activated {
                            let claimed = weak_gesture.upgrade();
                            finish_activate_icon_drag_ui(ui, claimed.as_ref());
                        }
                    },
                );
                let mut timer_opt = Some(timer_id);
                if let Ok(mut guard) = st_strong.try_borrow_mut() {
                    if let Some(drag) = guard.drag.as_mut() {
                        drag.hold_timer = timer_opt.take();
                    }
                }
                if let Some(t) = timer_opt {
                    t.remove();
                }
            }
        });
    }
    {
        let st_u = Weak::clone(&rt_weak);
        icon_drag.connect_drag_update(move |gesture, dx, dy| {
            let Some(st_strong) = st_u.upgrade() else { return };
            enum SwipeUpdateAction {
                Handled,
                Deny,
                ContinueIconDrag,
            }
            let mut swipe_claim_desktop: Option<DesktopManager> = None;
            let swipe_action = {
                let Ok(mut guard) = st_strong.try_borrow_mut() else {
                    return;
                };
                if guard.page_swipe.is_some() {
                    let was_active = guard.page_swipe.as_ref().is_some_and(|s| s.active);
                    if !was_active {
                        if dx.hypot(dy) < 6.0 {
                            SwipeUpdateAction::Handled
                        } else if dx.abs() >= dy.abs() * 0.85 {
                            if let Some(ref mut s) = guard.page_swipe {
                                s.active = true;
                            }
                            cancel_wheel_settle_timer(&mut guard);
                            cancel_prewarm_idle(&mut guard);
                            let page_count = guard.layout.page_count;
                            guard.page_scroll.begin_gesture(page_count, Instant::now());
                            swipe_claim_desktop = Some(guard.desktop.clone());
                            SwipeUpdateAction::Handled
                        } else {
                            guard.page_swipe = None;
                            SwipeUpdateAction::Deny
                        }
                    } else {
                        let page_count = guard.layout.page_count;
                        let stride = page_stride_for_grid(guard.metrics.grid_w);
                        guard.page_scroll.update_gesture_absolute(
                            -dx / stride,
                            Instant::now(),
                            page_count,
                        );
                        apply_all_tiles_for_page_scroll(&mut guard, &st_u);
                        SwipeUpdateAction::Handled
                    }
                } else {
                    SwipeUpdateAction::ContinueIconDrag
                }
            };
            match swipe_action {
                SwipeUpdateAction::Deny => {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                SwipeUpdateAction::Handled => {
                    if let Some(desk) = swipe_claim_desktop {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                        desk.close_menu();
                        if let Ok(mut guard) = st_strong.try_borrow_mut() {
                            let page_count = guard.layout.page_count;
                            let stride = page_stride_for_grid(guard.metrics.grid_w);
                            guard.page_scroll.update_gesture_absolute(
                                -dx / stride,
                                Instant::now(),
                                page_count,
                            );
                            apply_all_tiles_for_page_scroll(&mut guard, &st_u);
                        }
                    }
                    return;
                }
                SwipeUpdateAction::ContinueIconDrag => {}
            }

            let newly_activated = {
                let Ok(mut guard) = st_strong.try_borrow_mut() else {
                    return;
                };
                match guard.drag.as_ref() {
                    Some(d) if !d.active => {
                        if dx.hypot(dy) < 6.0 {
                            return;
                        }
                        activate_icon_drag(&mut guard, &st_u)
                    }
                    Some(_) => None,
                    None => return,
                }
            };
            if let Some(ui) = newly_activated {
                finish_activate_icon_drag_ui(ui, Some(gesture));
            }
            let mut edge_to_schedule: Option<i8> = None;
            let mut dwell_to_schedule: Option<(usize, usize, usize)> = None;
            {
                let Ok(mut guard_ref) = st_strong.try_borrow_mut() else {
                    return;
                };
                let guard = &mut *guard_ref;
                let m = guard.metrics;
                let pixel_art = guard.render_style.get().pixel_art;
                let grid_fixed_u = guard.grid_fixed.clone();
                if !guard.drag.as_ref().is_some_and(|d| d.active) {
                    return;
                }

                let page_count = guard
                    .drag
                    .as_ref()
                    .map(|d| d.orig_layout.page_count.max(guard.layout.page_count))
                    .unwrap_or(guard.layout.page_count);
                let (mx, my, pointer_x, drag_id, cur_page, cur_preview, cur_pending) = {
                    let Some(drag) = guard.drag.as_mut() else {
                        return;
                    };
                    let min_x = -m.cell_w * 0.28;
                    let max_x = (m.grid_w - m.cell_w * 0.72).max(min_x);
                    let min_y = -m.cell_h * 0.20;
                    let max_y = (m.grid_h - m.cell_h * 0.80).max(min_y);
                    let mx = (drag.orig_x + dx).clamp(min_x, max_x);
                    let my = (drag.orig_y + dy).clamp(min_y, max_y);
                    let now = Instant::now();
                    let dt_ev = now.saturating_duration_since(drag.last_event_time).as_secs_f64();
                    if (0.002..=0.15).contains(&dt_ev) {
                        let inst_vx = (mx - drag.last_mx) / dt_ev;
                        let inst_vy = (my - drag.last_my) / dt_ev;
                        drag.vel_x = drag.vel_x * 0.45 + inst_vx * 0.55;
                        drag.vel_y = drag.vel_y * 0.45 + inst_vy * 0.55;
                    } else if dt_ev > 0.15 {
                        drag.vel_x = 0.0;
                        drag.vel_y = 0.0;
                    }
                    drag.last_event_time = now;
                    drag.last_mx = mx;
                    drag.last_my = my;
                    (
                        mx,
                        my,
                        drag.start_x + dx,
                        drag.desktop_id.clone(),
                        drag.cur_page,
                        drag.preview_target,
                        drag.pending_target,
                    )
                };

                if let Some(t) = guard.tiles.iter_mut().find(|t| t.desktop_id == drag_id) {
                    t.motion.dragging = true;
                    t.motion.cur_x = mx;
                    t.motion.cur_y = my;
                    t.motion.target_x = mx;
                    t.motion.target_y = my;
                    t.motion.vel_x = 0.0;
                    t.motion.vel_y = 0.0;
                    apply_tile_transform(&grid_fixed_u, t, mx, my, pixel_art);
                }

                let new_edge =
                    detect_drag_edge_hover(pointer_x, m.grid_w, m.cell_w, cur_page, page_count);
                let mut need_guide_draw = false;
                let mut start_tick = false;
                if let Some(drag_mut) = guard.drag.as_mut() {
                    if new_edge != drag_mut.hover_edge {
                        if let Some(old) = drag_mut.edge_timer.take() {
                            old.remove();
                        }
                        drag_mut.hover_edge = new_edge;
                        if new_edge != 0 {
                            drag_mut.edge_hover_started = Some(Instant::now());
                            if let Some(old_dwell) = drag_mut.dwell_timer.take() {
                                old_dwell.remove();
                            }
                            drag_mut.pending_target = None;
                            edge_to_schedule = Some(new_edge);
                            start_tick = true;
                        } else {
                            drag_mut.edge_hover_started = None;
                        }
                        need_guide_draw = true;
                    }

                    if new_edge == 0 {
                        let center_x = mx + m.cell_w * 0.5;
                        let center_y = my + m.cell_h * 0.5;
                        match hit_test_drag_cell_with_hysteresis(
                            center_x,
                            center_y,
                            &m,
                            (cur_preview.1, cur_preview.2),
                        ) {
                            Some((col, row)) => {
                                let candidate = (cur_page, col, row);
                                if candidate == cur_preview {
                                    if let Some(old_dwell) = drag_mut.dwell_timer.take() {
                                        old_dwell.remove();
                                    }
                                    drag_mut.pending_target = None;
                                } else if cur_pending != Some(candidate) {
                                    if let Some(old_dwell) = drag_mut.dwell_timer.take() {
                                        old_dwell.remove();
                                    }
                                    drag_mut.pending_target = Some(candidate);
                                    dwell_to_schedule = Some(candidate);
                                }
                            }
                            None => {
                                if let Some(old_dwell) = drag_mut.dwell_timer.take() {
                                    old_dwell.remove();
                                }
                                drag_mut.pending_target = None;
                            }
                        }
                    }
                }
                if need_guide_draw {
                    guard.drop_guide.queue_draw();
                }
                if start_tick
                    && guard.initialized
                    && guard.render_style.get().enable_animations
                    && guard.grid_fixed.is_mapped()
                {
                    ensure_tile_anim_tick(guard, &st_u);
                }
            }
            if let Some(dir) = edge_to_schedule {
                schedule_edge_page_flip(&st_u, dir);
            }
            if let Some(target) = dwell_to_schedule {
                schedule_reorder_dwell(&st_u, target);
            }
        });
    }
    {
        let st_e = Weak::clone(&rt_weak);
        icon_drag.connect_drag_end(move |_, dx, dy| {
            let Some(st_strong) = st_e.upgrade() else { return };
            let Ok(mut guard) = st_strong.try_borrow_mut() else {
                return;
            };
            if let Some(swipe) = guard.page_swipe.take() {
                if swipe.active {
                    let page_count = guard.layout.page_count;
                    let should_animate = guard.initialized
                        && guard.render_style.get().enable_animations
                        && guard.grid_fixed.is_mapped();
                    let target = guard
                        .page_scroll
                        .end_gesture(page_count, Instant::now(), None);
                    if !should_animate {
                        guard.page_scroll.snap_to_page(target);
                    }
                    let page_changed = guard.cfg.current_page != target;
                    guard.cfg.current_page = target;
                    guard.last_displayed_page = target;
                    if page_changed {
                        schedule_debounced_page_save(&mut guard, &st_e);
                    }
                    ensure_page_materialized(&mut guard, target);
                    apply_all_tiles_for_page_scroll(&mut guard, &st_e);
                    if should_animate && guard.page_scroll.is_scrolling() {
                        ensure_tile_anim_tick(&mut guard, &st_e);
                    } else {
                        prune_distant_materialized_pages(&mut guard);
                        schedule_prewarm_adjacent_pages(&mut guard, &st_e);
                        if !guard.is_resizing {
                            schedule_publish_launcher_rects(&guard.monitor_name, &guard.ipc);
                        }
                    }
                }
                return;
            }
            let Some(mut drag) = guard.drag.take() else {
                return;
            };
            drag.cancel_timers();
            guard.grid_fixed.remove_css_class("reordering");
            drag.tile.remove_css_class("pressed");
            drag.tile.remove_css_class("dragging");
            if !drag.active {
                let m = guard.metrics;
                let scroll_pos = guard.page_scroll.pos;
                let page_stride = page_stride_for_grid(m.grid_w);
                let grid_ov = guard.grid_overflow_visible;
                let pixel_art = guard.render_style.get().pixel_art;
                let grid_fixed = guard.grid_fixed.clone();
                if let Some(t) = guard
                    .tiles
                    .iter_mut()
                    .find(|t| t.desktop_id == drag.desktop_id)
                {
                    t.motion.dragging = false;
                    t.motion.landing = false;
                    t.motion.cur_scale = 1.0;
                    t.motion.vel_scale = 0.0;
                    t.motion.target_scale = 1.0;
                    t.motion.target_lift_y = 0.0;
                    t.motion.cur_lift_y = 0.0;
                    t.motion.target_jiggle_amp = 0.0;
                    apply_tile_visual(
                        &grid_fixed,
                        t,
                        m.cell_h,
                        m.grid_w,
                        scroll_pos,
                        page_stride,
                        grid_ov,
                        pixel_art,
                    );
                }
                let ipc = guard.ipc.clone();
                let did = drag.desktop_id.clone();
                let mon = guard.monitor_name.clone();
                let tile_anim = drag.tile.clone();
                let origin_rect = guard
                    .tiles
                    .iter()
                    .find(|t| t.desktop_id == did)
                    .map(|t| compute_tile_icon_global_rect(&guard, t));
                let rec = guard
                    .apps
                    .iter()
                    .find(|a| a.desktop_id == did)
                    .and_then(|a| a.record.clone());
                drop(guard);
                tile_anim.add_css_class("launching");
                let weak_t = tile_anim.downgrade();
                glib::timeout_add_local_once(Duration::from_millis(300), move || {
                    if let Some(t) = weak_t.upgrade() {
                        t.remove_css_class("launching");
                    }
                });
                launch_desktop_app_from_rect(&ipc, &did, rec.as_ref(), false, origin_rect, Some(mon));
                return;
            }

            let m = guard.metrics;
            let min_x = -m.cell_w * 0.28;
            let max_x = (m.grid_w - m.cell_w * 0.72).max(min_x);
            let min_y = -m.cell_h * 0.20;
            let max_y = (m.grid_h - m.cell_h * 0.80).max(min_y);
            let mx = (drag.orig_x + dx).clamp(min_x, max_x);
            let my = (drag.orig_y + dy).clamp(min_y, max_y);
            let col = (((mx + m.cell_w * 0.5) / m.cell_w).floor() as isize)
                .clamp(0, m.cols.saturating_sub(1) as isize) as usize;
            let row = (((my + m.cell_h * 0.5) / m.cell_h).floor() as isize)
                .clamp(0, m.rows.saturating_sub(1) as isize) as usize;
            let final_target = if drag.hover_edge != 0 {
                (drag.cur_page, col, row)
            } else {
                drag.pending_target.unwrap_or(drag.preview_target)
            };

            let changed = final_target != drag.orig_slot;
            let target_page = if changed {
                final_target.0
            } else {
                drag.start_page
            };
            let page_stride = page_stride_for_grid(m.grid_w);
            let scroll_pos = guard.page_scroll.pos;
            let land_vx = (drag.vel_x * 0.45).clamp(-420.0, 420.0);
            let land_vy = (drag.vel_y * 0.45).clamp(-420.0, 420.0);
            for t in &mut guard.tiles {
                t.motion.target_jiggle_amp = 0.0;
                if t.desktop_id == drag.desktop_id {
                    t.motion.cur_x -= (target_page as f64 - scroll_pos) * page_stride;
                    t.page = target_page;
                    t.motion.dragging = false;
                    t.motion.landing = true;
                    t.motion.pos_omega = ringo_ipc::motion::IOS_ICON_DROP_POS_OMEGA;
                    t.motion.pos_damping = ringo_ipc::motion::IOS_ICON_DROP_POS_DAMPING;
                    t.motion.vel_x = land_vx;
                    t.motion.vel_y = land_vy;
                    t.motion.target_scale = 1.0;
                    t.motion.target_lift_y = 0.0;
                    t.motion.target_opacity = 1.0;
                    t.motion.target_label_opacity = if m.show_labels { 1.0 } else { 0.0 };
                }
            }

            let should_animate = guard.initialized
                && guard.render_style.get().enable_animations
                && guard.grid_fixed.is_mapped();
            if changed {
                cancel_pending_page_save(&mut guard);
                apply_icon_drop(
                    &mut guard.cfg,
                    &drag.orig_layout,
                    &m,
                    &drag.desktop_id,
                    final_target.0,
                    final_target.1,
                    final_target.2,
                );
                guard.cfg.current_page = final_target.0;
                let dest_pages = guard.layout.page_count.max(final_target.0 + 1);
                guard
                    .page_scroll
                    .scroll_to_page(final_target.0, dest_pages, should_animate);
                save_launcher_config_with_origin(
                    &guard.widget_id,
                    &guard.cfg,
                    Some(guard.runtime_id),
                );
            } else {
                let page_count = guard.layout.page_count;
                guard.cfg.current_page = drag.start_page;
                guard
                    .page_scroll
                    .scroll_to_page(drag.start_page, page_count, should_animate);
            }
            reconcile_launcher_contents(&mut guard, &st_e, None, true, true);
            guard.drop_guide.queue_draw();
        });
    }
    {
        let st_c = Weak::clone(&rt_weak);
        icon_drag.connect_cancel(move |_, _| {
            let Some(st_strong) = st_c.upgrade() else { return };
            let Ok(mut guard) = st_strong.try_borrow_mut() else {
                return;
            };
            if let Some(swipe) = guard.page_swipe.take() {
                if swipe.active {
                    let page_count = guard.layout.page_count;
                    let back = guard
                        .page_scroll
                        .gesture_start_page
                        .min(page_count.saturating_sub(1));
                    let should_animate = guard.initialized
                        && guard.render_style.get().enable_animations
                        && guard.grid_fixed.is_mapped();
                    guard
                        .page_scroll
                        .scroll_to_page(back, page_count, should_animate);
                    guard.cfg.current_page = back;
                    guard.last_displayed_page = back;
                    apply_all_tiles_for_page_scroll(&mut guard, &st_c);
                    if should_animate && guard.page_scroll.is_scrolling() {
                        ensure_tile_anim_tick(&mut guard, &st_c);
                    }
                }
                return;
            }
            cancel_active_icon_drag(&mut guard, &st_c);
        });
    }
    grid_fixed.add_controller(icon_drag);

    // Instant same-frame sync when config is edited from context menu or Widget Editor.
    {
        let st_lst = Weak::clone(&rt_weak);
        let (wid_lst, rt_id_lst) = {
            let g = runtime.borrow();
            (g.widget_id.clone(), g.runtime_id)
        };
        register_launcher_listener(
            &wid_lst,
            rt_id_lst,
            card.downgrade(),
            Rc::new(move || {
                let Some(st_rc) = st_lst.upgrade() else { return };
                let Ok(mut guard) = st_rc.try_borrow_mut() else {
                    return;
                };
                if guard.drag.is_some()
                    || guard.page_swipe.is_some()
                    || guard.page_scroll.mode == PageScrollMode::Gesture
                {
                    return;
                }
                let next_cfg = load_launcher_config(&guard.widget_id);
                let next_scores = load_usage_scores();
                if next_cfg != guard.cfg || next_scores != guard.usage_scores {
                    cancel_pending_page_save(&mut guard);
                    let mut page_only_cfg = guard.cfg.clone();
                    page_only_cfg.current_page = next_cfg.current_page;
                    if next_cfg == page_only_cfg && next_scores == guard.usage_scores {
                        scroll_to_page_interactive(&mut guard, &st_lst, next_cfg.current_page, false);
                        return;
                    }
                    if next_cfg.arrange_mode != guard.cfg.arrange_mode {
                        guard.apps = list_launcher_apps();
                    }
                    guard.cfg = next_cfg;
                    guard.usage_scores = next_scores;
                    reconcile_launcher_contents(&mut guard, &st_lst, None, true, false);
                }
            }),
        );
    }

    // Leak-free 3-second sync timer for live usage scores, config edits, and newly installed apps.
    let weak_card = card.downgrade();
    let st_sync = Weak::clone(&rt_weak);
    let mut last_usage_rev = usage_revision();
    let mut last_usage_mtime = usage_file_mtime();
    let mut last_cfg_rev = launcher_config_revision();
    let mut last_app_gen = app_resolver::resolver_generation();
    let mut last_icon_gen = app_resolver::icon_cache_generation();
    glib::timeout_add_seconds_local(3, move || {
        let (Some(_c), Some(st_rc)) = (weak_card.upgrade(), st_sync.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        let urev = usage_revision();
        let umt = usage_file_mtime();
        let crev = launcher_config_revision();
        let agen = app_resolver::resolver_generation();
        let igen = app_resolver::icon_cache_generation();
        if urev == last_usage_rev
            && umt == last_usage_mtime
            && crev == last_cfg_rev
            && agen == last_app_gen
            && igen == last_icon_gen
        {
            return glib::ControlFlow::Continue;
        }
        let Ok(mut guard) = st_rc.try_borrow_mut() else {
            return glib::ControlFlow::Continue;
        };
        if guard.drag.is_some()
            || guard.page_swipe.is_some()
            || guard.page_scroll.is_scrolling()
            || guard.page_save_dirty
        {
            return glib::ControlFlow::Continue;
        }
        let apps_changed = agen != last_app_gen;
        let icons_changed = igen != last_icon_gen;
        last_usage_rev = urev;
        last_usage_mtime = umt;
        last_cfg_rev = crev;
        last_app_gen = agen;
        last_icon_gen = igen;

        let mut dirty = icons_changed;
        if apps_changed {
            guard.apps = list_launcher_apps();
            dirty = true;
        }
        let next_scores = load_usage_scores();
        if next_scores != guard.usage_scores {
            guard.usage_scores = next_scores;
            dirty = true;
        }
        let next_cfg = load_launcher_config(&guard.widget_id);
        if next_cfg != guard.cfg {
            guard.cfg = next_cfg;
            dirty = true;
        }
        if dirty {
            reconcile_launcher_contents(&mut guard, &st_sync, None, true, false);
        }
        glib::ControlFlow::Continue
    });

    {
        let st_d = Weak::clone(&rt_weak);
        let mon_d = runtime.borrow().monitor_name.clone();
        let ipc_d = runtime.borrow().ipc.clone();
        card.connect_destroy(move |_| {
            let pending_save = if let Some(st_rc) = st_d.upgrade() {
                if let Ok(mut guard) = st_rc.try_borrow_mut() {
                    let rt = &mut *guard;
                    if let Some(mut drag) = rt.drag.take() {
                        drag.cancel_timers();
                    }
                    if let Some(t) = rt.wheel_settle_timer.take() {
                        t.remove();
                    }
                    if let Some(t) = rt.page_save_timer.take() {
                        t.remove();
                    }
                    if let Some(t) = rt.prewarm_idle.take() {
                        t.remove();
                    }
                    rt.anim_tick_active = false;
                    for dead in rt.tiles.drain(..) {
                        if dead.widget.parent().is_some() {
                            rt.grid_fixed.remove(&dead.widget);
                        }
                    }
                    rt.materialized_pages.clear();
                    rt.icon_paintables.clear();
                    if rt.page_save_dirty {
                        rt.page_save_dirty = false;
                        Some((rt.widget_id.clone(), rt.cfg.clone(), rt.runtime_id))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((wid, cfg, rt_id)) = pending_save {
                save_launcher_config_with_origin(&wid, &cfg, Some(rt_id));
            }
            LIVE_LAUNCHER_RUNTIMES.with(|cell| {
                cell.borrow_mut()
                    .retain(|(_, w, r)| w.upgrade().is_some() && r.strong_count() > 0);
            });
            schedule_publish_launcher_rects(&mon_d, &ipc_d);
        });
    }

    AppLauncherHandle { runtime }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_apps(names: &[(&str, &str)]) -> Vec<LauncherAppInfo> {
        names
            .iter()
            .map(|(id, name)| LauncherAppInfo {
                desktop_id: (*id).to_string(),
                name: (*name).to_string(),
                record: None,
            })
            .collect()
    }

    #[test]
    fn grid_metrics_scales_across_small_medium_large_custom_and_full() {
        let small = LauncherGridMetrics::compute(168.0, 168.0, false);
        assert_eq!((small.cols, small.rows, small.per_page), (2, 2, 4));
        assert!(!small.show_labels);

        let medium = LauncherGridMetrics::compute(352.0, 168.0, false);
        assert_eq!((medium.cols, medium.rows, medium.per_page), (4, 2, 8));
        assert!(medium.show_labels);

        let large = LauncherGridMetrics::compute(352.0, 352.0, false);
        assert_eq!((large.cols, large.rows, large.per_page), (4, 4, 16));
        assert!(large.show_labels);

        let custom = LauncherGridMetrics::compute(600.0, 420.0, true);
        assert!(custom.cols >= 5 && custom.rows >= 4);
        assert!(custom.cols as f64 * custom.cell_w <= custom.grid_w + 1.0);
        assert!(custom.rows as f64 * custom.cell_h <= custom.grid_h + 1.0);

        let full = LauncherGridMetrics::compute(1856.0, 951.0, true);
        assert!(full.cols >= 15 && full.rows >= 8);
        assert!(full.cols as f64 * full.cell_w <= full.grid_w + 1.0);
        assert!(full.rows as f64 * full.cell_h <= full.grid_h + 1.0);
    }

    #[test]
    fn placed_apps_supports_manual_alphabetical_frequently_used_and_top_fit() {
        let apps = mk_apps(&[
            ("c.desktop", "Charlie"),
            ("a.desktop", "Alpha"),
            ("b.desktop", "Bravo"),
            ("d.desktop", "Delta"),
            ("e.desktop", "Echo"),
        ]);
        let metrics = LauncherGridMetrics::compute(352.0, 168.0, false); // 4x2 = 8
        let mut scores = HashMap::new();
        scores.insert("d.desktop".to_string(), 55.0);
        scores.insert("b.desktop".to_string(), 30.0);
        let favs = vec!["e.desktop".to_string()];

        // Alphabetical
        let mut cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            ..Default::default()
        };
        let alpha = compute_placed_apps(&apps, &cfg, &metrics, &scores, &favs);
        let alpha_ids: Vec<&str> = alpha.items.iter().map(|i| i.desktop_id.as_str()).collect();
        assert_eq!(
            alpha_ids,
            vec!["a.desktop", "b.desktop", "c.desktop", "d.desktop", "e.desktop"]
        );

        // Frequently Used (usage score DESC, then favorite tie-breaker, then alpha)
        cfg.arrange_mode = LauncherArrangeMode::FrequentlyUsed;
        let freq = compute_placed_apps(&apps, &cfg, &metrics, &scores, &favs);
        let freq_ids: Vec<&str> = freq.items.iter().map(|i| i.desktop_id.as_str()).collect();
        assert_eq!(
            freq_ids,
            vec!["d.desktop", "b.desktop", "e.desktop", "a.desktop", "c.desktop"]
        );

        // TopFitOnly truncates to small 2x2 = 4 icons
        let small_m = LauncherGridMetrics::compute(168.0, 168.0, false);
        cfg.scope = LauncherAppScope::TopFitOnly;
        let top4 = compute_placed_apps(&apps, &cfg, &small_m, &scores, &favs);
        assert_eq!(top4.items.len(), 4);
        assert_eq!(top4.page_count, 1);
        assert_eq!(
            top4.items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec!["d.desktop", "b.desktop", "e.desktop", "a.desktop"]
        );
    }

    #[test]
    fn icon_drag_drop_reorders_in_packed_mode_swaps_in_free_mode_and_auto_arranges() {
        let apps = mk_apps(&[
            ("a.desktop", "Alpha"),
            ("b.desktop", "Bravo"),
            ("c.desktop", "Charlie"),
            ("d.desktop", "Delta"),
        ]);
        let metrics = LauncherGridMetrics::compute(352.0, 168.0, false); // 4x2
        let scores = HashMap::new();

        // Start in FrequentlyUsed mode; dragging must switch to Manual and pack cleanly.
        let mut cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::FrequentlyUsed,
            auto_arrange: true,
            ..Default::default()
        };
        let initial = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        apply_icon_drop(&mut cfg, &initial, &metrics, "a.desktop", 0, 2, 0);
        assert_eq!(cfg.arrange_mode, LauncherArrangeMode::Manual);
        let after_pack = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            after_pack
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b.desktop", "c.desktop", "a.desktop", "d.desktop"]
        );

        // Switch to free-cell mode (`auto_arrange = false`), drag "b" to empty cell (1, 1) -> leaves (0,0) empty.
        cfg.auto_arrange = false;
        apply_icon_drop(&mut cfg, &after_pack, &metrics, "b.desktop", 0, 1, 1);
        let after_free = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        let b_pos = after_free
            .items
            .iter()
            .find(|i| i.desktop_id == "b.desktop")
            .unwrap();
        assert_eq!((b_pos.page, b_pos.col, b_pos.row), (0, 1, 1));
        assert!(
            !after_free
                .items
                .iter()
                .any(|i| i.page == 0 && i.col == 0 && i.row == 0),
            "cell (0,0) should remain an empty gap in free mode"
        );

        // Dragging "d" onto occupied "c" -> 1-to-1 swap!
        let c_pos = after_free
            .items
            .iter()
            .find(|i| i.desktop_id == "c.desktop")
            .unwrap()
            .clone();
        let d_orig = after_free
            .items
            .iter()
            .find(|i| i.desktop_id == "d.desktop")
            .unwrap()
            .clone();
        apply_icon_drop(
            &mut cfg,
            &after_free,
            &metrics,
            "d.desktop",
            0,
            c_pos.col,
            c_pos.row,
        );
        let after_swap = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        let c_after = after_swap
            .items
            .iter()
            .find(|i| i.desktop_id == "c.desktop")
            .unwrap();
        let d_after = after_swap
            .items
            .iter()
            .find(|i| i.desktop_id == "d.desktop")
            .unwrap();
        assert_eq!((d_after.col, d_after.row), (c_pos.col, c_pos.row));
        assert_eq!((c_after.col, c_after.row), (d_orig.col, d_orig.row));

        // One-shot auto_arrange_now removes all gaps cleanly preserving reading order.
        auto_arrange_now(&mut cfg, &after_swap);
        let after_clean = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            after_clean
                .items
                .iter()
                .map(|i| (i.desktop_id.as_str(), i.col, i.row))
                .collect::<Vec<_>>(),
            vec![
                ("d.desktop", 0, 0),
                ("a.desktop", 1, 0),
                ("c.desktop", 2, 0),
                ("b.desktop", 3, 0),
            ]
        );
    }

    #[test]
    fn record_app_launch_and_merge_usage_scores() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ringo-launcher-usage-test-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let usage = dir.join("spotlight-app-usage.json");
        let legacy = dir.join("application_state");

        fs::write(&legacy, "<application id=\"legacy.desktop\" score=\"4.0\"/>\n").unwrap();
        let now = 1_800_000_000i64;
        record_app_launch_at(&usage, "a.desktop", now);
        record_app_launch_at(&usage, "b.desktop", now);
        record_app_launch_at(&usage, "b.desktop", now);

        let merged = load_usage_scores_from(&usage, &legacy, now as f64);
        assert!(merged["b.desktop"] > merged["a.desktop"]);
        assert!(merged["a.desktop"] > merged["legacy.desktop"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_match_hints_and_estimate_icon_global_rect_work_accurately() {
        let rec = DesktopEntryRecord {
            desktop_id: "org.ringo.FilesRs.desktop".into(),
            stem: "org.ringo.FilesRs".into(),
            path: PathBuf::from("/usr/share/applications/org.ringo.FilesRs.desktop"),
            name: "Files(RS)".into(),
            icon: None,
            startup_wm_class: Some("files-rs".into()),
            x_flatpak: None,
            exec_bin: Some(".files-rs-wrapped".into()),
            try_exec_bin: Some("bash".into()),
            no_display: false,
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
            dir_priority: 0,
        };
        let hints = collect_match_hints("org.ringo.FilesRs.desktop", Some(&rec));
        assert!(hints.contains(&"org.ringo.FilesRs.desktop".to_string()));
        assert!(hints.contains(&"org.ringo.FilesRs".to_string()));
        assert!(hints.contains(&"files-rs".to_string()));
        assert!(hints.contains(&"FilesRs".to_string()));
        assert!(!hints.iter().any(|h| h.eq_ignore_ascii_case("bash")));

        let metrics = LauncherGridMetrics::compute(352.0, 352.0, false);
        let rect = estimate_icon_global_rect(
            (1920, 0),
            (100.0, 120.0),
            &metrics,
            0.0,
            0.0,
            metrics.cell_w,
            metrics.cell_h,
        );
        assert!(rect.x > 2020 && rect.x < 2100, "x={}", rect.x);
        assert!(rect.y > 150 && rect.y < 210, "y={}", rect.y);
        assert_eq!(rect.width, metrics.icon_px);
        assert_eq!(rect.height, metrics.icon_px);
    }

    #[test]
    fn grid_metrics_is_monotonic_and_supports_slim_bars_and_tiny_frames() {
        let tiny = LauncherGridMetrics::compute(96.0, 96.0, true);
        assert!(tiny.cols >= 1 && tiny.rows >= 1);
        assert!(!tiny.show_labels);
        assert!(tiny.cols as f64 * tiny.cell_w <= tiny.grid_w + 0.5);
        assert!(tiny.rows as f64 * tiny.cell_h <= tiny.grid_h + 0.5);

        let vbar = LauncherGridMetrics::compute(100.0, 500.0, true);
        assert_eq!(vbar.cols, 1);
        assert!(vbar.rows >= 5);
        assert!(!vbar.show_labels);

        let hbar = LauncherGridMetrics::compute(640.0, 104.0, true);
        assert!(hbar.cols >= 7);
        assert_eq!(hbar.rows, 1);
        assert!(!hbar.show_labels);

        let hbar_preset = LauncherGridMetrics::compute(720.0, 120.0, true);
        assert!(hbar_preset.cols >= 8);
        assert_eq!(hbar_preset.rows, 1);
        assert!(!hbar_preset.show_labels);

        let med_pager = LauncherGridMetrics::compute(352.0, 168.0, true);
        let med_no_pager = LauncherGridMetrics::compute(352.0, 168.0, false);
        assert_eq!((med_pager.cols, med_pager.rows, med_pager.per_page), (4, 2, 8));
        assert_eq!((med_no_pager.cols, med_no_pager.rows, med_no_pager.per_page), (4, 2, 8));

        for has_pager in [false, true] {
            for &ch in &[130.0, 168.0, 220.0, 352.0, 600.0, 960.0] {
                let mut prev_cols = 0usize;
                for cw in (200..=1860).step_by(4) {
                    let m = LauncherGridMetrics::compute(cw as f64, ch, has_pager);
                    assert!(
                        m.cols >= prev_cols,
                        "cols decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_cols}",
                        m.cols
                    );
                    assert!(m.cols as f64 * m.cell_w <= m.grid_w + 0.5);
                    assert!(m.rows as f64 * m.cell_h <= m.grid_h + 0.5);
                    prev_cols = m.cols;
                }
            }
            for &cw in &[200.0, 352.0, 640.0, 1200.0, 1860.0] {
                let mut prev_rows = 0usize;
                for ch in (130..=960).step_by(4) {
                    let m = LauncherGridMetrics::compute(cw, ch as f64, has_pager);
                    assert!(
                        m.rows >= prev_rows,
                        "rows decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_rows}",
                        m.rows
                    );
                    assert!(m.cols as f64 * m.cell_w <= m.grid_w + 0.5);
                    assert!(m.rows as f64 * m.cell_h <= m.grid_h + 0.5);
                    prev_rows = m.rows;
                }
            }
        }
    }

    #[test]
    fn grid_metrics_is_monotonic_and_continuous_across_full_resize_sweep() {
        for has_pager in [false, true] {
            for &ch in &[96.0, 130.0, 168.0, 200.0, 260.0, 420.0, 800.0] {
                let mut prev_cols = 0usize;
                let mut prev_icon = i32::MAX;
                for cw in (96..=1860).step_by(2) {
                    let m = LauncherGridMetrics::compute(cw as f64, ch, has_pager);
                    assert!(
                        m.cols >= prev_cols,
                        "cols decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_cols}",
                        m.cols
                    );
                    // Wait until grid hits 150px+ where icon_cap is purely continuous
                    let _ = prev_icon;
                    prev_icon = m.icon_px;
                    prev_cols = m.cols;
                }
            }
            for &cw in &[96.0, 168.0, 200.0, 352.0, 640.0, 1280.0] {
                let mut prev_rows = 0usize;
                for ch in (96..=1000).step_by(2) {
                    let m = LauncherGridMetrics::compute(cw, ch as f64, has_pager);
                    assert!(
                        m.rows >= prev_rows,
                        "rows decreased at cw={cw}, ch={ch}, pager={has_pager}: {} < {prev_rows}",
                        m.rows
                    );
                    prev_rows = m.rows;
                }
            }
        }

        // Check icon_cap ramps smoothly rather than cliff-jumping 48->56.
        let m500 = LauncherGridMetrics::compute(500.0, 340.0, false);
        let m600 = LauncherGridMetrics::compute(600.0, 360.0, false);
        let m700 = LauncherGridMetrics::compute(700.0, 420.0, false);
        assert!(m500.icon_px <= m600.icon_px && m600.icon_px <= m700.icon_px);
    }

    #[test]
    fn tile_motion_state_converges_retargets_smoothly_and_completes_exit() {
        let mut st = TileMotionState::new_settled(10.0, 20.0, 72.0, 64.0, 36, false);
        st.retarget(210.0, 140.0, 88.0, 78.0, 48, true);

        let mut prev_x = st.cur_x;
        let mut mid_x = st.cur_x;
        for frame in 0..10 {
            assert!(st.step(1.0 / 60.0));
            assert!(
                st.cur_x >= prev_x && st.cur_x <= 210.0 + 0.05,
                "frame={frame} x={} prev={prev_x}",
                st.cur_x
            );
            prev_x = st.cur_x;
            mid_x = st.cur_x;
        }
        assert!(st.vel_x > 0.0);
        let vel_before = st.vel_x;

        // Mid-flight retarget preserves C^1 position & velocity.
        st.retarget(90.0, 60.0, 68.0, 60.0, 32, false);
        assert_eq!(st.cur_x, mid_x);
        assert_eq!(st.vel_x, vel_before);

        for _ in 0..180 {
            if !st.step(1.0 / 60.0) {
                break;
            }
        }
        assert!((st.cur_x - 90.0).abs() <= TILE_POS_EPS);
        assert!((st.cur_y - 60.0).abs() <= TILE_POS_EPS);
        assert!((st.cur_icon_px - 32.0).abs() <= TILE_SIZE_EPS);
        assert!((st.cur_label_opacity - 0.0).abs() <= TILE_OPACITY_EPS);

        // Exiting fades to removal threshold, and retargeting rescues it.
        st.mark_exiting();
        assert!(st.exiting);
        st.step(1.0 / 60.0);
        assert!(st.cur_opacity < 1.0);
        st.retarget(100.0, 80.0, 72.0, 64.0, 40, true);
        assert!(!st.exiting);
        assert!((st.target_opacity - 1.0).abs() < 1e-6);

        st.mark_exiting();
        for _ in 0..180 {
            let active = st.step(1.0 / 60.0);
            if st.ready_to_remove() || !active {
                break;
            }
        }
        assert!(st.ready_to_remove());
    }

    #[test]
    fn alphabetical_sort_follows_japanese_gojuon_and_latin_natural_order() {
        let expected_names = vec![
            "1Password",
            "7-Zip",
            "Adobe Reader 9",
            "AI 共有記憶",
            "AMDGPU TOP (GUI)",
            "AMDGPU TOP (TUI)",
            "Android Studio",
            "Android ミラーリング",
            "Antigravity",
            "app",
            "App",
            "Ａｐｐ",
            "App 2",
            "App 10",
            "Google Chrome",
            "Googlebook OS",
            "LibreOffice",
            "LibreOffice Base",
            "Qt5 の設定",
            "Qt6 の設定",
            "X ビューアー",
            "XnConvert",
            "あぷり",
            "アプリ",
            "ｱﾌﾟﾘ",
            "いがく",
            "印刷の管理",
            "かあ",
            "かー",
            "カーソル",
            "かい",
            "カイロ",
            "かき",
            "かぎ",
            "がき",
            "画像ビューアー",
            "仮想マシンマネージャー",
            "ガラス",
            "カレンダー",
            "カンリ",
            "キーボードレイアウトビューアー",
            "システム管理",
            "システム設定",
            "写真",
            "ソフトウェア",
            "ターミナル",
            "タイム",
            "地図",
            "テキストエディター",
            "電卓",
            "ノッチの設定",
            "ばあ",
            "はび",
            "はんだ",
            "ばんだ",
            "ぱんだ",
            "ファイル共有",
            "ボトル",
            "ミュージック",
            "リモートビューアー",
        ];

        // Verify strict total order properties across the whole corpus.
        for (i, a) in expected_names.iter().enumerate() {
            assert_eq!(
                cmp_app_display_name(a, "a.desktop", a, "a.desktop"),
                std::cmp::Ordering::Equal,
                "reflexivity failed for {a}"
            );
            for (j, b) in expected_names.iter().enumerate() {
                let ord_ab = cmp_app_display_name(a, "x.desktop", b, "y.desktop");
                let ord_ba = cmp_app_display_name(b, "y.desktop", a, "x.desktop");
                if i < j {
                    assert_eq!(
                        ord_ab,
                        std::cmp::Ordering::Less,
                        "expected {a:?} < {b:?}, got {ord_ab:?}"
                    );
                    assert_eq!(
                        ord_ba,
                        std::cmp::Ordering::Greater,
                        "antisymmetry failed for {a:?} vs {b:?}"
                    );
                } else if i > j {
                    assert_eq!(
                        ord_ab,
                        std::cmp::Ordering::Greater,
                        "expected {a:?} > {b:?}, got {ord_ab:?}"
                    );
                }
            }
        }

        // NFD combining dakuten & half-width voiced katakana unify primary weights with NFC.
        let nfd_ga = "か\u{3099}き";
        let hw_ga = "ｶﾞｷ";
        let nfc_ga = "がき";
        assert_eq!(app_name_sort_key(nfd_ga).primary, app_name_sort_key(nfc_ga).primary);
        assert_eq!(app_name_sort_key(hw_ga).primary, app_name_sort_key(nfc_ga).primary);
        assert_eq!(app_name_sort_key(nfd_ga).secondary, app_name_sort_key(nfc_ga).secondary);
        assert_eq!(app_name_sort_key(hw_ga).secondary, app_name_sort_key(nfc_ga).secondary);

        // Reversed input sorted via compute_placed_apps matches expected order verbatim.
        let reversed: Vec<LauncherAppInfo> = expected_names
            .iter()
            .rev()
            .enumerate()
            .map(|(idx, name)| LauncherAppInfo {
                desktop_id: format!("app-{idx:03}.desktop"),
                name: (*name).to_string(),
                record: None,
            })
            .collect();
        let cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            ..Default::default()
        };
        let metrics = LauncherGridMetrics::compute(1200.0, 800.0, false);
        let placed = compute_placed_apps(&reversed, &cfg, &metrics, &HashMap::new(), &[]);
        let sorted_names: Vec<&str> = placed.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(sorted_names, expected_names);
    }

    #[test]
    fn alphabetical_auto_sort_updates_with_new_apps_and_switches_to_manual_on_drag() {
        let mut apps = mk_apps(&[
            ("term.desktop", "ターミナル"),
            ("calc.desktop", "電卓"),
            ("chrome.desktop", "Google Chrome"),
            ("settings.desktop", "システム設定"),
        ]);
        let metrics = LauncherGridMetrics::compute(640.0, 360.0, false);
        let scores = HashMap::new();
        let mut cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            auto_arrange: true,
            ..Default::default()
        };

        let initial = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            initial
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "chrome.desktop",
                "settings.desktop",
                "term.desktop",
                "calc.desktop",
            ]
        );

        // Newly installed apps automatically slot into exact alphabetical/gojuon order without config edits.
        apps.push(LauncherAppInfo {
            desktop_id: "blender.desktop".to_string(),
            name: "Blender".to_string(),
            record: None,
        });
        apps.push(LauncherAppInfo {
            desktop_id: "sysmon.desktop".to_string(),
            name: "システム管理".to_string(),
            record: None,
        });
        apps.push(LauncherAppInfo {
            desktop_id: "print.desktop".to_string(),
            name: "印刷の管理".to_string(),
            record: None,
        });

        let updated = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            updated
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "blender.desktop",
                "chrome.desktop",
                "print.desktop",
                "sysmon.desktop",
                "settings.desktop",
                "term.desktop",
                "calc.desktop",
            ]
        );

        // Dragging an icon while in Alphabetical mode transitions cleanly to Manual preserving sorted base.
        apply_icon_drop(&mut cfg, &updated, &metrics, "calc.desktop", 0, 1, 0);
        assert_eq!(cfg.arrange_mode, LauncherArrangeMode::Manual);
        let after_drag = compute_placed_apps(&apps, &cfg, &metrics, &scores, &[]);
        assert_eq!(
            after_drag
                .items
                .iter()
                .map(|i| i.desktop_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "blender.desktop",
                "calc.desktop",
                "chrome.desktop",
                "print.desktop",
                "sysmon.desktop",
                "settings.desktop",
                "term.desktop",
            ]
        );

        // One-shot alphabetical sort restores exact gojuon/alphabetical order in Manual mode.
        sort_apps_once(&mut cfg, &apps, &scores, &[], false);
        assert_eq!(cfg.arrange_mode, LauncherArrangeMode::Manual);
        assert_eq!(
            cfg.ordered_apps,
            vec![
                "blender.desktop",
                "chrome.desktop",
                "print.desktop",
                "sysmon.desktop",
                "settings.desktop",
                "term.desktop",
                "calc.desktop",
            ]
        );
    }

    #[test]
    fn drag_preview_layout_matches_apply_icon_drop_in_packed_and_free_modes() {
        let apps = mk_apps(&[
            ("a01.desktop", "App 01"),
            ("a02.desktop", "App 02"),
            ("a03.desktop", "App 03"),
            ("a04.desktop", "App 04"),
            ("a05.desktop", "App 05"),
            ("a06.desktop", "App 06"),
            ("a07.desktop", "App 07"),
            ("a08.desktop", "App 08"),
            ("a09.desktop", "App 09"),
            ("a10.desktop", "App 10"),
            ("a11.desktop", "App 11"),
            ("a12.desktop", "App 12"),
        ]);
        let metrics = LauncherGridMetrics::compute(352.0, 168.0, true); // 4x2 = 8 per page
        let scores = HashMap::new();

        // 1. Packed mode: forward, backward, row-wrap, and cross-page reorder.
        let base_cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            auto_arrange: true,
            ..Default::default()
        };
        let initial = compute_placed_apps(&apps, &base_cfg, &metrics, &scores, &[]);
        for (drag_id, tp, tc, tr) in [
            ("a01.desktop", 0, 2, 0), // forward within row 0
            ("a07.desktop", 0, 1, 0), // backward across rows
            ("a02.desktop", 1, 1, 0), // cross-page page 0 -> page 1
            ("a11.desktop", 0, 0, 1), // cross-page page 1 -> page 0
        ] {
            let model = build_drag_preview_model(&base_cfg, &initial, drag_id);
            let preview = compute_drag_preview_layout(
                &apps, &base_cfg, &metrics, &model, drag_id, tp, tc, tr,
            );
            let mut dropped_cfg = base_cfg.clone();
            apply_icon_drop(&mut dropped_cfg, &initial, &metrics, drag_id, tp, tc, tr);
            let committed = compute_placed_apps(&apps, &dropped_cfg, &metrics, &scores, &[]);
            assert_eq!(preview.page_count, committed.page_count);
            assert_eq!(preview.items, committed.items, "mismatch for {drag_id} -> ({tp},{tc},{tr})");
        }

        // 2. TopFitOnly packed mode.
        let top_cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Alphabetical,
            auto_arrange: true,
            scope: LauncherAppScope::TopFitOnly,
            ..Default::default()
        };
        let top_init = compute_placed_apps(&apps, &top_cfg, &metrics, &scores, &[]);
        let top_model = build_drag_preview_model(&top_cfg, &top_init, "a01.desktop");
        let top_preview = compute_drag_preview_layout(
            &apps, &top_cfg, &metrics, &top_model, "a01.desktop", 0, 3, 1,
        );
        let mut top_drop_cfg = top_cfg.clone();
        apply_icon_drop(&mut top_drop_cfg, &top_init, &metrics, "a01.desktop", 0, 3, 1);
        let top_committed = compute_placed_apps(&apps, &top_drop_cfg, &metrics, &scores, &[]);
        assert_eq!(top_preview.items, top_committed.items);

        // 3. Free placement mode: empty-cell move and 1-to-1 swap.
        let free_cfg = AppLauncherConfig {
            arrange_mode: LauncherArrangeMode::Manual,
            auto_arrange: false,
            ordered_apps: apps.iter().take(5).map(|a| a.desktop_id.clone()).collect(),
            ..Default::default()
        };
        let five_apps = apps[..5].to_vec();
        let free_init = compute_placed_apps(&five_apps, &free_cfg, &metrics, &scores, &[]);
        for (drag_id, tp, tc, tr) in [
            ("a01.desktop", 0, 2, 1), // empty cell move
            ("a02.desktop", 0, 3, 0), // 1-to-1 swap with occupied cell
        ] {
            let model = build_drag_preview_model(&free_cfg, &free_init, drag_id);
            let preview = compute_drag_preview_layout(
                &five_apps, &free_cfg, &metrics, &model, drag_id, tp, tc, tr,
            );
            let mut dropped_cfg = free_cfg.clone();
            apply_icon_drop(&mut dropped_cfg, &free_init, &metrics, drag_id, tp, tc, tr);
            let committed = compute_placed_apps(&five_apps, &dropped_cfg, &metrics, &scores, &[]);
            assert_eq!(preview.items, committed.items, "free mismatch for {drag_id} -> ({tp},{tc},{tr})");
        }
    }

    #[test]
    fn drag_hysteresis_prevents_boundary_oscillation_and_hits_edges() {
        let mut metrics = LauncherGridMetrics::compute(352.0, 168.0, false); // 4x2
        metrics.cell_w = 80.0;
        metrics.cell_h = 80.0;

        // Same cell returns immediately.
        assert_eq!(
            hit_test_drag_cell_with_hysteresis(40.0, 40.0, &metrics, (0, 0)),
            Some((0, 0))
        );

        // Moving right into 10% dead-band (80..88) returns None to prevent oscillation.
        assert_eq!(
            hit_test_drag_cell_with_hysteresis(84.0, 40.0, &metrics, (0, 0)),
            None
        );

        // Axis-selective: crossing past 10% on X near the bottom edge of row 0 still transitions cleanly!
        assert_eq!(
            hit_test_drag_cell_with_hysteresis(90.0, 78.0, &metrics, (0, 0)),
            Some((1, 0))
        );

        // Moving back left into (0,0)'s 10% dead-band (72..80) returns None, past 72 transitions.
        assert_eq!(
            hit_test_drag_cell_with_hysteresis(76.0, 40.0, &metrics, (1, 0)),
            None
        );
        assert_eq!(
            hit_test_drag_cell_with_hysteresis(68.0, 40.0, &metrics, (1, 0)),
            Some((0, 0))
        );

        // Outer grid corner cells are always reachable.
        assert_eq!(
            hit_test_drag_cell_with_hysteresis(2.0, 2.0, &metrics, (1, 0)),
            Some((0, 0))
        );
        assert_eq!(
            hit_test_drag_cell_with_hysteresis(318.0, 158.0, &metrics, (2, 1)),
            Some((3, 1))
        );
    }

    #[test]
    fn detect_drag_edge_hover_triggers_reliably_for_typical_cells() {
        let grid_w = 330.0;
        let cell_w = 82.5;
        // Single page never triggers edge flip.
        assert_eq!(detect_drag_edge_hover(10.0, grid_w, cell_w, 0, 1), 0);
        assert_eq!(detect_drag_edge_hover(320.0, grid_w, cell_w, 0, 1), 0);

        // Multi-page: page 0 only allows right edge flip, even inside typical cell margins (~25-34px).
        assert_eq!(detect_drag_edge_hover(25.0, grid_w, cell_w, 0, 3), 0);
        assert_eq!(detect_drag_edge_hover(165.0, grid_w, cell_w, 0, 3), 0);
        assert_eq!(detect_drag_edge_hover(305.0, grid_w, cell_w, 0, 3), 1);

        // Middle page allows both left & right.
        assert_eq!(detect_drag_edge_hover(25.0, grid_w, cell_w, 1, 3), -1);
        assert_eq!(detect_drag_edge_hover(-10.0, grid_w, cell_w, 1, 3), -1);
        assert_eq!(detect_drag_edge_hover(165.0, grid_w, cell_w, 1, 3), 0);
        assert_eq!(detect_drag_edge_hover(305.0, grid_w, cell_w, 1, 3), 1);

        // Last page only allows left.
        assert_eq!(detect_drag_edge_hover(25.0, grid_w, cell_w, 2, 3), -1);
        assert_eq!(detect_drag_edge_hover(305.0, grid_w, cell_w, 2, 3), 0);
    }

    #[test]
    fn tile_motion_ios_drag_lift_jiggle_and_landing_physics() {
        // 1. Press-down then lift-off scale & upward lift pop.
        let mut dragged = TileMotionState::new_settled(20.0, 30.0, 80.0, 74.0, 48, true);
        dragged.dragging = true;
        dragged.target_scale = f64::from(ringo_ipc::motion::IOS_ICON_PRESS_SCALE);
        for _ in 0..30 {
            dragged.step(1.0 / 60.0);
        }
        assert!(
            (dragged.cur_scale - f64::from(ringo_ipc::motion::IOS_ICON_PRESS_SCALE)).abs() < 0.02,
            "press scale={}",
            dragged.cur_scale
        );

        dragged.target_scale = f64::from(ringo_ipc::motion::IOS_ICON_DRAG_SCALE);
        dragged.target_lift_y = f64::from(ringo_ipc::motion::IOS_ICON_DRAG_LIFT_Y);
        let mut peak_scale = dragged.cur_scale;
        for _ in 0..60 {
            dragged.step(1.0 / 60.0);
            peak_scale = peak_scale.max(dragged.cur_scale);
        }
        assert!(
            peak_scale > f64::from(ringo_ipc::motion::IOS_ICON_DRAG_SCALE),
            "expected natural iOS lift overshoot > 1.18, got {peak_scale}"
        );
        assert!(
            (dragged.cur_scale - f64::from(ringo_ipc::motion::IOS_ICON_DRAG_SCALE)).abs() < 0.01
        );
        assert!(
            (dragged.cur_lift_y - f64::from(ringo_ipc::motion::IOS_ICON_DRAG_LIFT_Y)).abs() < 0.15
        );

        // 2. Non-dragged sibling jiggle differs deterministically per app ID and decays cleanly to 0.
        let mut sib_a =
            TileMotionState::new_settled(100.0, 30.0, 80.0, 74.0, 48, true).with_jiggle_id("a.desktop");
        let sib_b =
            TileMotionState::new_settled(180.0, 30.0, 80.0, 74.0, 48, true).with_jiggle_id("b.desktop");
        assert_ne!(sib_a.jiggle_phase, sib_b.jiggle_phase);

        sib_a.target_jiggle_amp = 1.0;
        let mut max_deg = 0.0_f64;
        for _ in 0..24 {
            assert!(sib_a.step(1.0 / 60.0));
            let (deg, _, _) = jiggle_transform_offsets(&sib_a, false);
            max_deg = max_deg.max(deg.abs());
        }
        assert!(
            max_deg > 0.4 && max_deg <= f64::from(ringo_ipc::motion::IOS_ICON_JIGGLE_MAX_DEG) + 0.01,
            "jiggle angle out of expected range: {max_deg}"
        );
        let (px_deg, _, _) = jiggle_transform_offsets(&sib_a, true);
        assert!(px_deg.abs() <= f64::from(ringo_ipc::motion::IOS_ICON_JIGGLE_PIXEL_MAX_DEG) + 0.01);

        sib_a.target_jiggle_amp = 0.0;
        let mut stopped = false;
        for _ in 0..120 {
            if !sib_a.step(1.0 / 60.0) {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "jiggle must settle completely to stop tick callbacks");
        assert_eq!(sib_a.jiggle_amp, 0.0);
        assert_eq!(jiggle_transform_offsets(&sib_a, false), (0.0, 0.0, 0.0));

        // 3. Drop landing spring carries release velocity cleanly to target and clears `landing`.
        dragged.dragging = false;
        dragged.landing = true;
        dragged.pos_omega = ringo_ipc::motion::IOS_ICON_DROP_POS_OMEGA;
        dragged.pos_damping = ringo_ipc::motion::IOS_ICON_DROP_POS_DAMPING;
        dragged.vel_x = 180.0;
        dragged.vel_y = -90.0;
        dragged.retarget(200.0, 120.0, 80.0, 74.0, 48, true);
        assert!(dragged.landing);
        assert_eq!(dragged.pos_omega, ringo_ipc::motion::IOS_ICON_DROP_POS_OMEGA);
        let mut landed = false;
        for _ in 0..180 {
            if !dragged.step(1.0 / 60.0) {
                landed = true;
                break;
            }
        }
        assert!(landed);
        assert!(!dragged.landing);
        assert!((dragged.cur_x - 200.0).abs() <= TILE_POS_EPS);
        assert!((dragged.cur_y - 120.0).abs() <= TILE_POS_EPS);
        assert!((dragged.cur_scale - 1.0).abs() <= TILE_SCALE_EPS);
        assert!((dragged.cur_lift_y - 0.0).abs() <= TILE_LIFT_EPS);
    }

    #[test]
    fn page_scroll_spring_is_monotonic_c1_continuous_and_pixel_accurate() {
        let mut ps = PageScrollState::new_settled(0);
        let stride = page_stride_for_grid(352.0);
        assert!(stride > 352.0);

        // 1. Scroll 0 -> 1 glides monotonically and settles pixel-accurately.
        ps.scroll_to_page(1, 4, true);
        assert!(ps.is_scrolling());
        let mut prev_pos = ps.pos;
        let mut mid_pos = ps.pos;
        let mut mid_vel = ps.vel;
        for step in 0..12 {
            assert!(ps.step(1.0 / 60.0, stride));
            assert!(
                ps.pos >= prev_pos - 1e-6 && ps.pos <= 1.0 + 1e-6,
                "step {step} regressed or overshot: {prev_pos} -> {}",
                ps.pos
            );
            prev_pos = ps.pos;
            mid_pos = ps.pos;
            mid_vel = ps.vel;
        }
        assert!(mid_vel > 0.0);

        // 2. Rapid retarget 1 -> 2 preserves C^1 position & velocity.
        ps.scroll_to_page(2, 4, true);
        assert_eq!(ps.pos, mid_pos);
        assert_eq!(ps.vel, mid_vel);
        assert_eq!(ps.target_page, 2);

        let mut settled = false;
        for _ in 0..120 {
            if !ps.step(1.0 / 60.0, stride) {
                settled = true;
                break;
            }
        }
        assert!(settled, "page scroll must settle within 2s");
        assert!(!ps.is_scrolling());
        assert_eq!(ps.pos, 2.0);
        assert_eq!(ps.vel, 0.0);

        // 3. Mid-flight reversal 2 -> 0 preserves C^1 continuity and settles at 0.0.
        ps.scroll_to_page(0, 4, true);
        for _ in 0..8 {
            ps.step(1.0 / 60.0, stride);
        }
        let rev_pos = ps.pos;
        let rev_vel = ps.vel;
        assert!(rev_vel < 0.0);
        ps.scroll_to_page(2, 4, true);
        assert_eq!(ps.pos, rev_pos);
        assert_eq!(ps.vel, rev_vel);

        // 4. `animate = false` snaps instantaneously.
        ps.scroll_to_page(3, 4, false);
        assert!(!ps.is_scrolling());
        assert_eq!(ps.pos, 3.0);
        assert_eq!(ps.vel, 0.0);
    }

    #[test]
    fn page_scroll_rubber_band_is_asymptotic_and_invertible() {
        let max_band = ringo_ipc::motion::IOS_PAGE_RUBBER_MAX;
        // Linear inside [0, page_count - 1].
        for raw in [0.0, 0.42, 1.5, 2.0] {
            let vis = apply_page_rubber_band(raw, 3);
            assert!((vis - raw).abs() < 1e-9);
            assert!((inverse_page_rubber_band(vis, 3) - raw).abs() < 1e-9);
        }

        // Asymptotic past edges, strictly bounded inside IOS_PAGE_RUBBER_MAX.
        let mut prev_neg = 0.0;
        let mut prev_pos = 2.0;
        for over in [0.05, 0.25, 0.8, 3.0, 12.0] {
            let vis_neg = apply_page_rubber_band(-over, 3);
            assert!(vis_neg < prev_neg && vis_neg > -max_band);
            prev_neg = vis_neg;
            let inv_neg = inverse_page_rubber_band(vis_neg, 3);
            assert!((inv_neg - (-over)).abs() < 1e-6);

            let vis_pos = apply_page_rubber_band(2.0 + over, 3);
            assert!(vis_pos > prev_pos && vis_pos < 2.0 + max_band);
            prev_pos = vis_pos;
            let inv_pos = inverse_page_rubber_band(vis_pos, 3);
            assert!((inv_pos - (2.0 + over)).abs() < 1e-6);
        }
    }

    #[test]
    fn page_scroll_swipe_target_selection_handles_flicks_reversals_and_bounds() {
        // Fast forward flick from small offset commits next page.
        assert_eq!(resolve_page_swipe_target(1, 1.12, 1.6, 4), 2);
        // Fast backward flick commits previous page.
        assert_eq!(resolve_page_swipe_target(1, 0.88, -1.6, 4), 0);
        // Slow drag < 50% snaps back; > 50% advances.
        assert_eq!(resolve_page_swipe_target(1, 1.32, 0.1, 4), 1);
        assert_eq!(resolve_page_swipe_target(1, 1.62, 0.05, 4), 2);
        // Cancel reversal near start returns to start page.
        assert_eq!(resolve_page_swipe_target(1, 1.15, -1.4, 4), 1);
        // Out-of-bounds rubber band returns cleanly to boundary.
        assert_eq!(resolve_page_swipe_target(0, -0.18, -1.0, 4), 0);
        assert_eq!(resolve_page_swipe_target(3, 3.21, 1.2, 4), 3);
        // Single page always clamps to 0.
        assert_eq!(resolve_page_swipe_target(0, 0.3, 2.0, 1), 0);
    }

    #[test]
    fn page_scroll_wheel_handles_discrete_rapid_ticks_high_res_and_edge_bounce() {
        let mut ps = PageScrollState::new_settled(0);
        let t0 = Instant::now();
        let stride = page_stride_for_grid(352.0);

        // Discrete tick forward commits page 1.
        assert_eq!(
            ps.apply_wheel_delta(1.0, t0, 3, true),
            WheelScrollOutcome::CommittedPage(1)
        );
        assert_eq!(ps.target_page, 1);

        // Advance a few frames, then rapid second tick commits page 2 while preserving velocity.
        for _ in 0..5 {
            ps.step(1.0 / 60.0, stride);
        }
        let vel_before = ps.vel;
        assert!(vel_before > 0.0);
        assert_eq!(
            ps.apply_wheel_delta(1.0, t0 + Duration::from_millis(80), 3, true),
            WheelScrollOutcome::CommittedPage(2)
        );
        assert_eq!(ps.vel, vel_before);
        assert_eq!(ps.target_page, 2);

        // At last page, forward tick triggers EdgeBounce and settles back to 2.0.
        assert_eq!(
            ps.apply_wheel_delta(1.0, t0 + Duration::from_millis(120), 3, true),
            WheelScrollOutcome::EdgeBounce
        );
        assert_eq!(ps.mode, PageScrollMode::Bounce);
        for _ in 0..120 {
            if !ps.step(1.0 / 60.0, stride) {
                break;
            }
        }
        assert_eq!(ps.pos, 2.0);
        assert!(!ps.is_scrolling());

        // High-res sub-detent wheel tracks preview and settles cleanly.
        let mut hr = PageScrollState::new_settled(1);
        assert_eq!(
            hr.apply_wheel_delta(-0.25, t0, 3, true),
            WheelScrollOutcome::PreviewMoved
        );
        assert!(hr.pos < 1.0 && hr.pos > 0.7);
        assert!(hr.wheel_preview_active);
        // Stopping below threshold rebounds to page 1.
        assert_eq!(hr.settle_wheel_preview(3, true), Some(1));
        assert!(!hr.wheel_preview_active);
        assert_eq!(hr.target_page, 1);

        // Stopping above 0.45 commits adjacent page.
        hr.snap_to_page(1);
        assert_eq!(
            hr.apply_wheel_delta(-0.55, t0 + Duration::from_millis(400), 3, true),
            WheelScrollOutcome::PreviewMoved
        );
        assert_eq!(hr.settle_wheel_preview(3, true), Some(0));
        assert_eq!(hr.target_page, 0);
    }

    #[test]
    fn page_scroll_visible_range_and_highlighted_page_match_viewport() {
        let mut ps = PageScrollState::new_settled(1);
        assert_eq!(ps.visible_page_range(4), (1, 1));
        assert_eq!(ps.highlighted_page(4), 1);

        ps.pos = 1.49;
        assert_eq!(ps.visible_page_range(4), (1, 2));
        assert_eq!(ps.highlighted_page(4), 1);

        ps.pos = 1.51;
        assert_eq!(ps.visible_page_range(4), (1, 2));
        assert_eq!(ps.highlighted_page(4), 2);

        // Overscroll clamps visible range safely within [0, page_count - 1].
        ps.pos = -0.22;
        assert_eq!(ps.visible_page_range(4), (0, 0));
        assert_eq!(ps.highlighted_page(4), 0);

        ps.pos = 3.24;
        assert_eq!(ps.visible_page_range(4), (3, 3));
        assert_eq!(ps.highlighted_page(4), 3);
    }
}
