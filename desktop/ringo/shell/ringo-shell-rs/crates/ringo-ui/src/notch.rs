//! Authentic top-center obsidian NotchNux Dynamic Island (`Layer::Overlay`,
//! namespace `ringo-notch`, anchored `Edge::Top`, `exclusive_zone = -1`, `margin_top = 0`).
//!
//! Reads `~/.config/notchnux/config.json` via `notchnux_core::config::ConfigStore` and
//! reflects every preference live (accent, blur preset & radii, target monitor, tab order/
//! visibility, all 14 feature switches, and tray mirroring).

use chrono::{Datelike, Local, Timelike, Utc};
use gdk::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use notchnux_core::calendar::{format_event_time, CalendarStore, CalendarSyncState};
use notchnux_core::config::{blur_preset, ConfigStore, WeatherLocation};
use ringo_ipc::motion::{ease_out_quad, MENU_FADE_MS};
use ringo_ipc::{
    AppearanceMode, CompositorCommand, MonitorSnapshot, NotificationItem, OverviewMode,
    PowerAction, ScreenshotMode,
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::glass::{make_notch_glass_backdrop, GlassBackdropCache, GlassBackdropPaint, GpuGlassBackdrop};
use crate::ipc_client::IpcClient;
use crate::panel::weekday_ja_short;
use crate::sysinfo::{self, MediaCmd};
use crate::tray;
use crate::widgets::{build_calendar_grid, fetch_weather_detail, WeatherSnapshot};

const MAX_NOTCH_NOTIFS: usize = 30;
const MAX_METRIC_HISTORY: usize = 24;
const MARQUEE_WINDOW_CHARS: usize = 16;

/// Determines whether NotchNux should appear on a given monitor according to
/// `~/.config/notchnux/config.json`'s `displayMonitor` (`"all"`, `"primary"`, or index).
pub fn should_show_on_monitor(display_monitor: &str, monitor_index: usize, is_primary: bool) -> bool {
    match display_monitor.trim() {
        "all" => true,
        "primary" => is_primary,
        other => other
            .parse::<usize>()
            .map(|idx| idx == monitor_index)
            .unwrap_or(is_primary),
    }
}

/// Formats the NotchNux pill clock identically to `notchnux-shell`'s Japanese locale output:
/// `21日(月)  ·  午前8:55` when `show_date` is true, or `午前8:55` when false.
pub fn format_pill_clock(now: chrono::DateTime<Local>, show_date: bool) -> String {
    let ampm = if now.hour() < 12 { "午前" } else { "午後" };
    let (_, h12) = now.hour12();
    if show_date {
        format!(
            "{}日({})  ·  {}{}:{:02}",
            now.day(),
            weekday_ja_short(now.weekday()),
            ampm,
            h12,
            now.minute()
        )
    } else {
        format!("{}{}:{:02}", ampm, h12, now.minute())
    }
}

/// Returns `(program, args)` used to open Notch settings in System Settings' Menu Bar panel.
pub fn notch_settings_command() -> (&'static str, &'static [&'static str]) {
    ("nixos-system-settings", &["--panel", "menubar"])
}

fn open_notch_settings() {
    let (prog, args) = notch_settings_command();
    sysinfo::spawn_detached_app(prog, args);
}

pub const INITIAL_TAB_ID: &str = "calendar";

/// Resolves the fixed initial tab ID for the Notch dashboard.
/// Always selects `"calendar"` whenever it is enabled in `visible_tabs`,
/// falling back to the first visible tab (or `"calendar"` if empty) only if hidden.
pub fn resolve_initial_tab(visible_tabs: &[String]) -> String {
    if visible_tabs.iter().any(|t| t == INITIAL_TAB_ID) {
        INITIAL_TAB_ID.to_string()
    } else {
        visible_tabs
            .first()
            .cloned()
            .unwrap_or_else(|| INITIAL_TAB_ID.to_string())
    }
}

fn tab_meta(id: &str) -> (&'static str, &'static str) {
    match id {
        "calendar" => ("カレンダー", "x-office-calendar-symbolic"),
        "system" => ("コントロール", "emblem-system-symbolic"),
        "notifications" => ("通知", "preferences-system-notifications-symbolic"),
        _ => ("その他", "applications-other-symbolic"),
    }
}

/// Computes the maximum height of the Notch notifications scroll area so it grows
/// naturally with the number of notifications while staying bounded to the monitor height.
pub fn notification_scroll_max_height(monitor_height: f64) -> i32 {
    let mh = if monitor_height.is_finite() && monitor_height > 0.0 {
        monitor_height
    } else {
        720.0
    };
    let available = (mh - 300.0).max(200.0);
    let ratio_cap = (mh * 0.65).clamp(200.0, 780.0);
    available.min(ratio_cap).round() as i32
}

/// Returns `(label, icon_name, tooltip)` for the leftmost expanded-Notch action item
/// that opens the 2D All-Workspaces virtual desktop overview.
pub fn overview_action_meta() -> (&'static str, &'static str, &'static str) {
    (
        "全体ビュー",
        "view-grid-symbolic",
        "仮想デスクトップ全体ビューを開く (Super)",
    )
}

/// Returns the compositor command sent when activating the Notch All-Workspaces item.
pub fn overview_action_command() -> CompositorCommand {
    CompositorCommand::SetOverviewMode(OverviewMode::AllWorkspaces)
}

/// Returns `(label, icon_name, tooltip)` for the expanded-Notch action item placed
/// immediately to the left of the Notch tabs that opens Spotlight's Apps view.
pub fn apps_action_meta() -> (&'static str, &'static str, &'static str) {
    (
        "アプリ",
        "view-app-grid-symbolic",
        "Spotlight のアプリ欄を開く",
    )
}

/// Returns the compositor command sent when activating the Notch Apps item.
pub fn apps_action_command() -> CompositorCommand {
    CompositorCommand::ToggleAppGrid
}

/// Pushes a clamped `[0.0, 1.0]` metric fraction into a bounded sparkline history buffer.
pub fn push_metric_sample(buf: &mut VecDeque<f64>, fraction: f64) {
    let clamped = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    buf.push_back(clamped);
    while buf.len() > MAX_METRIC_HISTORY {
        buf.pop_front();
    }
}

/// Chooses the Cairo stroke/fill RGB color for a normalized metric gauge fraction.
pub fn metric_gauge_rgb(frac: f64, accent: (f64, f64, f64)) -> (f64, f64, f64) {
    if frac >= 0.90 {
        (1.0, 0.36, 0.36)
    } else if frac >= 0.75 {
        (1.0, 0.624, 0.039)
    } else {
        accent
    }
}

/// Maps optional GPU utilization and temperature telemetry into `(fraction, center_text, detail_text)`.
pub fn format_gpu_gauge(percent: Option<f64>, temp_c: Option<f64>) -> (f64, String, String) {
    match (percent, temp_c) {
        (Some(u), Some(c)) => {
            let pct = u.clamp(0.0, 100.0);
            ((pct / 100.0).clamp(0.0, 1.0), format!("{pct:.0}%"), format!("{c:.0}°C"))
        }
        (Some(u), None) => {
            let pct = u.clamp(0.0, 100.0);
            ((pct / 100.0).clamp(0.0, 1.0), format!("{pct:.0}%"), "アクティブ".to_string())
        }
        (None, Some(c)) => {
            let frac = ((c - 30.0) / 65.0).clamp(0.0, 1.0);
            (frac, format!("{c:.0}°C"), "GPU 温度".to_string())
        }
        (None, None) => (0.0, "--".to_string(), "待機中".to_string()),
    }
}

/// Returns a concise Japanese status subtitle for CPU utilization.
pub fn format_cpu_status(percent: f64) -> &'static str {
    if percent >= 80.0 {
        "高負荷"
    } else if percent >= 35.0 {
        "処理中"
    } else {
        "安定稼働"
    }
}

/// Returns the symbolic audio output icon corresponding to normalized volume and mute state.
pub fn volume_icon_name(volume: f64, muted: bool) -> &'static str {
    if muted || volume <= 0.01 {
        "audio-volume-muted-symbolic"
    } else if volume < 0.35 {
        "audio-volume-low-symbolic"
    } else if volume < 0.70 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

/// Returns the symbolic audio input icon corresponding to microphone mute state.
pub fn mic_icon_name(muted: bool) -> &'static str {
    if muted {
        "microphone-sensitivity-muted-symbolic"
    } else {
        "audio-input-microphone-symbolic"
    }
}

/// Validates and clamps the Notch island's Wayland input rectangle within the window surface.
///
/// Rejects pre-allocation states (`win_w <= 0 || isl_w <= 0`) where GTK4 `compute_bounds`
/// can report CSS border+padding-only bounds like `(0, 0, 26, 1)`, as well as stale
/// pre-configure frames that are far smaller than the island's minimum size.
pub fn compute_valid_input_rect(
    win_w: i32,
    win_h: i32,
    isl_w: i32,
    isl_h: i32,
    min_w: i32,
    min_h: i32,
    bounds: (f32, f32, f32, f32),
) -> Option<(i32, i32, i32, i32)> {
    if win_w <= 0 || win_h <= 0 || isl_w <= 0 || isl_h <= 0 {
        return None;
    }
    let (bx, by, bw, bh) = bounds;
    if !bx.is_finite() || !by.is_finite() || !bw.is_finite() || !bh.is_finite() {
        return None;
    }
    let max_x = win_w as f32;
    let max_y = win_h as f32;
    let x0 = bx.floor().clamp(0.0, max_x) as i32;
    let y0 = by.floor().clamp(0.0, max_y) as i32;
    let x1 = (bx + bw).ceil().clamp(0.0, max_x) as i32;
    let y1 = (by + bh).ceil().clamp(0.0, max_y) as i32;
    let w = x1 - x0;
    let h = y1 - y0;
    let floor_w = (min_w.max(1) / 2).max(1);
    let floor_h = (min_h.max(1) / 2).max(1);
    if w < floor_w
        || h < floor_h
        || w < isl_w.min(win_w).saturating_sub(2)
        || h < isl_h.min(win_h).saturating_sub(2)
    {
        return None;
    }
    Some((x0, y0, w, h))
}

#[derive(Clone)]
struct InputRegionTracker {
    last_rect: Rc<Cell<Option<(i32, i32, i32, i32)>>>,
    idle_queued: Rc<Cell<bool>>,
    surface_layout_handler:
        Rc<RefCell<Option<(glib::WeakRef<gdk::Surface>, glib::SignalHandlerId)>>>,
}

impl InputRegionTracker {
    fn new() -> Self {
        Self {
            last_rect: Rc::new(Cell::new(None)),
            idle_queued: Rc::new(Cell::new(false)),
            surface_layout_handler: Rc::new(RefCell::new(None)),
        }
    }

    fn sync_now(&self, window: &gtk::ApplicationWindow, island: &gtk::Box, force: bool) -> bool {
        if !window.is_mapped() {
            return false;
        }
        let Some(surface) = window.surface() else {
            return false;
        };
        if surface.width() <= 0 || surface.height() <= 0 {
            return false;
        }
        let Some(bounds) = island.compute_bounds(window) else {
            return false;
        };
        let (min_req, _) = island.preferred_size();
        let Some(rect) = compute_valid_input_rect(
            window.width(),
            window.height(),
            island.width(),
            island.height(),
            min_req.width(),
            min_req.height(),
            (bounds.x(), bounds.y(), bounds.width(), bounds.height()),
        ) else {
            return false;
        };
        if !force && self.last_rect.get() == Some(rect) {
            return true;
        }
        let region = cairo::Region::create_rectangle(&cairo::RectangleInt::new(
            rect.0, rect.1, rect.2, rect.3,
        ));
        surface.set_input_region(&region);
        self.last_rect.set(Some(rect));
        true
    }

    fn schedule_sync(&self, window: &gtk::ApplicationWindow, island: &gtk::Box) {
        if self.idle_queued.replace(true) {
            return;
        }
        let ww = window.downgrade();
        let wi = island.downgrade();
        let tracker = self.clone();
        glib::idle_add_local_once(move || {
            tracker.idle_queued.set(false);
            if let (Some(w), Some(i)) = (ww.upgrade(), wi.upgrade()) {
                let prev = tracker.last_rect.get();
                if tracker.sync_now(&w, &i, false) && tracker.last_rect.get() != prev {
                    // Ensure GDK commits the updated wl_region when synced outside a paint pass.
                    w.queue_draw();
                }
            }
        });
    }

    fn attach_to_surface(&self, window: &gtk::ApplicationWindow, island: &gtk::Box) {
        self.detach_from_surface();
        if let Some(surface) = window.surface() {
            let ww = window.downgrade();
            let wi = island.downgrade();
            let tracker = self.clone();
            let id = surface.connect_layout(move |_surface, _w, _h| {
                if let (Some(w), Some(i)) = (ww.upgrade(), wi.upgrade()) {
                    if !tracker.sync_now(&w, &i, false) {
                        tracker.schedule_sync(&w, &i);
                    }
                }
            });
            *self.surface_layout_handler.borrow_mut() = Some((surface.downgrade(), id));
        }
        self.schedule_sync(window, island);
    }

    fn detach_from_surface(&self) {
        if let Some((weak_surface, id)) = self.surface_layout_handler.borrow_mut().take() {
            if let Some(surface) = weak_surface.upgrade() {
                surface.disconnect(id);
            }
        }
        self.last_rect.set(None);
    }
}

fn marquee_slice(full: &str, offset: usize, width: usize) -> String {
    let chars: Vec<char> = full.chars().collect();
    if chars.len() <= width {
        return full.to_string();
    }
    let sep: Vec<char> = "   ·   ".chars().collect();
    let mut ring = Vec::with_capacity(chars.len() + sep.len());
    ring.extend_from_slice(&chars);
    ring.extend_from_slice(&sep);
    let len = ring.len();
    let start = offset % len;
    (0..width).map(|i| ring[(start + i) % len]).collect()
}

mod eq_imp {
    use super::*;

    #[derive(Default)]
    pub struct GpuNotchEqWidgetPriv {
        pub(super) playing: RefCell<Option<Rc<Cell<bool>>>>,
        pub(super) phase: RefCell<Option<Rc<Cell<f64>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuNotchEqWidgetPriv {
        const NAME: &'static str = "RingoGpuNotchEqWidget";
        type Type = super::GpuNotchEqWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuNotchEqWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_valign(gtk::Align::Center);
        }
    }

    impl WidgetImpl for GpuNotchEqWidgetPriv {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (14, 14, -1, -1),
                gtk::Orientation::Vertical => (12, 12, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            self.snapshot_for_dims(snapshot, obj.width(), obj.height());
        }
    }

    impl GpuNotchEqWidgetPriv {
        pub(super) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
            if wi <= 0 || hi <= 0 {
                return;
            }
            let playing = self
                .playing
                .borrow()
                .as_ref()
                .is_some_and(|p| p.get());
            let t = self.phase.borrow().as_ref().map(|p| p.get()).unwrap_or(0.0);
            let base = self.obj().color();
            let rgba = gdk::RGBA::new(
                base.red(),
                base.green(),
                base.blue(),
                if playing { 0.96 } else { 0.55 },
            );
            let wf = wi as f64;
            let hf = hi as f64;
            for i in 0..3 {
                let amp = if playing {
                    let phase = t + i as f64 * 1.9;
                    (0.28 + 0.68 * (0.5 + 0.5 * phase.sin())).clamp(0.22, 0.96)
                } else {
                    [0.36, 0.52, 0.30][i]
                };
                let bh = (hf * amp).max(2.5) as f32;
                let bx = (i as f64 * (wf / 3.0) + 1.0) as f32;
                let by = (hf as f32) - bh;
                let r = gtk::graphene::Rect::new(bx, by, 2.5, bh);
                let rr = gtk::gsk::RoundedRect::from_rect(r, 1.0);
                snapshot.push_rounded_clip(&rr);
                snapshot.append_color(&rgba, &r);
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct GpuNotchEqWidget(ObjectSubclass<eq_imp::GpuNotchEqWidgetPriv>)
        @extends gtk::Widget;
}

impl GpuNotchEqWidget {
    pub(crate) fn new(playing: Rc<Cell<bool>>, phase: Rc<Cell<f64>>) -> Self {
        let w: Self = glib::Object::new();
        *w.imp().playing.borrow_mut() = Some(playing);
        *w.imp().phase.borrow_mut() = Some(phase);
        w.add_css_class("ringo-notch-accent");
        w.set_size_request(14, 12);
        w.set_valign(gtk::Align::Center);
        w
    }

    pub(crate) fn snapshot_for_dims(&self, snapshot: &gtk::Snapshot, wi: i32, hi: i32) {
        self.imp().snapshot_for_dims(snapshot, wi, hi);
    }
}

#[derive(Clone)]
struct NotchControls {
    window: gtk::ApplicationWindow,
    wrap: gtk::Box,
    island: gtk::Box,
    blur_backdrop: GpuGlassBackdrop,
    dash: gtk::Box,
    peek_box: gtk::Box,
    notif_box: gtk::Box,
    notif_count_lbl: gtk::Label,
    expanded: Rc<Cell<bool>>,
    peeking: Rc<Cell<bool>>,
    peek_source: Rc<RefCell<Option<glib::SourceId>>>,
    notifs: Rc<RefCell<VecDeque<NotificationItem>>>,
    config: Rc<RefCell<ConfigStore>>,
    on_expand: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
    on_collapse: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
    input_region: InputRegionTracker,
}

impl NotchControls {
    fn schedule_input_region_sync(&self) {
        self.input_region.schedule_sync(&self.window, &self.island);
    }

    fn sync_pill_notif_badge(&self) {
        let count = self.notifs.borrow().len();
        let notif_peek = self.config.borrow().is_feature_enabled("notifPeek");
        let show = count > 0 && notif_peek && !self.expanded.get();
        if show {
            let txt = if count > 99 {
                "99+".to_string()
            } else {
                count.to_string()
            };
            self.notif_count_lbl.set_text(&txt);
        }
        self.notif_box.set_visible(show);
    }

    fn clear_peek(&self) {
        if let Some(id) = self.peek_source.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        self.peeking.set(false);
        self.peek_box.set_visible(false);
        self.island.remove_css_class("peek");
        self.wrap.remove_css_class("peek");
        self.blur_backdrop.queue_draw();
        if !self.expanded.get() {
            self.window.set_default_size(1, 1);
            self.window.queue_resize();
        }
        self.schedule_input_region_sync();
    }

    fn sync_expanded_layout(&self) {
        if !self.expanded.get() {
            return;
        }
        self.window.set_default_size(1, 1);
        self.window.queue_resize();
        self.blur_backdrop.queue_draw();
        self.schedule_input_region_sync();
    }

    fn set_expanded(&self, expand: bool) {
        let was = self.expanded.get();
        if was == expand {
            return;
        }
        self.expanded.set(expand);
        self.clear_peek();
        if expand {
            if let Some(cb) = self.on_expand.borrow().as_ref().cloned() {
                cb();
            }
            self.dash.set_opacity(0.0);
            self.dash.set_visible(true);
            self.island.add_css_class("expanded");
            self.wrap.add_css_class("expanded");
            self.window.set_keyboard_mode(KeyboardMode::OnDemand);
            self.sync_pill_notif_badge();
            self.blur_backdrop.queue_draw();

            let started = Instant::now();
            let exp_fade = Rc::clone(&self.expanded);
            self.dash.add_tick_callback(move |w, _| {
                if !exp_fade.get() {
                    w.set_opacity(1.0);
                    return glib::ControlFlow::Break;
                }
                let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
                let t = (elapsed_ms / MENU_FADE_MS as f32).clamp(0.0, 1.0);
                w.set_opacity(ease_out_quad(t).clamp(0.0, 1.0) as f64);
                if t >= 1.0 {
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
            self.schedule_input_region_sync();
        } else {
            self.dash.set_visible(false);
            self.island.remove_css_class("expanded");
            self.wrap.remove_css_class("expanded");
            self.window.set_keyboard_mode(KeyboardMode::None);
            if let Some(cb) = self.on_collapse.borrow().as_ref().cloned() {
                cb();
            }
            self.sync_pill_notif_badge();
            self.blur_backdrop.queue_draw();
            // Force Wayland layer-shell surface to shrink tightly back to collapsed pill bounds.
            self.window.set_default_size(1, 1);
            self.window.queue_resize();
            self.schedule_input_region_sync();
        }
    }
}

pub struct NotchControlConfig {
    pub initial_mode: AppearanceMode,
    pub initial_auto: bool,
    pub on_appearance: Rc<dyn Fn(AppearanceMode, bool)>,
    pub initial_tiling_mode: bool,
    pub on_tiling_mode: Rc<dyn Fn(bool)>,
}

pub struct NotchWindow {
    pub window: gtk::ApplicationWindow,
    controls: NotchControls,
    header_wrap: gtk::Box,
    overview_btn: gtk::Button,
    apps_btn: gtk::Button,
    tab_scroll: gtk::ScrolledWindow,
    clock_lbl: gtk::Label,
    power_btn: gtk::MenuButton,
    settings_btn: gtk::Button,
    peek_icon: gtk::Image,
    peek_title: gtk::Label,
    peek_body: gtk::Label,
    peek_hovered: Rc<Cell<bool>>,
    mon_dims: Rc<Cell<(f64, f64)>>,
    high_contrast: Rc<Cell<bool>>,
    last_mon_fullscreen: Cell<bool>,
    last_mon_vm_blocked: Cell<bool>,
    last_overview: Cell<bool>,
    notif_scroll: gtk::ScrolledWindow,
    notif_list: gtk::Box,
    clear_notifs_btn: gtk::Button,
    stack: gtk::Stack,
    tab_btns: Rc<RefCell<Vec<(String, gtk::Button)>>>,
    cal_weather_box: gtk::Box,
    weather_city: gtk::Label,
    weather_temp: gtk::Label,
    weather_desc: gtk::Label,
    weather_range_lbl: gtk::Label,
    weather_detail_lbl: gtk::Label,
    weather_loaded: Rc<Cell<bool>>,
    last_weather_location: RefCell<WeatherLocation>,
    refresh_weather: Rc<dyn Fn()>,
    tab_notif_badge: Rc<RefCell<Option<gtk::Label>>>,
    switch_to_tab: Rc<dyn Fn(&str)>,
    rebuild_tabs: Rc<dyn Fn(&ConfigStore)>,
    rebuild_mirror_tray: Rc<dyn Fn() -> bool>,
    mirror_tray_wrap: gtk::Box,
    mirror_tray_flow: gtk::FlowBox,
    sync_calendar_mode: Rc<dyn Fn(bool)>,
    sync_pill_indicators: Rc<dyn Fn()>,
    mirror_popovers: Rc<RefCell<Vec<gtk::Popover>>>,
    calendar_store: Option<CalendarStore>,
    calendar_listener_id: Option<u64>,
    light_btn: gtk::Button,
    dark_btn: gtk::Button,
    auto_btn: gtk::Button,
    tiling_tile: NotchControlTile,
    tiling_mode_active: Rc<Cell<bool>>,
    wifi_open_btn: gtk::Button,
    airdrop_btn: gtk::Button,
    ss_btn: gtk::Button,
    lock_btn: gtk::Button,
    mic_pill: gtk::Box,
    ctrl_np_card: gtk::Box,
}

impl Drop for NotchWindow {
    fn drop(&mut self) {
        self.controls.input_region.detach_from_surface();
        if let Some(id) = self.controls.peek_source.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        for pop in self.mirror_popovers.borrow_mut().drain(..) {
            pop.unparent();
        }
        if let (Some(ref cal), Some(id)) = (&self.calendar_store, self.calendar_listener_id) {
            cal.unsubscribe(id);
        }
    }
}

impl NotchWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        _is_primary: bool,
        mon_snap: Option<&MonitorSnapshot>,
        blur_collapsed: GlassBackdropCache,
        blur_expanded: GlassBackdropCache,
        config: Rc<RefCell<ConfigStore>>,
        init_high_contrast: bool,
        ipc: IpcClient,
        calendar_store: CalendarStore,
        ctrl_cfg: NotchControlConfig,
    ) -> Self {
        let show_date_init = config.borrow().is_feature_enabled("showDateOnPill");
        let show_power_init = config.borrow().is_feature_enabled("showPowerButton");

        let geo = monitor.geometry();
        let init_w = mon_snap
            .map(|m| m.width.max(1) as f64)
            .unwrap_or_else(|| geo.width().max(1280) as f64);
        let init_h = mon_snap
            .map(|m| m.height.max(1) as f64)
            .unwrap_or_else(|| geo.height().max(720) as f64);
        let mon_dims = Rc::new(Cell::new((init_w, init_h)));
        let high_contrast = Rc::new(Cell::new(init_high_contrast));
        let expanded = Rc::new(Cell::new(false));
        let peeking = Rc::new(Cell::new(false));

        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-notch"));
        window.set_monitor(Some(monitor));
        window.set_anchor(Edge::Top, true);
        window.set_margin(Edge::Top, 0);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::None);

        let wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        wrap.add_css_class("ringo-notch-wrap");
        wrap.set_halign(gtk::Align::Center);
        wrap.set_valign(gtk::Align::Start);

        // Backdrop overlay behind the island (only paints when `blur.enabled && !high_contrast`).
        let island_overlay = gtk::Overlay::new();
        island_overlay.set_halign(gtk::Align::Center);
        island_overlay.set_valign(gtk::Align::Start);

        let blur_backdrop = {
            let cfg_bd = Rc::clone(&config);
            let cached_blur = Rc::new(RefCell::new(cfg_bd.borrow().blur()));
            let exp_bd = Rc::clone(&expanded);
            let peek_bd = Rc::clone(&peeking);
            let hc_bd = Rc::clone(&high_contrast);
            let dims_bd = Rc::clone(&mon_dims);
            let cache_col = blur_collapsed;
            let cache_exp = blur_expanded;
            make_notch_glass_backdrop(move |wf, _hf| {
                if hc_bd.get() {
                    return None;
                }
                let blur = if let Ok(c) = cfg_bd.try_borrow() {
                    let b = c.blur();
                    *cached_blur.borrow_mut() = b.clone();
                    b
                } else {
                    cached_blur.borrow().clone()
                };
                if !blur.enabled {
                    return None;
                }
                let preset = blur_preset(&blur.preset);
                let (mw, mh) = dims_bd.get();
                let is_large = exp_bd.get() || peek_bd.get();
                let radius = if exp_bd.get() {
                    24.0
                } else if peek_bd.get() {
                    20.0
                } else {
                    16.0
                };
                let sx = (mw - wf) * 0.5;
                let cache = if is_large { &cache_exp } else { &cache_col };
                let (tex, tex_w, tex_h) = cache.gpu_texture()?;
                Some(GlassBackdropPaint {
                    tex,
                    tex_w,
                    tex_h,
                    sx,
                    sy: 0.0,
                    mw,
                    mh,
                    top_radius: 0.0,
                    bottom_radius: radius,
                    brightness: preset.brightness,
                })
            })
        };

        let island = gtk::Box::new(gtk::Orientation::Vertical, 0);
        island.add_css_class("ringo-notch-island");
        island.set_halign(gtk::Align::Center);
        island.set_valign(gtk::Align::Start);

        // --- Collapsed top pill (32px outer height, flush with y = 0) ---
        let pill_btn = gtk::Button::new();
        pill_btn.add_css_class("ringo-notch-pill-btn");
        pill_btn.set_has_frame(false);
        pill_btn.set_hexpand(true);

        let pill_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        pill_row.set_hexpand(true);
        pill_row.set_valign(gtk::Align::Center);

        // Left zone: 3-bar accent equalizer + clipped / marquee track title (hidden when idle).
        let music_box = gtk::Box::new(gtk::Orientation::Horizontal, 7);
        music_box.set_valign(gtk::Align::Center);
        music_box.set_visible(false);

        let eq_playing = Rc::new(Cell::new(false));
        let eq_phase = Rc::new(Cell::new(0.0_f64));
        let eq_area = GpuNotchEqWidget::new(Rc::clone(&eq_playing), Rc::clone(&eq_phase));
        let eq_timer_active: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let ensure_eq_timer: Rc<dyn Fn()> = {
            let weak_eq = eq_area.downgrade();
            let weak_win_eq = window.downgrade();
            let playing_c = Rc::clone(&eq_playing);
            let expanded_c = Rc::clone(&expanded);
            let phase_c = Rc::clone(&eq_phase);
            let active_c = Rc::clone(&eq_timer_active);
            Rc::new(move || {
                if active_c.get() || !playing_c.get() || !expanded_c.get() {
                    return;
                }
                let Some(win) = weak_win_eq.upgrade() else {
                    return;
                };
                if !win.is_visible() {
                    return;
                }
                active_c.set(true);
                let weak_eq = weak_eq.clone();
                let weak_win_eq = weak_win_eq.clone();
                let playing_c = Rc::clone(&playing_c);
                let expanded_c = Rc::clone(&expanded_c);
                let phase_c = Rc::clone(&phase_c);
                let active_c = Rc::clone(&active_c);
                glib::timeout_add_local(Duration::from_millis(85), move || {
                    let (Some(area), Some(win)) = (weak_eq.upgrade(), weak_win_eq.upgrade()) else {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    };
                    if !playing_c.get() || !expanded_c.get() || !win.is_visible() {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    }
                    phase_c.set(phase_c.get() + 0.55);
                    area.queue_draw();
                    glib::ControlFlow::Continue
                });
            })
        };

        let music_title = gtk::Label::new(None);
        music_title.add_css_class("ringo-notch-pill-title");
        music_title.set_xalign(0.0);
        music_title.set_ellipsize(pango::EllipsizeMode::End);
        music_title.set_max_width_chars(MARQUEE_WINDOW_CHARS as i32);
        music_box.append(&eq_area);
        music_box.append(&music_title);
        pill_row.append(&music_box);

        let full_track_text: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
        let marquee_offset: Rc<Cell<usize>> = Rc::new(Cell::new(0));
        let marquee_timer_active: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let ensure_marquee_timer: Rc<dyn Fn()> = {
            let weak_mt = music_title.downgrade();
            let weak_win_mq = window.downgrade();
            let full_c = Rc::clone(&full_track_text);
            let off_c = Rc::clone(&marquee_offset);
            let pl_c = Rc::clone(&eq_playing);
            let cfg_c = Rc::clone(&config);
            let active_c = Rc::clone(&marquee_timer_active);
            Rc::new(move || {
                if active_c.get() || !pl_c.get() {
                    return;
                }
                let do_now = cfg_c.borrow().is_feature_enabled("pillMarquee")
                    && full_c.borrow().chars().count() > MARQUEE_WINDOW_CHARS;
                if !do_now {
                    return;
                }
                let Some(win) = weak_win_mq.upgrade() else {
                    return;
                };
                if !win.is_visible() {
                    return;
                }
                active_c.set(true);
                let weak_mt = weak_mt.clone();
                let weak_win_mq = weak_win_mq.clone();
                let full_c = Rc::clone(&full_c);
                let off_c = Rc::clone(&off_c);
                let pl_c = Rc::clone(&pl_c);
                let cfg_c = Rc::clone(&cfg_c);
                let active_c = Rc::clone(&active_c);
                glib::timeout_add_local(Duration::from_millis(240), move || {
                    let (Some(mt), Some(win)) = (weak_mt.upgrade(), weak_win_mq.upgrade()) else {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    };
                    if !win.is_visible() {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    }
                    let full = full_c.borrow();
                    if full.is_empty() {
                        active_c.set(false);
                        return glib::ControlFlow::Break;
                    }
                    let do_marquee = pl_c.get()
                        && cfg_c.borrow().is_feature_enabled("pillMarquee")
                        && full.chars().count() > MARQUEE_WINDOW_CHARS;
                    if do_marquee {
                        let next = off_c.get().wrapping_add(1);
                        off_c.set(next);
                        let slice = marquee_slice(&full, next, MARQUEE_WINDOW_CHARS);
                        if mt.text().as_str() != slice {
                            mt.set_text(&slice);
                        }
                        glib::ControlFlow::Continue
                    } else {
                        off_c.set(0);
                        if mt.text().as_str() != full.as_str() {
                            mt.set_text(&full);
                        }
                        active_c.set(false);
                        glib::ControlFlow::Break
                    }
                });
            })
        };

        // Center zone: bold date & time between two expanding spacers.
        let spacer_l = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer_l.set_hexpand(true);
        pill_row.append(&spacer_l);

        let clock_lbl = gtk::Label::new(Some(&format_pill_clock(Local::now(), show_date_init)));
        clock_lbl.add_css_class("ringo-notch-pill-clock");
        clock_lbl.set_valign(gtk::Align::Center);
        pill_row.append(&clock_lbl);

        let spacer_r = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer_r.set_hexpand(true);
        pill_row.append(&spacer_r);

        // Right zone 1: battery (hidden unless showBattery & real battery present).
        let batt_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        batt_box.set_valign(gtk::Align::Center);
        batt_box.set_visible(false);
        let batt_icon = gtk::Image::from_icon_name("battery-good-symbolic");
        batt_icon.set_pixel_size(13);
        batt_icon.add_css_class("ringo-notch-pill-icon");
        let batt_lbl = gtk::Label::new(None);
        batt_lbl.add_css_class("ringo-notch-pill-batt-pct");
        batt_box.append(&batt_icon);
        batt_box.append(&batt_lbl);
        pill_row.append(&batt_box);

        // Right zone 2: notification bell + accent count (hidden when 0, expanded, or !notifPeek).
        let notif_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        notif_box.set_valign(gtk::Align::Center);
        notif_box.set_visible(false);
        let notif_icon = gtk::Image::from_icon_name("preferences-system-notifications-symbolic");
        notif_icon.set_pixel_size(13);
        notif_icon.add_css_class("ringo-notch-pill-icon");
        let notif_count_lbl = gtk::Label::new(Some("0"));
        notif_count_lbl.add_css_class("ringo-notch-pill-notif-count");
        notif_box.append(&notif_icon);
        notif_box.append(&notif_count_lbl);
        pill_row.append(&notif_box);

        // Right zone 3: privacy indicators (mic muted / mic active / camera active).
        let priv_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        priv_box.set_valign(gtk::Align::Center);
        priv_box.set_visible(false);
        let mic_priv = gtk::Image::from_icon_name("microphone-disabled-symbolic");
        mic_priv.set_pixel_size(13);
        mic_priv.add_css_class("ringo-notch-priv");
        mic_priv.set_visible(false);
        let cam_priv = gtk::Image::from_icon_name("camera-video-symbolic");
        cam_priv.set_pixel_size(13);
        cam_priv.add_css_class("ringo-notch-priv");
        cam_priv.add_css_class("priv-green");
        cam_priv.set_visible(false);
        priv_box.append(&mic_priv);
        priv_box.append(&cam_priv);
        pill_row.append(&priv_box);

        pill_btn.set_child(Some(&pill_row));
        island.append(&pill_btn);

        // --- Transient Notification Peek banner (430px wide) ---
        let peek_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        peek_box.set_valign(gtk::Align::Center);
        peek_box.set_visible(false);

        let peek_icon_bin = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        peek_icon_bin.add_css_class("ringo-notch-peek-iconbin");
        peek_icon_bin.set_halign(gtk::Align::Center);
        peek_icon_bin.set_valign(gtk::Align::Center);
        let peek_icon = gtk::Image::from_icon_name("preferences-system-notifications-symbolic");
        peek_icon.set_pixel_size(20);
        peek_icon.set_hexpand(true);
        peek_icon.set_halign(gtk::Align::Center);
        peek_icon.set_valign(gtk::Align::Center);
        peek_icon_bin.append(&peek_icon);

        let peek_text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        peek_text.set_hexpand(true);
        peek_text.set_valign(gtk::Align::Center);
        let peek_title = gtk::Label::new(None);
        peek_title.add_css_class("ringo-notch-pill-label");
        peek_title.set_xalign(0.0);
        peek_title.set_ellipsize(pango::EllipsizeMode::End);
        peek_title.set_max_width_chars(38);
        let peek_body = gtk::Label::new(None);
        peek_body.add_css_class("ringo-muted");
        peek_body.set_xalign(0.0);
        peek_body.set_ellipsize(pango::EllipsizeMode::End);
        peek_body.set_max_width_chars(46);
        peek_text.append(&peek_title);
        peek_text.append(&peek_body);

        peek_box.append(&peek_icon_bin);
        peek_box.append(&peek_text);
        island.append(&peek_box);

        let peek_hovered = Rc::new(Cell::new(false));
        let peek_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        {
            let hov = Rc::clone(&peek_hovered);
            let motion = gtk::EventControllerMotion::new();
            motion.connect_enter(move |_, _, _| hov.set(true));
            let hov_l = Rc::clone(&peek_hovered);
            motion.connect_leave(move |_| hov_l.set(false));
            island.add_controller(motion);
        }

        // --- Expanded Dynamic Island dashboard (hidden completely when collapsed!) ---
        let dash = gtk::Box::new(gtk::Orientation::Vertical, 12);
        dash.set_hexpand(true);
        dash.set_visible(false);

        let notifs: Rc<RefCell<VecDeque<NotificationItem>>> =
            Rc::new(RefCell::new(VecDeque::new()));
        let on_expand: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
        let on_collapse: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));

        let input_region = InputRegionTracker::new();
        let controls = NotchControls {
            window: window.clone(),
            wrap: wrap.clone(),
            island: island.clone(),
            blur_backdrop: blur_backdrop.clone(),
            dash: dash.clone(),
            peek_box: peek_box.clone(),
            notif_box: notif_box.clone(),
            notif_count_lbl: notif_count_lbl.clone(),
            expanded: Rc::clone(&expanded),
            peeking: Rc::clone(&peeking),
            peek_source: Rc::clone(&peek_source),
            notifs: Rc::clone(&notifs),
            config: Rc::clone(&config),
            on_expand: Rc::clone(&on_expand),
            on_collapse: Rc::clone(&on_collapse),
            input_region: input_region.clone(),
        };

        let header_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header_wrap.set_hexpand(true);
        header_wrap.set_valign(gtk::Align::Center);

        // Far-left permanent item: open the 2D All-Workspaces virtual desktop overview.
        let (ov_label, ov_icon_name, ov_tooltip) = overview_action_meta();
        let overview_btn = gtk::Button::new();
        overview_btn.set_has_frame(false);
        overview_btn.add_css_class("ringo-notch-header-btn");
        overview_btn.add_css_class("ringo-notch-overview-btn");
        let ov_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        ov_row.set_valign(gtk::Align::Center);
        let ov_ic = gtk::Image::from_icon_name(ov_icon_name);
        ov_ic.set_pixel_size(14);
        let ov_lbl = gtk::Label::new(Some(ov_label));
        ov_row.append(&ov_ic);
        ov_row.append(&ov_lbl);
        overview_btn.set_child(Some(&ov_row));
        overview_btn.set_tooltip_text(Some(ov_tooltip));
        {
            let ctl = controls.clone();
            let ipc_ov = ipc.clone();
            overview_btn.connect_clicked(move |_| {
                ctl.set_expanded(false);
                ipc_ov.send(overview_action_command());
            });
        }
        header_wrap.append(&overview_btn);

        // Permanent action item immediately to the left of the Notch tabs: open Spotlight's Apps view.
        let (apps_label, apps_icon_name, apps_tooltip) = apps_action_meta();
        let apps_btn = gtk::Button::new();
        apps_btn.set_has_frame(false);
        apps_btn.add_css_class("ringo-notch-header-btn");
        apps_btn.add_css_class("ringo-notch-apps-btn");
        let apps_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        apps_row.set_valign(gtk::Align::Center);
        let apps_ic = gtk::Image::from_icon_name(apps_icon_name);
        apps_ic.set_pixel_size(14);
        let apps_lbl = gtk::Label::new(Some(apps_label));
        apps_row.append(&apps_ic);
        apps_row.append(&apps_lbl);
        apps_btn.set_child(Some(&apps_row));
        apps_btn.set_tooltip_text(Some(apps_tooltip));
        {
            let ctl = controls.clone();
            let ipc_apps = ipc.clone();
            apps_btn.connect_clicked(move |_| {
                ctl.set_expanded(false);
                ipc_apps.send(apps_action_command());
            });
        }
        header_wrap.append(&apps_btn);

        let tab_scroll = gtk::ScrolledWindow::new();
        tab_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        tab_scroll.set_kinetic_scrolling(true);
        tab_scroll.set_overlay_scrolling(true);
        tab_scroll.set_hexpand(true);
        tab_scroll.set_propagate_natural_height(true);

        let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        tab_strip.add_css_class("ringo-notch-tab-strip");
        tab_scroll.set_child(Some(&tab_strip));
        header_wrap.append(&tab_scroll);

        // Power menu button (respects `showPowerButton`).
        let power_btn = gtk::MenuButton::new();
        power_btn.set_has_frame(false);
        power_btn.add_css_class("ringo-notch-header-btn");
        power_btn.add_css_class("ringo-notch-power-btn");
        let power_ic = gtk::Image::from_icon_name("system-shutdown-symbolic");
        power_ic.set_pixel_size(15);
        power_btn.set_child(Some(&power_ic));
        power_btn.set_tooltip_text(Some("電源メニュー"));
        power_btn.set_popover(Some(&build_power_popover(ipc.clone(), controls.clone())));
        power_btn.set_visible(show_power_init);
        header_wrap.append(&power_btn);

        // Settings gear button -> opens System Settings (Menu Bar / Notch panel).
        let settings_btn = gtk::Button::new();
        settings_btn.set_has_frame(false);
        settings_btn.add_css_class("ringo-notch-header-btn");
        let set_ic = gtk::Image::from_icon_name("preferences-system-symbolic");
        set_ic.set_pixel_size(15);
        settings_btn.set_child(Some(&set_ic));
        settings_btn.set_tooltip_text(Some("システム設定（メニューバー）を開く"));
        {
            let ctl = controls.clone();
            settings_btn.connect_clicked(move |_| {
                ctl.set_expanded(false);
                open_notch_settings();
            });
        }
        header_wrap.append(&settings_btn);
        dash.append(&header_wrap);

        // Content Stack (all NotchNux tab kinds registered; header shows configured `visible_tabs()`).
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(140);
        stack.set_vhomogeneous(false);
        {
            let ctl_tr = controls.clone();
            stack.connect_transition_running_notify(move |st| {
                if !st.is_transition_running() {
                    ctl_tr.sync_expanded_layout();
                }
            });
        }

        let active_tab_id: Rc<RefCell<String>> = Rc::new(RefCell::new({
            let vis = config.borrow().visible_tabs();
            resolve_initial_tab(&vis)
        }));
        let tab_btns: Rc<RefCell<Vec<(String, gtk::Button)>>> = Rc::new(RefCell::new(Vec::new()));
        let tab_notif_badge: Rc<RefCell<Option<gtk::Label>>> = Rc::new(RefCell::new(None));

        // 1. System / Control Tab (Graphical gauges + full Control Center parity + Liquid Glass sliders + Mirrored Tray).
        let sys_card = gtk::Box::new(gtk::Orientation::Vertical, 8);

        // Band 1: 3 graphical resource cards (CPU / RAM / GPU) with arc gauges & live sparklines.
        let metrics_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        metrics_row.set_homogeneous(true);
        let cpu_gauge = build_metric_gauge_tile("computer-symbolic", "CPU", "安定稼働");
        let mem_gauge = build_metric_gauge_tile("drive-harddisk-symbolic", "RAM", "-- GB");
        let gpu_gauge = build_metric_gauge_tile("video-display-symbolic", "GPU", "待機中");
        metrics_row.append(&cpu_gauge.card);
        metrics_row.append(&mem_gauge.card);
        metrics_row.append(&gpu_gauge.card);
        sys_card.append(&metrics_row);

        let init_snap = sysinfo::snapshot();

        // Band 2: 4x2 Bento quick-control grid covering all Control Center toggles & actions.
        let ctrl_grid = gtk::Grid::new();
        ctrl_grid.set_column_spacing(8);
        ctrl_grid.set_row_spacing(8);
        ctrl_grid.set_column_homogeneous(true);

        let wifi_tile = build_notch_split_control_tile(
            "Wi-Fi",
            "確認中…",
            "network-wireless-signal-excellent-symbolic",
            "Wi-Fi 設定を開く",
        );
        wifi_tile.main_btn.connect_clicked(|_| sysinfo::toggle_wifi());
        {
            let ctl_w = controls.clone();
            let rc = gtk::GestureClick::builder().button(3).build();
            rc.connect_pressed(move |_, _, _, _| {
                ctl_w.set_expanded(false);
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "wifi"]);
            });
            wifi_tile.main_btn.add_controller(rc);
        }
        {
            let ctl_wo = controls.clone();
            wifi_tile.open_btn.connect_clicked(move |_| {
                ctl_wo.set_expanded(false);
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "wifi"]);
            });
        }
        let wifi_open_btn = wifi_tile.open_btn.clone();

        let bt_tile = build_notch_control_tile("Bluetooth", "確認中…", "bluetooth-active-symbolic");
        bt_tile.btn.connect_clicked(|_| sysinfo::toggle_bluetooth());
        {
            let ctl_b = controls.clone();
            let rc = gtk::GestureClick::builder().button(3).build();
            rc.connect_pressed(move |_, _, _, _| {
                ctl_b.set_expanded(false);
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "bluetooth"]);
            });
            bt_tile.btn.add_controller(rc);
        }

        let airdrop_tile = build_notch_control_tile(
            "ファイル共有",
            "端末と送受信",
            "network-transmit-receive-symbolic",
        );
        {
            let ctl_ad = controls.clone();
            airdrop_tile.btn.connect_clicked(move |_| {
                ctl_ad.set_expanded(false);
                if !sysinfo::spawn_detached_app("airdrop-rs", &[]) {
                    sysinfo::spawn_detached_app("airdrop", &[]);
                }
            });
        }
        let airdrop_btn = airdrop_tile.btn.clone();

        let dnd_init = init_snap.dnd || sysinfo::is_dnd();
        let dnd_tile = build_notch_control_tile(
            "おやすみモード",
            if dnd_init { "オン" } else { "オフ" },
            "weather-clear-night-symbolic",
        );
        if dnd_init {
            dnd_tile.btn.add_css_class("active");
        }
        {
            let weak_dnd_clk = dnd_tile.downgrade();
            dnd_tile.btn.connect_clicked(move |_| {
                let on = sysinfo::toggle_dnd();
                weak_dnd_clk.set_state(
                    on,
                    "weather-clear-night-symbolic",
                    if on { "オン" } else { "オフ" },
                );
            });
        }

        let nl_tile = build_notch_control_tile(
            "Night Shift",
            if init_snap.night_light { "オン" } else { "オフ" },
            "night-light-symbolic",
        );
        if init_snap.night_light {
            nl_tile.btn.add_css_class("active");
        }
        nl_tile.btn.connect_clicked(|_| sysinfo::toggle_night_light());

        let tiling_tile = build_notch_control_tile(
            "タイリングモード",
            if ctrl_cfg.initial_tiling_mode { "オン" } else { "オフ" },
            "view-grid-symbolic",
        );
        tiling_tile
            .btn
            .set_tooltip_text(Some("タイリングウィンドウモード (右クリックで設定)"));
        let tiling_mode_active = Rc::new(Cell::new(ctrl_cfg.initial_tiling_mode));
        {
            let active_flag = Rc::clone(&tiling_mode_active);
            let on_tm = Rc::clone(&ctrl_cfg.on_tiling_mode);
            let weak_tm = tiling_tile.downgrade();
            tiling_tile.btn.connect_clicked(move |_| {
                let next = !active_flag.get();
                active_flag.set(next);
                weak_tm.set_state(
                    next,
                    "view-grid-symbolic",
                    if next { "オン" } else { "オフ" },
                );
                on_tm(next);
            });
        }
        {
            let ctl_tm = controls.clone();
            let rc = gtk::GestureClick::builder().button(3).build();
            rc.connect_pressed(move |_, _, _, _| {
                ctl_tm.set_expanded(false);
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "desktop"]);
            });
            tiling_tile.btn.add_controller(rc);
        }

        let ss_tile = build_notch_control_tile(
            "スクリーンショット",
            "画面を撮影",
            "camera-photo-symbolic",
        );
        {
            let ctl_ss = controls.clone();
            let ipc_ss = ipc.clone();
            ss_tile.btn.connect_clicked(move |_| {
                ctl_ss.set_expanded(false);
                ipc_ss.send(CompositorCommand::TriggerScreenshot {
                    mode: ScreenshotMode::Full,
                });
            });
        }
        let ss_btn = ss_tile.btn.clone();

        let lock_tile = build_notch_control_tile(
            "画面をロック",
            "Super+Ctrl+L",
            "system-lock-screen-symbolic",
        );
        lock_tile
            .btn
            .set_tooltip_text(Some("画面をロック (Super+Ctrl+L)"));
        {
            let ctl_lk = controls.clone();
            let ipc_lk = ipc.clone();
            lock_tile.btn.connect_clicked(move |_| {
                ctl_lk.set_expanded(false);
                ipc_lk.send(CompositorCommand::LockScreen);
            });
        }
        let lock_btn = lock_tile.btn.clone();

        ctrl_grid.attach(&wifi_tile.container, 0, 0, 1, 1);
        ctrl_grid.attach(&bt_tile.btn, 1, 0, 1, 1);
        ctrl_grid.attach(&airdrop_tile.btn, 2, 0, 1, 1);
        ctrl_grid.attach(&dnd_tile.btn, 3, 0, 1, 1);
        ctrl_grid.attach(&nl_tile.btn, 0, 1, 1, 1);
        ctrl_grid.attach(&tiling_tile.btn, 1, 1, 1, 1);
        ctrl_grid.attach(&ss_tile.btn, 2, 1, 1, 1);
        ctrl_grid.attach(&lock_tile.btn, 3, 1, 1, 1);
        sys_card.append(&ctrl_grid);

        // Band 3: Graphical volume, microphone input & (auto-shown) brightness slider pills.
        let sliders_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        sliders_row.set_homogeneous(true);

        let (vol_pill, vol_mute_btn, vol_scale, vol_val_lbl, vol_syncing) =
            build_audio_slider_pill(
                init_snap.audio_out.volume,
                init_snap.audio_out.muted,
                volume_icon_name(init_snap.audio_out.volume, init_snap.audio_out.muted),
                "サウンド: 消音を切り替え",
                || sysinfo::toggle_sink_mute(),
                |v| sysinfo::set_sink_volume(v),
            );
        sliders_row.append(&vol_pill);

        let (mic_pill, mic_mute_btn, mic_scale, mic_val_lbl, mic_syncing) =
            build_audio_slider_pill(
                init_snap.audio_in.volume,
                init_snap.audio_in.muted,
                mic_icon_name(init_snap.audio_in.muted),
                "マイク入力: 消音を切り替え",
                || sysinfo::toggle_source_mute(),
                |v| sysinfo::set_source_volume(v),
            );
        sliders_row.append(&mic_pill);

        let br_pill = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        br_pill.add_css_class("ringo-notch-slider-pill");
        br_pill.set_hexpand(true);
        br_pill.set_tooltip_text(Some("ディスプレイの輝度"));
        br_pill.set_visible(false);
        let br_icon_badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        br_icon_badge.add_css_class("ringo-notch-slider-icon-badge");
        br_icon_badge.set_halign(gtk::Align::Center);
        br_icon_badge.set_valign(gtk::Align::Center);
        let br_ic = gtk::Image::from_icon_name("display-brightness-symbolic");
        br_ic.set_pixel_size(15);
        br_ic.set_hexpand(true);
        br_ic.set_vexpand(true);
        br_ic.set_halign(gtk::Align::Center);
        br_ic.set_valign(gtk::Align::Center);
        br_icon_badge.append(&br_ic);

        let br_val_lbl = gtk::Label::new(Some("100%"));
        br_val_lbl.add_css_class("ringo-notch-slider-val");
        br_val_lbl.set_xalign(1.0);

        let br_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.05, 1.0, 0.02);
        br_scale.add_css_class("ringo-notch-slider");
        br_scale.set_draw_value(false);
        br_scale.set_value(1.0);
        br_scale.set_hexpand(true);
        let br_syncing = Rc::new(Cell::new(false));
        {
            let sync_f = Rc::clone(&br_syncing);
            let weak_lbl = br_val_lbl.downgrade();
            br_scale.connect_value_changed(move |s| {
                let v = s.value();
                if let Some(lbl) = weak_lbl.upgrade() {
                    lbl.set_text(&format!("{}%", (v * 100.0).round() as i32));
                }
                if !sync_f.get() {
                    sysinfo::set_brightness(v);
                }
            });
        }
        br_pill.append(&br_icon_badge);
        br_pill.append(&br_scale);
        br_pill.append(&br_val_lbl);
        sliders_row.append(&br_pill);
        sys_card.append(&sliders_row);

        // Band 4: 2-column row — Left: Appearance selector (ライト / ダーク / 自動), Right: Now Playing card.
        let bottom_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bottom_row.set_homogeneous(true);

        let appearance_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        appearance_card.add_css_class("ringo-notch-cc-card");
        appearance_card.set_hexpand(true);
        let app_hdr = gtk::Label::new(Some("外観"));
        app_hdr.add_css_class("ringo-notch-section-label");
        app_hdr.set_xalign(0.0);
        appearance_card.append(&app_hdr);

        let app_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        app_box.set_homogeneous(true);
        let light_btn = build_notch_appearance_btn("ライト", "weather-clear-symbolic");
        let dark_btn = build_notch_appearance_btn("ダーク", "weather-clear-night-symbolic");
        let auto_btn = build_notch_appearance_btn("自動", "preferences-desktop-theme-symbolic");
        for (btn, mode, auto) in [
            (&light_btn, AppearanceMode::Light, false),
            (&dark_btn, AppearanceMode::Dark, false),
            (&auto_btn, AppearanceMode::Light, true),
        ] {
            let lb = light_btn.clone();
            let db = dark_btn.clone();
            let ab = auto_btn.clone();
            let on_app = Rc::clone(&ctrl_cfg.on_appearance);
            btn.connect_clicked(move |_| {
                apply_appearance_classes(&lb, &db, &ab, mode, auto);
                on_app(mode, auto);
            });
        }
        app_box.append(&light_btn);
        app_box.append(&dark_btn);
        app_box.append(&auto_btn);
        appearance_card.append(&app_box);
        bottom_row.append(&appearance_card);

        let ctrl_np_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        ctrl_np_card.add_css_class("ringo-notch-cc-card");
        ctrl_np_card.set_hexpand(true);
        let np_hdr = gtk::Label::new(Some("再生中"));
        np_hdr.add_css_class("ringo-notch-section-label");
        np_hdr.set_xalign(0.0);
        ctrl_np_card.append(&np_hdr);

        let ctrl_np_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        ctrl_np_row.set_valign(gtk::Align::Center);
        let ctrl_np_art_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        ctrl_np_art_box.add_css_class("ringo-notch-np-art");
        ctrl_np_art_box.set_halign(gtk::Align::Center);
        ctrl_np_art_box.set_valign(gtk::Align::Center);
        let ctrl_np_art = gtk::Image::from_icon_name("audio-x-generic-symbolic");
        ctrl_np_art.set_pixel_size(32);
        ctrl_np_art.set_hexpand(true);
        ctrl_np_art.set_vexpand(true);
        ctrl_np_art.set_halign(gtk::Align::Center);
        ctrl_np_art.set_valign(gtk::Align::Center);
        ctrl_np_art_box.append(&ctrl_np_art);

        let ctrl_np_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        ctrl_np_col.set_hexpand(true);
        ctrl_np_col.set_valign(gtk::Align::Center);
        let ctrl_np_title = gtk::Label::new(Some("再生中のメディアなし"));
        ctrl_np_title.add_css_class("ringo-notch-ctrl-title");
        ctrl_np_title.set_xalign(0.0);
        ctrl_np_title.set_ellipsize(pango::EllipsizeMode::End);
        ctrl_np_title.set_max_width_chars(18);
        let ctrl_np_sub = gtk::Label::new(Some("メディア"));
        ctrl_np_sub.add_css_class("ringo-notch-ctrl-sub");
        ctrl_np_sub.set_xalign(0.0);
        ctrl_np_sub.set_ellipsize(pango::EllipsizeMode::End);
        ctrl_np_sub.set_max_width_chars(18);
        ctrl_np_col.append(&ctrl_np_title);
        ctrl_np_col.append(&ctrl_np_sub);

        let ctrl_np_btns = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        ctrl_np_btns.set_valign(gtk::Align::Center);
        let ctrl_np_prev = gtk::Button::from_icon_name("media-skip-backward-symbolic");
        ctrl_np_prev.set_has_frame(false);
        ctrl_np_prev.add_css_class("ringo-notch-np-btn");
        ctrl_np_prev.set_tooltip_text(Some("前の曲"));
        ctrl_np_prev.connect_clicked(|_| sysinfo::media_control(MediaCmd::Previous));
        let ctrl_np_play = gtk::Button::from_icon_name("media-playback-start-symbolic");
        ctrl_np_play.set_has_frame(false);
        ctrl_np_play.add_css_class("ringo-notch-np-btn");
        ctrl_np_play.set_tooltip_text(Some("再生 / 一時停止"));
        ctrl_np_play.connect_clicked(|_| sysinfo::media_control(MediaCmd::PlayPause));
        let ctrl_np_next = gtk::Button::from_icon_name("media-skip-forward-symbolic");
        ctrl_np_next.set_has_frame(false);
        ctrl_np_next.add_css_class("ringo-notch-np-btn");
        ctrl_np_next.set_tooltip_text(Some("次の曲"));
        ctrl_np_next.connect_clicked(|_| sysinfo::media_control(MediaCmd::Next));
        ctrl_np_btns.append(&ctrl_np_prev);
        ctrl_np_btns.append(&ctrl_np_play);
        ctrl_np_btns.append(&ctrl_np_next);

        ctrl_np_row.append(&ctrl_np_art_box);
        ctrl_np_row.append(&ctrl_np_col);
        ctrl_np_row.append(&ctrl_np_btns);
        ctrl_np_card.append(&ctrl_np_row);
        bottom_row.append(&ctrl_np_card);
        sys_card.append(&bottom_row);

        let mirror_tray_wrap = gtk::Box::new(gtk::Orientation::Vertical, 4);
        mirror_tray_wrap.add_css_class("ringo-notch-card");
        mirror_tray_wrap.set_visible(false);
        let mirror_tray_hdr = gtk::Label::new(Some("トレイインジケーター"));
        mirror_tray_hdr.add_css_class("ringo-muted");
        mirror_tray_hdr.set_xalign(0.0);
        let mirror_tray_flow = gtk::FlowBox::new();
        mirror_tray_flow.add_css_class("ringo-notch-tray-flow");
        mirror_tray_flow.set_selection_mode(gtk::SelectionMode::None);
        mirror_tray_flow.set_activate_on_single_click(false);
        mirror_tray_flow.set_homogeneous(false);
        mirror_tray_flow.set_row_spacing(6);
        mirror_tray_flow.set_column_spacing(6);
        mirror_tray_flow.set_min_children_per_line(1);
        mirror_tray_flow.set_max_children_per_line(18);
        mirror_tray_flow.set_halign(gtk::Align::Fill);
        mirror_tray_flow.set_hexpand(true);
        mirror_tray_wrap.append(&mirror_tray_hdr);
        mirror_tray_wrap.append(&mirror_tray_flow);
        sys_card.append(&mirror_tray_wrap);

        let mirror_popovers: Rc<RefCell<Vec<gtk::Popover>>> = Rc::new(RefCell::new(Vec::new()));
        let rebuild_mirror_tray: Rc<dyn Fn() -> bool> = {
            let wrap_m = mirror_tray_wrap.clone();
            let flow_m = mirror_tray_flow.clone();
            let pops_m = Rc::clone(&mirror_popovers);
            let ctl_m = controls.clone();
            Rc::new(move || {
                // Keep open popovers alive while user interacts with them.
                if pops_m.borrow().iter().any(|p| p.is_visible()) {
                    return false;
                }
                for pop in pops_m.borrow_mut().drain(..) {
                    pop.unparent();
                }
                while let Some(c) = flow_m.first_child() {
                    flow_m.remove(&c);
                }

                let items = tray::snapshot_items();
                let custom = tray::snapshot_custom_icons();
                for it in &items {
                    let (btn, pop) = tray::build_mirrored_tray_button(it, &custom);
                    let cell = gtk::FlowBoxChild::new();
                    cell.set_focusable(false);
                    cell.set_child(Some(&btn));
                    flow_m.append(&cell);
                    pops_m.borrow_mut().push(pop);
                }
                wrap_m.set_visible(!items.is_empty());
                ctl_m.sync_expanded_layout();
                true
            })
        };
        let _ = rebuild_mirror_tray();
        stack.add_named(&sys_card, Some("system"));

        // 2. Notifications Tab.
        let notif_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        notif_card.add_css_class("ringo-notch-card");
        let notif_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let notif_hdr_lbl = gtk::Label::new(Some("最近の通知"));
        notif_hdr_lbl.add_css_class("ringo-notch-pill-label");
        notif_hdr_lbl.set_xalign(0.0);
        notif_hdr_lbl.set_hexpand(true);
        let clear_notifs_btn = gtk::Button::with_label("すべて消去");
        clear_notifs_btn.set_has_frame(false);
        clear_notifs_btn.add_css_class("ringo-notch-tab");
        notif_hdr.append(&notif_hdr_lbl);
        notif_hdr.append(&clear_notifs_btn);
        notif_card.append(&notif_hdr);

        let notif_scroll = gtk::ScrolledWindow::new();
        notif_scroll.set_max_content_height(notification_scroll_max_height(init_h));
        notif_scroll.set_propagate_natural_height(true);
        notif_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        notif_scroll.set_kinetic_scrolling(true);
        notif_scroll.set_overlay_scrolling(true);
        let notif_list = gtk::Box::new(gtk::Orientation::Vertical, 6);
        notif_scroll.set_child(Some(&notif_list));
        notif_card.append(&notif_scroll);
        stack.add_named(&notif_card, Some("notifications"));

        {
            let notifs_c = Rc::clone(&notifs);
            let nl_c = notif_list.clone();
            let ctl_c = controls.clone();
            let tb_c = Rc::clone(&tab_notif_badge);
            clear_notifs_btn.connect_clicked(move |_| {
                notifs_c.borrow_mut().clear();
                populate_notch_notifs(&nl_c, &notifs_c, &ctl_c, &tb_c);
            });
        }

        // 3. Calendar, Weather & Clock Tab (Japanese date + live clock + World Clock + Weather + monthly grid + GOA Agenda).
        let cal_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        cal_card.add_css_class("ringo-notch-card");
        let cal_top = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        let cal_left = gtk::Box::new(gtk::Orientation::Vertical, 6);
        cal_left.set_hexpand(true);
        cal_left.set_valign(gtk::Align::Center);
        let date_lbl = gtk::Label::new(None);
        date_lbl.add_css_class("ringo-muted");
        date_lbl.set_xalign(0.0);
        let big_clock = gtk::Label::new(None);
        big_clock.add_css_class("ringo-widget-value");
        big_clock.set_xalign(0.0);
        let world_row = gtk::Label::new(None);
        world_row.add_css_class("ringo-muted");
        world_row.set_xalign(0.0);
        world_row.set_wrap(true);
        cal_left.append(&date_lbl);
        cal_left.append(&big_clock);
        cal_left.append(&world_row);

        let cal_weather_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        cal_weather_box.add_css_class("ringo-notch-cal-weather");
        cal_weather_box.set_valign(gtk::Align::Center);

        let weather_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        weather_hdr.set_valign(gtk::Align::Center);
        let weather_icon = gtk::Image::from_icon_name("weather-few-clouds-symbolic");
        weather_icon.set_pixel_size(34);
        weather_icon.add_css_class("ringo-notch-weather-icon");
        let weather_temp = gtk::Label::new(Some("--°"));
        weather_temp.add_css_class("ringo-notch-weather-temp");
        weather_temp.set_xalign(0.0);
        let weather_loc_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        weather_loc_col.set_hexpand(true);
        weather_loc_col.set_valign(gtk::Align::Center);
        let weather_loc_init = config.borrow().weather_location();
        let weather_city = gtk::Label::new(Some(&weather_loc_init.name));
        weather_city.add_css_class("ringo-notch-pill-label");
        weather_city.set_xalign(0.0);
        let weather_desc = gtk::Label::new(Some("天気を取得中…"));
        weather_desc.add_css_class("ringo-muted");
        weather_desc.set_xalign(0.0);
        weather_desc.set_ellipsize(pango::EllipsizeMode::End);
        weather_loc_col.append(&weather_city);
        weather_loc_col.append(&weather_desc);
        let weather_refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
        weather_refresh.set_has_frame(false);
        weather_refresh.add_css_class("ringo-notch-weather-refresh");
        weather_refresh.set_valign(gtk::Align::Start);
        weather_refresh.set_tooltip_text(Some("天気を更新"));
        weather_hdr.append(&weather_icon);
        weather_hdr.append(&weather_temp);
        weather_hdr.append(&weather_loc_col);
        weather_hdr.append(&weather_refresh);

        let weather_range_lbl = gtk::Label::new(None);
        weather_range_lbl.add_css_class("ringo-notch-weather-meta");
        weather_range_lbl.set_xalign(0.0);
        weather_range_lbl.set_visible(false);
        let weather_detail_lbl = gtk::Label::new(None);
        weather_detail_lbl.add_css_class("ringo-notch-weather-meta");
        weather_detail_lbl.set_xalign(0.0);
        weather_detail_lbl.set_visible(false);

        cal_weather_box.append(&weather_hdr);
        cal_weather_box.append(&weather_range_lbl);
        cal_weather_box.append(&weather_detail_lbl);

        let weather_fetch_gen = Rc::new(Cell::new(0u64));
        let weather_loaded = Rc::new(Cell::new(false));
        let last_weather_attempt: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
        let spawn_weather_fetch: Rc<dyn Fn()> = {
            let wc = weather_city.downgrade();
            let wt = weather_temp.downgrade();
            let wd = weather_desc.downgrade();
            let wi = weather_icon.downgrade();
            let wr = weather_range_lbl.downgrade();
            let wdet = weather_detail_lbl.downgrade();
            let wgen = Rc::clone(&weather_fetch_gen);
            let wl = Rc::clone(&weather_loaded);
            let last_att = Rc::clone(&last_weather_attempt);
            let cfg_wf = Rc::clone(&config);
            Rc::new(move || {
                let loc = cfg_wf.borrow().weather_location();
                if let Some(cl) = wc.upgrade() {
                    cl.set_text(&loc.name);
                }
                let my_gen = wgen.get().wrapping_add(1);
                wgen.set(my_gen);
                last_att.set(Some(Instant::now()));
                let (tx, rx) = mpsc::channel::<Option<WeatherSnapshot>>();
                if std::thread::Builder::new()
                    .name("ringo-notch-weather".to_string())
                    .spawn(move || {
                        let _ = tx.send(fetch_weather_detail(&loc));
                    })
                    .is_err()
                {
                    return;
                }
                let wc_c = wc.clone();
                let wt_c = wt.clone();
                let wd_c = wd.clone();
                let wi_c = wi.clone();
                let wr_c = wr.clone();
                let wdet_c = wdet.clone();
                let wgen_poll = Rc::clone(&wgen);
                let wl_poll = Rc::clone(&wl);
                glib::timeout_add_local(Duration::from_millis(400), move || {
                    if wgen_poll.get() != my_gen {
                        return glib::ControlFlow::Break;
                    }
                    let (Some(cl), Some(tl), Some(dl), Some(ic), Some(rl), Some(detl)) = (
                        wc_c.upgrade(),
                        wt_c.upgrade(),
                        wd_c.upgrade(),
                        wi_c.upgrade(),
                        wr_c.upgrade(),
                        wdet_c.upgrade(),
                    ) else {
                        return glib::ControlFlow::Break;
                    };
                    match rx.try_recv() {
                        Ok(Some(w)) => {
                            cl.set_text(&w.city);
                            tl.set_text(&w.temp_text());
                            dl.set_text(&w.description);
                            ic.set_icon_name(Some(&w.icon_name));
                            let range = w.range_summary();
                            rl.set_text(&range);
                            rl.set_visible(!range.is_empty());
                            let detail = w.detail_summary();
                            detl.set_text(&detail);
                            detl.set_visible(!detail.is_empty());
                            wl_poll.set(true);
                            glib::ControlFlow::Break
                        }
                        Ok(None) => {
                            dl.set_text("オフライン");
                            wl_poll.set(false);
                            glib::ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    }
                });
            })
        };
        {
            let f = Rc::clone(&spawn_weather_fetch);
            let wd = weather_desc.downgrade();
            weather_refresh.connect_clicked(move |_| {
                if let Some(dl) = wd.upgrade() {
                    dl.set_text("天気を取得中…");
                }
                f();
            });
        }
        spawn_weather_fetch();
        {
            let f = Rc::clone(&spawn_weather_fetch);
            let wt = weather_temp.downgrade();
            let cfg_w = Rc::clone(&config);
            glib::timeout_add_seconds_local(900, move || {
                if wt.upgrade().is_none() {
                    return glib::ControlFlow::Break;
                }
                if cfg_w.borrow().is_feature_enabled("weatherAutoRefresh") {
                    f();
                }
                glib::ControlFlow::Continue
            });
        }
        let maybe_retry_weather: Rc<dyn Fn()> = {
            let f = Rc::clone(&spawn_weather_fetch);
            let wl = Rc::clone(&weather_loaded);
            let last_att = Rc::clone(&last_weather_attempt);
            let cfg_w = Rc::clone(&config);
            Rc::new(move || {
                if !wl.get()
                    && cfg_w.borrow().is_feature_enabled("weatherAutoRefresh")
                    && last_att
                        .get()
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                {
                    f();
                }
            })
        };

        let now_init = Local::now();
        let cal_ymd = Rc::new(Cell::new((now_init.year(), now_init.month(), now_init.day())));
        let cal_grid_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        cal_grid_slot.set_valign(gtk::Align::Center);
        cal_grid_slot.append(&build_calendar_grid(
            now_init.year(),
            now_init.month(),
            now_init.day(),
        ));
        cal_top.append(&cal_left);
        cal_top.append(&cal_weather_box);
        cal_top.append(&cal_grid_slot);
        cal_card.append(&cal_top);

        let open_cal_btn = gtk::Button::with_label("Google カレンダーを開く");
        open_cal_btn.set_has_frame(false);
        open_cal_btn.set_halign(gtk::Align::Start);
        open_cal_btn.add_css_class("ringo-notch-tab");
        open_cal_btn.connect_clicked(|_| {
            if !sysinfo::spawn_detached_app("google-calendar", &[]) {
                sysinfo::spawn_detached_app("gtk-launch", &["org.nixos.GoogleCalendar"]);
            }
        });
        cal_card.append(&open_cal_btn);

        let agenda_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        agenda_box.set_visible(false);
        cal_card.append(&agenda_box);

        let calendar_store = Some(calendar_store);
        let cal_sync_active = Rc::new(Cell::new(false));
        let populate_agenda: Rc<dyn Fn()> = {
            let ab = agenda_box.clone();
            let store_opt = calendar_store.clone();
            let active_c = Rc::clone(&cal_sync_active);
            Rc::new(move || {
                while let Some(c) = ab.first_child() {
                    ab.remove(&c);
                }
                if !active_c.get() {
                    ab.set_visible(false);
                    return;
                }
                let Some(ref store) = store_opt else {
                    ab.set_visible(false);
                    return;
                };
                let events = store.collect_events(7, None);
                if events.is_empty() {
                    let msg = match store.sync_state() {
                        CalendarSyncState::Loading => "Google カレンダーと同期中…",
                        CalendarSyncState::NoGoogleAccount => {
                            "Google アカウント未連携（設定→オンラインアカウント）"
                        }
                        CalendarSyncState::CalendarDisabled => {
                            "カレンダー同期が無効です（設定→オンラインアカウント）"
                        }
                        CalendarSyncState::AttentionNeeded => {
                            "Google アカウントの再認証が必要です"
                        }
                        CalendarSyncState::GoaUnavailable => {
                            "オンラインアカウントサービスが利用できません"
                        }
                        CalendarSyncState::Error(_) => "Google カレンダーを取得できませんでした",
                        CalendarSyncState::Synced { .. } => "直近の予定はありません",
                    };
                    let empty = gtk::Label::new(Some(msg));
                    empty.add_css_class("ringo-muted");
                    empty.set_xalign(0.0);
                    ab.append(&empty);
                } else {
                    let hdr = gtk::Label::new(Some("今後の予定"));
                    hdr.add_css_class("ringo-notch-pill-label");
                    hdr.set_xalign(0.0);
                    ab.append(&hdr);
                    for ev in events.iter().take(4) {
                        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                        row.add_css_class("ringo-notch-cal-event");
                        let when = if ev.all_day {
                            format!("{}/{} 終日", ev.start.month(), ev.start.day())
                        } else {
                            format!(
                                "{}/{} {}",
                                ev.start.month(),
                                ev.start.day(),
                                format_event_time(ev.start)
                            )
                        };
                        let t_lbl = gtk::Label::new(Some(&when));
                        t_lbl.add_css_class("ringo-muted");
                        let title = gtk::Label::new(Some(&ev.title));
                        title.add_css_class("ringo-notch-pill-label");
                        title.set_hexpand(true);
                        title.set_xalign(0.0);
                        title.set_ellipsize(pango::EllipsizeMode::End);
                        row.append(&t_lbl);
                        row.append(&title);
                        ab.append(&row);
                    }
                }
                ab.set_visible(true);
            })
        };
        let calendar_listener_id = calendar_store.as_ref().map(|store| {
            let pop = Rc::clone(&populate_agenda);
            store.subscribe(move || pop())
        });
        let sync_calendar_mode: Rc<dyn Fn(bool)> = {
            let active_c = Rc::clone(&cal_sync_active);
            let store_opt = calendar_store.clone();
            let pop = Rc::clone(&populate_agenda);
            Rc::new(move |enabled: bool| {
                let was = active_c.get();
                active_c.set(enabled);
                if enabled && !was {
                    if let Some(ref store) = store_opt {
                        store.ensure_initialized();
                    }
                }
                pop();
            })
        };
        sync_calendar_mode(config.borrow().is_feature_enabled("calendarSync"));
        stack.add_named(&cal_card, Some("calendar"));

        let switch_to_tab: Rc<dyn Fn(&str)> = {
            let st_c = stack.clone();
            let btns_c = Rc::clone(&tab_btns);
            let cur_c = Rc::clone(&active_tab_id);
            let rm_c = Rc::clone(&rebuild_mirror_tray);
            let rw_c = Rc::clone(&maybe_retry_weather);
            let ctl_sw = controls.clone();
            Rc::new(move |target_id: &str| {
                *cur_c.borrow_mut() = target_id.to_string();
                st_c.set_visible_child_name(target_id);
                for (tid, tb) in btns_c.borrow().iter() {
                    if tid == target_id {
                        tb.add_css_class("active");
                    } else {
                        tb.remove_css_class("active");
                    }
                }
                if target_id == "system" {
                    let _ = rm_c();
                } else if target_id == "calendar" {
                    rw_c();
                }
                ctl_sw.sync_expanded_layout();
            })
        };

        {
            let rm_e = Rc::clone(&rebuild_mirror_tray);
            let rw_e = Rc::clone(&maybe_retry_weather);
            let cur_e = Rc::clone(&active_tab_id);
            *on_expand.borrow_mut() = Some(Rc::new(move || {
                match cur_e.borrow().as_str() {
                    "system" => {
                        let _ = rm_e();
                    }
                    "calendar" => rw_e(),
                    _ => {}
                }
            }));
        }

        {
            let st_r = stack.clone();
            let btns_r = Rc::clone(&tab_btns);
            let cur_r = Rc::clone(&active_tab_id);
            let cfg_r = Rc::clone(&config);
            *on_collapse.borrow_mut() = Some(Rc::new(move || {
                let mut vis = cfg_r.borrow().visible_tabs();
                if vis.is_empty() {
                    vis.push(INITIAL_TAB_ID.to_string());
                }
                let target = resolve_initial_tab(&vis);
                *cur_r.borrow_mut() = target.clone();
                st_r.set_visible_child_full(&target, gtk::StackTransitionType::None);
                for (tid, tb) in btns_r.borrow().iter() {
                    if tid == &target {
                        tb.add_css_class("active");
                    } else {
                        tb.remove_css_class("active");
                    }
                }
            }));
        }

        dash.append(&stack);
        island.append(&dash);
        island_overlay.set_child(Some(&blur_backdrop));
        island_overlay.add_overlay(&island);
        island_overlay.set_measure_overlay(&island, true);
        wrap.append(&island_overlay);
        window.set_child(Some(&wrap));

        // Build tab strip from `~/.config/notchnux/config.json` visible_tabs().
        let rebuild_tabs: Rc<dyn Fn(&ConfigStore)> = {
            let strip = tab_strip.clone();
            let btns = Rc::clone(&tab_btns);
            let cur = Rc::clone(&active_tab_id);
            let sw = Rc::clone(&switch_to_tab);
            let badge_slot = Rc::clone(&tab_notif_badge);
            let notifs_c = Rc::clone(&notifs);
            let st_c = stack.clone();
            let exp_rt = Rc::clone(&expanded);
            Rc::new(move |cfg: &ConfigStore| {
                while let Some(c) = strip.first_child() {
                    strip.remove(&c);
                }
                btns.borrow_mut().clear();
                *badge_slot.borrow_mut() = None;

                let mut visible = cfg.visible_tabs();
                if visible.is_empty() {
                    visible.push(INITIAL_TAB_ID.to_string());
                }
                let mut current = cur.borrow().clone();
                if !exp_rt.get() || !visible.iter().any(|t| t == &current) {
                    current = resolve_initial_tab(&visible);
                    *cur.borrow_mut() = current.clone();
                }

                let notif_count = notifs_c.borrow().len();
                for tab_id in visible {
                    let (label_txt, icon_name) = tab_meta(&tab_id);
                    let btn = gtk::Button::new();
                    btn.set_has_frame(false);
                    btn.add_css_class("ringo-notch-tab");
                    if tab_id == current {
                        btn.add_css_class("active");
                    }
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    let ic = gtk::Image::from_icon_name(icon_name);
                    ic.set_pixel_size(12);
                    let lbl = gtk::Label::new(Some(label_txt));
                    row.append(&ic);
                    row.append(&lbl);
                    if tab_id == "notifications" {
                        let b = gtk::Label::new(Some(&if notif_count > 99 {
                            "99+".to_string()
                        } else {
                            notif_count.to_string()
                        }));
                        b.add_css_class("ringo-notch-tab-count");
                        b.set_visible(notif_count > 0);
                        row.append(&b);
                        *badge_slot.borrow_mut() = Some(b);
                    }
                    btn.set_child(Some(&row));

                    let sw_btn = Rc::clone(&sw);
                    let id_owned = tab_id.clone();
                    btn.connect_clicked(move |_| sw_btn(&id_owned));
                    strip.append(&btn);
                    btns.borrow_mut().push((tab_id, btn));
                }
                st_c.set_visible_child_full(&current, gtk::StackTransitionType::None);
            })
        };
        rebuild_tabs(&config.borrow());
        populate_notch_notifs(&notif_list, &notifs, &controls, &tab_notif_badge);

        // Clicking the pill toggles expanded dashboard.
        {
            let ctl = controls.clone();
            pill_btn.connect_clicked(move |_| {
                ctl.set_expanded(!ctl.expanded.get());
            });
        }

        // Clicking the peek banner opens the Notifications tab directly.
        {
            let click = gtk::GestureClick::builder().button(1).build();
            let ctl = controls.clone();
            let sw = Rc::clone(&switch_to_tab);
            click.connect_pressed(move |_, _, _, _| {
                sw("notifications");
                ctl.set_expanded(true);
            });
            peek_box.add_controller(click);
        }

        // Scroll (horizontal or vertical) on collapsed pill switches workspaces when `topScroll` is enabled.
        {
            let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
            let cfg_sc = Rc::clone(&config);
            let exp_sc = Rc::clone(&expanded);
            let ipc_sc = ipc.clone();
            let acc = Rc::new(Cell::new(0.0_f64));
            scroll.connect_scroll(move |_, dx, dy| {
                if !exp_sc.get() && cfg_sc.borrow().is_feature_enabled("topScroll") {
                    let delta = if dx.abs() > dy.abs() { dx } else { dy };
                    let next = acc.get() + delta;
                    if next >= 0.85 {
                        acc.set(0.0);
                        ipc_sc.send(CompositorCommand::StepWorkspace(1));
                    } else if next <= -0.85 {
                        acc.set(0.0);
                        ipc_sc.send(CompositorCommand::StepWorkspace(-1));
                    } else {
                        acc.set(next);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            island.add_controller(scroll);
        }

        // Escape key collapses expanded Notch smoothly.
        {
            let key_ctrl = gtk::EventControllerKey::new();
            let ctl = controls.clone();
            key_ctrl.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape && ctl.expanded.get() {
                    ctl.set_expanded(false);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            window.add_controller(key_ctrl);
        }

        // Keep Wayland input region tightly fitted to the visible dark island across map,
        // unmap/remap, compositor configure layout changes, and island size allocations.
        {
            let isl_m = island.downgrade();
            let ir_m = input_region.clone();
            window.connect_map(move |win| {
                if let Some(isl) = isl_m.upgrade() {
                    ir_m.attach_to_surface(win, &isl);
                }
            });
            let ir_u = input_region.clone();
            window.connect_unmap(move |_| {
                ir_u.detach_from_surface();
            });
            let win_r = window.downgrade();
            let isl_r = island.downgrade();
            let ir_r = input_region.clone();
            blur_backdrop.connect_resize(move |_, _, _| {
                if let (Some(w), Some(isl)) = (win_r.upgrade(), isl_r.upgrade()) {
                    ir_r.schedule_sync(&w, &isl);
                }
            });
        }

        let sync_pill_indicators_with: Rc<dyn Fn(&sysinfo::SystemTelemetry)> = {
            let pl = clock_lbl.clone();
            let bb = batt_box.clone();
            let bi = batt_icon.clone();
            let bl = batt_lbl.clone();
            let pb = priv_box.clone();
            let mi = mic_priv.clone();
            let ci = cam_priv.clone();
            let cfg_p = Rc::clone(&config);
            let ctl_p = controls.clone();
            Rc::new(move |t: &sysinfo::SystemTelemetry| {
                let (show_date, show_batt, show_priv) = {
                    let c = cfg_p.borrow();
                    (
                        c.is_feature_enabled("showDateOnPill"),
                        c.is_feature_enabled("showBattery"),
                        c.is_feature_enabled("showPrivacy"),
                    )
                };
                let pill_time = format_pill_clock(Local::now(), show_date);
                if pl.text().as_str() != pill_time {
                    pl.set_text(&pill_time);
                }
                if show_batt {
                    if let Some(bat) = t.batteries.iter().find(|b| b.is_primary) {
                        bi.set_icon_name(Some(&bat.icon_name));
                        bl.set_text(&format!("{}%", bat.percentage.round() as i32));
                        bb.set_visible(true);
                    } else {
                        bb.set_visible(false);
                    }
                } else {
                    bb.set_visible(false);
                }

                let mic_class = if show_priv {
                    if t.audio_in.muted {
                        Some("priv-red")
                    } else if t.mic_in_use {
                        Some("priv-orange")
                    } else {
                        None
                    }
                } else {
                    None
                };
                for cls in ["priv-green", "priv-orange", "priv-red"] {
                    let want = mic_class == Some(cls);
                    if want && !mi.has_css_class(cls) {
                        mi.add_css_class(cls);
                    } else if !want && mi.has_css_class(cls) {
                        mi.remove_css_class(cls);
                    }
                }
                let mut any_priv = false;
                if show_priv {
                    if t.audio_in.muted {
                        mi.set_icon_name(Some("microphone-disabled-symbolic"));
                        mi.set_visible(true);
                        any_priv = true;
                    } else if t.mic_in_use {
                        mi.set_icon_name(Some("audio-input-microphone-symbolic"));
                        mi.set_visible(true);
                        any_priv = true;
                    } else {
                        mi.set_visible(false);
                    }
                    if t.camera_in_use {
                        ci.set_visible(true);
                        any_priv = true;
                    } else {
                        ci.set_visible(false);
                    }
                } else {
                    mi.set_visible(false);
                    ci.set_visible(false);
                }
                pb.set_visible(any_priv);
                ctl_p.sync_pill_notif_badge();
            })
        };

        // Live 1s sync loop for pill clock, MPRIS2 media, battery, privacy, metrics, calendar & tray mirror.
        let weak_clock_pill = clock_lbl.downgrade();
        let weak_music_box = music_box.downgrade();
        let weak_music_title = music_title.downgrade();
        let weak_island = island.downgrade();
        let weak_window = window.downgrade();
        let weak_eq = eq_area.downgrade();
        let weak_cpu_gauge = cpu_gauge.downgrade();
        let weak_mem_gauge = mem_gauge.downgrade();
        let weak_gpu_gauge = gpu_gauge.downgrade();
        let weak_wifi_tile = wifi_tile.downgrade();
        let weak_bt_tile = bt_tile.downgrade();
        let weak_dnd_tile = dnd_tile.downgrade();
        let weak_nl_tile = nl_tile.downgrade();
        let weak_vol_btn = vol_mute_btn.downgrade();
        let weak_vol_scale = vol_scale.downgrade();
        let weak_vol_val = vol_val_lbl.downgrade();
        let weak_mic_btn = mic_mute_btn.downgrade();
        let weak_mic_scale = mic_scale.downgrade();
        let weak_mic_val = mic_val_lbl.downgrade();
        let weak_ctrl_np_title = ctrl_np_title.downgrade();
        let weak_ctrl_np_sub = ctrl_np_sub.downgrade();
        let weak_ctrl_np_play = ctrl_np_play.downgrade();
        let weak_ctrl_np_art = ctrl_np_art.downgrade();
        let weak_br_pill = br_pill.downgrade();
        let weak_br_scale = br_scale.downgrade();
        let weak_br_val = br_val_lbl.downgrade();
        let weak_date = date_lbl.downgrade();
        let weak_clock_big = big_clock.downgrade();
        let weak_world = world_row.downgrade();
        let weak_cal_slot = cal_grid_slot.downgrade();
        let eq_flag = Rc::clone(&eq_playing);
        let full_track_loop = Rc::clone(&full_track_text);
        let marquee_off_loop = Rc::clone(&marquee_offset);
        let cfg_loop = Rc::clone(&config);
        let ctl_loop = controls.clone();
        let cal_ymd_loop = Rc::clone(&cal_ymd);
        let sync_pill_indicators: Rc<dyn Fn()> = {
            let f = Rc::clone(&sync_pill_indicators_with);
            Rc::new(move || f(&sysinfo::snapshot()))
        };
        let sync_pill_loop = Rc::clone(&sync_pill_indicators_with);
        let rebuild_mirror_loop = Rc::clone(&rebuild_mirror_tray);
        let last_art_url: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
        let mut last_music_visible = false;
        let mut last_tray_rev = u64::MAX;

        let refresh_controls: Rc<dyn Fn(&sysinfo::SystemTelemetry)> = {
            let weak_ctrl_np_title = weak_ctrl_np_title.clone();
            let weak_ctrl_np_sub = weak_ctrl_np_sub.clone();
            let weak_ctrl_np_play = weak_ctrl_np_play.clone();
            let weak_ctrl_np_art = weak_ctrl_np_art.clone();
            let weak_wifi_tile = weak_wifi_tile.clone();
            let weak_bt_tile = weak_bt_tile.clone();
            let weak_dnd_tile = weak_dnd_tile.clone();
            let weak_nl_tile = weak_nl_tile.clone();
            let weak_vol_btn = weak_vol_btn.clone();
            let weak_vol_scale = weak_vol_scale.clone();
            let weak_vol_val = weak_vol_val.clone();
            let vol_sync_d = Rc::clone(&vol_syncing);
            let weak_mic_btn = weak_mic_btn.clone();
            let weak_mic_scale = weak_mic_scale.clone();
            let weak_mic_val = weak_mic_val.clone();
            let mic_sync_d = Rc::clone(&mic_syncing);
            let weak_br_pill = weak_br_pill.clone();
            let weak_br_scale = weak_br_scale.clone();
            let weak_br_val = weak_br_val.clone();
            let br_sync_d = Rc::clone(&br_syncing);
            let last_art_d = Rc::clone(&last_art_url);
            Rc::new(move |t: &sysinfo::SystemTelemetry| {
                let has_media = t.media.has_track();
                if has_media {
                    if let Some(tl) = weak_ctrl_np_title.upgrade() {
                        if tl.text().as_str() != t.media.title {
                            tl.set_text(&t.media.title);
                        }
                    }
                    if let Some(sl) = weak_ctrl_np_sub.upgrade() {
                        let sub = if t.media.artist.is_empty() {
                            "再生中"
                        } else {
                            t.media.artist.as_str()
                        };
                        if sl.text().as_str() != sub {
                            sl.set_text(sub);
                        }
                    }
                } else {
                    if let Some(tl) = weak_ctrl_np_title.upgrade() {
                        if tl.text().as_str() != "再生中のメディアなし" {
                            tl.set_text("再生中のメディアなし");
                        }
                    }
                    if let Some(sl) = weak_ctrl_np_sub.upgrade() {
                        if sl.text().as_str() != "メディア" {
                            sl.set_text("メディア");
                        }
                    }
                }
                let want_play_icon = if t.media.playing {
                    "media-playback-pause-symbolic"
                } else {
                    "media-playback-start-symbolic"
                };
                if let Some(btn) = weak_ctrl_np_play.upgrade() {
                    if btn.icon_name().as_deref() != Some(want_play_icon) {
                        btn.set_icon_name(want_play_icon);
                    }
                }
                let eff_art_url = if has_media { t.media.art_url.as_str() } else { "" };
                if *last_art_d.borrow() != eff_art_url {
                    *last_art_d.borrow_mut() = eff_art_url.to_string();
                    if let Some(cai) = weak_ctrl_np_art.upgrade() {
                        apply_album_art(&cai, eff_art_url, 32);
                    }
                }

                if t.wifi.connected {
                    let sub = if t.wifi.ssid.is_empty() {
                        "接続済み"
                    } else {
                        t.wifi.ssid.as_str()
                    };
                    let icon = if t.wifi.ssid == "有線LAN" {
                        "network-wired-symbolic"
                    } else {
                        "network-wireless-signal-excellent-symbolic"
                    };
                    weak_wifi_tile.set_state(true, icon, sub);
                } else if t.wifi.enabled {
                    weak_wifi_tile.set_state(true, "network-wireless-signal-none-symbolic", "未接続");
                } else {
                    weak_wifi_tile.set_state(false, "network-wireless-offline-symbolic", "オフ");
                }

                if t.bluetooth.powered {
                    let sub = t
                        .bluetooth
                        .connected_devices
                        .first()
                        .map(String::as_str)
                        .unwrap_or("オン");
                    weak_bt_tile.set_state(true, "bluetooth-active-symbolic", sub);
                } else {
                    weak_bt_tile.set_state(
                        false,
                        "bluetooth-disabled-symbolic",
                        if t.bluetooth.available { "オフ" } else { "利用不可" },
                    );
                }

                weak_dnd_tile.set_state(
                    t.dnd,
                    "weather-clear-night-symbolic",
                    if t.dnd { "オン" } else { "オフ" },
                );
                weak_nl_tile.set_state(
                    t.night_light,
                    "night-light-symbolic",
                    if t.night_light { "オン" } else { "オフ" },
                );

                sync_audio_slider(
                    weak_vol_btn.upgrade().as_ref(),
                    weak_vol_scale.upgrade().as_ref(),
                    weak_vol_val.upgrade().as_ref(),
                    &vol_sync_d,
                    t.audio_out.volume,
                    t.audio_out.muted,
                    volume_icon_name(t.audio_out.volume, t.audio_out.muted),
                );
                sync_audio_slider(
                    weak_mic_btn.upgrade().as_ref(),
                    weak_mic_scale.upgrade().as_ref(),
                    weak_mic_val.upgrade().as_ref(),
                    &mic_sync_d,
                    t.audio_in.volume,
                    t.audio_in.muted,
                    mic_icon_name(t.audio_in.muted),
                );

                if let Some(bp) = weak_br_pill.upgrade() {
                    if let Some(br) = t.brightness {
                        bp.set_visible(true);
                        if let Some(bs) = weak_br_scale.upgrade() {
                            if (bs.value() - br).abs() > 0.005 {
                                br_sync_d.set(true);
                                bs.set_value(br);
                                br_sync_d.set(false);
                            }
                        }
                        if let Some(bl) = weak_br_val.upgrade() {
                            let txt = format!("{}%", (br * 100.0).round() as i32);
                            if bl.text().as_str() != txt {
                                bl.set_text(&txt);
                            }
                        }
                    } else {
                        bp.set_visible(false);
                    }
                }
            })
        };

        let refresh_metrics_and_calendar: Rc<
            dyn Fn(&sysinfo::SystemTelemetry, chrono::DateTime<Local>),
        > = {
            let weak_cpu_gauge = weak_cpu_gauge.clone();
            let weak_mem_gauge = weak_mem_gauge.clone();
            let weak_gpu_gauge = weak_gpu_gauge.clone();
            let weak_date = weak_date.clone();
            let weak_clock_big = weak_clock_big.clone();
            let weak_world = weak_world.clone();
            let weak_cal_slot = weak_cal_slot.clone();
            let cal_ymd_d = Rc::clone(&cal_ymd_loop);
            let cal_store_d = calendar_store.clone();
            Rc::new(move |t: &sysinfo::SystemTelemetry, now: chrono::DateTime<Local>| {
                let cpu_pct = t.cpu_percent.clamp(0.0, 100.0);
                weak_cpu_gauge.update(
                    (cpu_pct / 100.0).clamp(0.0, 1.0),
                    &format!("{cpu_pct:.0}%"),
                    format_cpu_status(t.cpu_percent),
                );
                let mem_pct = t.mem_percent.clamp(0.0, 100.0);
                let mem_detail = if t.mem_total_gb > 0.0 {
                    format!("{:.1}/{:.0} GB", t.mem_used_gb, t.mem_total_gb)
                } else {
                    "-- GB".to_string()
                };
                weak_mem_gauge.update(
                    (mem_pct / 100.0).clamp(0.0, 1.0),
                    &format!("{mem_pct:.0}%"),
                    &mem_detail,
                );
                let (gpu_frac, gpu_center, gpu_detail) =
                    format_gpu_gauge(t.gpu_percent, t.gpu_temp_c);
                weak_gpu_gauge.update(gpu_frac, &gpu_center, &gpu_detail);

                if let Some(dl) = weak_date.upgrade() {
                    let s = format!(
                        "{}年{}月{}日 ({})",
                        now.year(),
                        now.month(),
                        now.day(),
                        weekday_ja_short(now.weekday())
                    );
                    if dl.text().as_str() != s {
                        dl.set_text(&s);
                    }
                }
                if let Some(bc) = weak_clock_big.upgrade() {
                    let s = format!(
                        "{:02}:{:02}:{:02}",
                        now.hour(),
                        now.minute(),
                        now.second()
                    );
                    if bc.text().as_str() != s {
                        bc.set_text(&s);
                    }
                }
                if let Some(wr) = weak_world.upgrade() {
                    let utc = Utc::now();
                    let parts: Vec<String> = ["Asia/Tokyo", "Europe/London", "America/New_York"]
                        .iter()
                        .map(|z| {
                            let (_, city) = sysinfo::resolve_iana_zone(z, utc);
                            format!("{city} {}", sysinfo::format_time_in_zone(z, utc))
                        })
                        .collect();
                    let s = parts.join("  •  ");
                    if wr.text().as_str() != s {
                        wr.set_text(&s);
                    }
                }
                let ymd = (now.year(), now.month(), now.day());
                if ymd != cal_ymd_d.get() {
                    cal_ymd_d.set(ymd);
                    if let Some(slot) = weak_cal_slot.upgrade() {
                        while let Some(c) = slot.first_child() {
                            slot.remove(&c);
                        }
                        slot.append(&build_calendar_grid(ymd.0, ymd.1, ymd.2));
                    }
                    if let Some(ref cal) = cal_store_d {
                        cal.request_range(now.date_naive(), 45, true);
                    }
                }
            })
        };

        // Chain dashboard refresh into `on_expand` so newly expanded dashboard shows fresh state immediately.
        {
            let prev_on_expand = controls.on_expand.borrow().clone();
            let refresh_ctrl_exp = Rc::clone(&refresh_controls);
            let refresh_mc_exp = Rc::clone(&refresh_metrics_and_calendar);
            let cal_store_exp = calendar_store.clone();
            *controls.on_expand.borrow_mut() = Some(Rc::new(move || {
                if let Some(prev) = prev_on_expand.as_ref() {
                    prev();
                }
                if let Some(ref cal) = cal_store_exp {
                    cal.refresh_if_stale(300);
                }
                sysinfo::refresh_soon();
                let t = sysinfo::snapshot();
                refresh_ctrl_exp(&t);
                refresh_mc_exp(&t, Local::now());
            }));
        }

        // Fast 500ms telemetry refresh for interactive controls (matching ControlCenter).
        {
            let weak_win_ctrl = window.downgrade();
            let exp_ctrl = Rc::clone(&expanded);
            let refresh_ctrl_500 = Rc::clone(&refresh_controls);
            let mut last_ctrl_rev = u64::MAX;
            glib::timeout_add_local(Duration::from_millis(500), move || {
                let Some(win) = weak_win_ctrl.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if !win.is_visible() || !exp_ctrl.get() {
                    return glib::ControlFlow::Continue;
                }
                let rev = sysinfo::telemetry_revision();
                if rev != last_ctrl_rev {
                    last_ctrl_rev = rev;
                    let t = sysinfo::snapshot();
                    refresh_ctrl_500(&t);
                }
                glib::ControlFlow::Continue
            });
        }

        let refresh_mc_loop = Rc::clone(&refresh_metrics_and_calendar);
        glib::timeout_add_seconds_local(1, move || {
            if weak_clock_pill.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            let Some(win) = weak_window.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !win.is_visible() || sysinfo::is_screen_locked() {
                return glib::ControlFlow::Continue;
            }

            let t = sysinfo::snapshot();
            let now = Local::now();
            sync_pill_loop(&t);

            let tray_rev = tray::tray_revision();
            if tray_rev != last_tray_rev && rebuild_mirror_loop() {
                last_tray_rev = tray_rev;
            }

            // Pill left music zone (only visible when MPRIS2 track exists).
            let has_media = t.media.has_track();
            let playing_changed = eq_flag.get() != t.media.playing;
            eq_flag.set(t.media.playing);
            if t.media.playing {
                ensure_eq_timer();
                ensure_marquee_timer();
            }
            if playing_changed {
                if let Some(eq) = weak_eq.upgrade() {
                    eq.queue_draw();
                }
            }
            if let Some(mb) = weak_music_box.upgrade() {
                mb.set_visible(has_media);
            }
            if has_media != last_music_visible {
                last_music_visible = has_media;
                if let Some(isl) = weak_island.upgrade() {
                    if has_media {
                        isl.add_css_class("music");
                    } else {
                        isl.remove_css_class("music");
                    }
                    if !ctl_loop.expanded.get() {
                        win.set_default_size(1, 1);
                        win.queue_resize();
                    }
                    ctl_loop.schedule_input_region_sync();
                }
            }
            if has_media {
                let pill_track = if t.media.artist.is_empty() {
                    t.media.title.clone()
                } else {
                    format!("{} — {}", t.media.title, t.media.artist)
                };
                let changed = *full_track_loop.borrow() != pill_track;
                if changed {
                    *full_track_loop.borrow_mut() = pill_track.clone();
                    marquee_off_loop.set(0);
                    if let Some(mt) = weak_music_title.upgrade() {
                        if mt.text().as_str() != pill_track {
                            mt.set_text(&pill_track);
                        }
                    }
                } else if !t.media.playing || !cfg_loop.borrow().is_feature_enabled("pillMarquee") {
                    if let Some(mt) = weak_music_title.upgrade() {
                        if mt.text().as_str() != pill_track {
                            mt.set_text(&pill_track);
                        }
                    }
                }
            } else {
                full_track_loop.borrow_mut().clear();
                marquee_off_loop.set(0);
            }

            if ctl_loop.expanded.get() {
                refresh_mc_loop(&t, now);
            }

            glib::ControlFlow::Continue
        });

        window.present();

        let nw = Self {
            window,
            controls,
            header_wrap,
            overview_btn,
            apps_btn,
            tab_scroll,
            clock_lbl,
            power_btn,
            settings_btn,
            peek_icon,
            peek_title,
            peek_body,
            peek_hovered,
            mon_dims,
            high_contrast,
            last_mon_fullscreen: Cell::new(mon_snap.is_some_and(|m| m.fullscreen)),
            last_mon_vm_blocked: Cell::new(mon_snap.is_some_and(|m| m.vm_blocked)),
            last_overview: Cell::new(false),
            notif_scroll,
            notif_list,
            clear_notifs_btn,
            stack,
            tab_btns,
            cal_weather_box,
            weather_city,
            weather_temp,
            weather_desc,
            weather_range_lbl,
            weather_detail_lbl,
            weather_loaded,
            last_weather_location: RefCell::new(weather_loc_init),
            refresh_weather: spawn_weather_fetch,
            tab_notif_badge,
            switch_to_tab,
            rebuild_tabs,
            rebuild_mirror_tray,
            mirror_tray_wrap,
            mirror_tray_flow,
            sync_calendar_mode,
            sync_pill_indicators,
            mirror_popovers,
            calendar_store,
            calendar_listener_id,
            light_btn,
            dark_btn,
            auto_btn,
            tiling_tile,
            tiling_mode_active,
            wifi_open_btn,
            airdrop_btn,
            ss_btn,
            lock_btn,
            mic_pill,
            ctrl_np_card,
        };
        nw.sync_appearance_state(ctrl_cfg.initial_mode, ctrl_cfg.initial_auto);
        nw.sync_tiling_mode(ctrl_cfg.initial_tiling_mode);
        nw
    }

    pub fn apply_config(&self, high_contrast: bool) {
        self.high_contrast.set(high_contrast);
        let (show_power, notif_peek, cal_sync, show_date, weather_loc) = {
            let cfg = self.controls.config.borrow();
            (
                cfg.is_feature_enabled("showPowerButton"),
                cfg.is_feature_enabled("notifPeek"),
                cfg.is_feature_enabled("calendarSync"),
                cfg.is_feature_enabled("showDateOnPill"),
                cfg.weather_location(),
            )
        };
        if *self.last_weather_location.borrow() != weather_loc {
            *self.last_weather_location.borrow_mut() = weather_loc.clone();
            self.weather_city.set_text(&weather_loc.name);
            self.weather_temp.set_text("--°");
            self.weather_desc.set_text("天気を取得中…");
            self.weather_range_lbl.set_visible(false);
            self.weather_detail_lbl.set_visible(false);
            self.weather_loaded.set(false);
            (self.refresh_weather)();
        }
        (self.rebuild_tabs)(&self.controls.config.borrow());
        self.power_btn.set_visible(show_power);
        self.clock_lbl
            .set_text(&format_pill_clock(Local::now(), show_date));
        if !notif_peek {
            self.controls.clear_peek();
        }
        (self.sync_pill_indicators)();
        (self.sync_calendar_mode)(cal_sync);
        let _ = (self.rebuild_mirror_tray)();
        self.controls.blur_backdrop.queue_draw();
        self.sync_visibility();
        if !self.controls.expanded.get() {
            self.window.set_default_size(1, 1);
            self.window.queue_resize();
        }
        self.controls.schedule_input_region_sync();
    }

    pub fn refresh_backdrop(&self) {
        self.controls.blur_backdrop.queue_draw();
    }

    pub fn push_notification(&self, item: NotificationItem, allow_peek: bool) {
        let urgency = item.urgency;
        let summary = if item.summary.is_empty() {
            if item.app_name.is_empty() {
                "通知".to_string()
            } else {
                item.app_name.clone()
            }
        } else if item.app_name.is_empty() {
            item.summary.clone()
        } else {
            format!("{}: {}", item.app_name, item.summary)
        };
        let body = item.body.clone();
        let icon_name = if item.app_icon.is_empty() {
            "preferences-system-notifications-symbolic".to_string()
        } else {
            item.app_icon.clone()
        };
        {
            let mut q = self.controls.notifs.borrow_mut();
            while q.len() >= MAX_NOTCH_NOTIFS {
                q.pop_back();
            }
            q.push_front(item);
        }
        populate_notch_notifs(
            &self.notif_list,
            &self.controls.notifs,
            &self.controls,
            &self.tab_notif_badge,
        );

        let notif_peek = self.controls.config.borrow().is_feature_enabled("notifPeek");
        let peekable_urgency = urgency != 0 && urgency != 3;
        if allow_peek
            && notif_peek
            && peekable_urgency
            && !self.controls.expanded.get()
            && !sysinfo::is_dnd()
        {
            show_transient_peek(
                &self.controls,
                &self.peek_icon,
                &self.peek_title,
                &self.peek_body,
                &self.peek_hovered,
                &icon_name,
                &summary,
                &body,
                Duration::from_secs(5),
            );
        }
    }

    pub fn remove_notification(&self, id: u32) {
        self.controls.notifs.borrow_mut().retain(|n| n.id != id);
        populate_notch_notifs(
            &self.notif_list,
            &self.controls.notifs,
            &self.controls,
            &self.tab_notif_badge,
        );
    }

    pub fn sync_appearance_state(&self, mode: AppearanceMode, auto: bool) {
        apply_appearance_classes(&self.light_btn, &self.dark_btn, &self.auto_btn, mode, auto);
    }

    pub fn sync_tiling_mode(&self, enabled: bool) {
        self.tiling_mode_active.set(enabled);
        apply_notch_tile_state(
            Some(&self.tiling_tile.btn),
            Some(&self.tiling_tile.icon),
            Some(&self.tiling_tile.sub_lbl),
            enabled,
            "view-grid-symbolic",
            if enabled { "オン" } else { "オフ" },
        );
    }

    pub fn collapse(&self) {
        self.controls.set_expanded(false);
    }

    pub fn has_control_center_parity_widgets_for_test(&self) -> bool {
        let Some(sys) = self.stack.child_by_name("system") else {
            return false;
        };
        self.wifi_open_btn.is_ancestor(&sys)
            && self.airdrop_btn.is_ancestor(&sys)
            && self.tiling_tile.btn.is_ancestor(&sys)
            && self.ss_btn.is_ancestor(&sys)
            && self.lock_btn.is_ancestor(&sys)
            && self.mic_pill.is_ancestor(&sys)
            && self.light_btn.is_ancestor(&sys)
            && self.dark_btn.is_ancestor(&sys)
            && self.auto_btn.is_ancestor(&sys)
            && self.ctrl_np_card.is_ancestor(&sys)
    }

    pub fn click_tiling_mode_for_test(&self) {
        self.tiling_tile.btn.emit_clicked();
    }

    pub fn is_tiling_mode_active_for_test(&self) -> bool {
        self.tiling_mode_active.get() && self.tiling_tile.btn.has_css_class("active")
    }

    pub fn click_appearance_for_test(&self, mode: AppearanceMode, auto: bool) {
        if auto {
            self.auto_btn.emit_clicked();
        } else if mode == AppearanceMode::Dark {
            self.dark_btn.emit_clicked();
        } else {
            self.light_btn.emit_clicked();
        }
    }

    pub fn active_appearance_for_test(&self) -> (bool, bool, bool) {
        (
            self.light_btn.has_css_class("active"),
            self.dark_btn.has_css_class("active"),
            self.auto_btn.has_css_class("active"),
        )
    }

    pub fn click_screenshot_for_test(&self) {
        self.ss_btn.emit_clicked();
    }

    pub fn click_lock_screen_for_test(&self) {
        self.lock_btn.emit_clicked();
    }

    pub fn set_expanded_for_test(&self, expanded: bool) {
        self.controls.set_expanded(expanded);
    }

    pub fn switch_to_tab_for_test(&self, tab_id: &str) {
        (self.switch_to_tab)(tab_id);
    }

    pub fn is_expanded_for_test(&self) -> bool {
        self.controls.expanded.get()
    }

    pub fn last_input_region_for_test(&self) -> Option<(i32, i32, i32, i32)> {
        self.controls.input_region.last_rect.get()
    }

    pub fn header_first_child_is_overview_for_test(&self) -> bool {
        self.header_wrap
            .first_child()
            .is_some_and(|w| w == *self.overview_btn.upcast_ref::<gtk::Widget>())
    }

    pub fn header_last_child_is_settings_for_test(&self) -> bool {
        self.header_wrap
            .last_child()
            .is_some_and(|w| w == *self.settings_btn.upcast_ref::<gtk::Widget>())
    }

    pub fn settings_tooltip_for_test(&self) -> Option<String> {
        self.settings_btn.tooltip_text().map(|s| s.to_string())
    }

    pub fn click_overview_button_for_test(&self) {
        self.overview_btn.emit_clicked();
    }

    pub fn header_apps_precedes_tabs_for_test(&self) -> bool {
        self.overview_btn
            .next_sibling()
            .is_some_and(|w| w == *self.apps_btn.upcast_ref::<gtk::Widget>())
            && self
                .apps_btn
                .next_sibling()
                .is_some_and(|w| w == *self.tab_scroll.upcast_ref::<gtk::Widget>())
    }

    pub fn click_apps_button_for_test(&self) {
        self.apps_btn.emit_clicked();
    }

    pub fn has_tab_for_test(&self, tab_id: &str) -> bool {
        self.tab_btns.borrow().iter().any(|(id, _)| id == tab_id)
    }

    pub fn has_stack_page_for_test(&self, tab_id: &str) -> bool {
        self.stack.child_by_name(tab_id).is_some()
    }

    pub fn calendar_has_weather_for_test(&self) -> bool {
        self.stack
            .child_by_name("calendar")
            .is_some_and(|cal| self.cal_weather_box.is_ancestor(&cal))
    }

    pub fn tab_order_for_test(&self) -> Vec<String> {
        self.tab_btns
            .borrow()
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn active_tab_for_test(&self) -> Option<String> {
        self.stack.visible_child_name().map(|s| s.to_string())
    }

    pub fn notif_row_count_for_test(&self) -> usize {
        if self.controls.notifs.borrow().is_empty() {
            return 0;
        }
        let mut count = 0usize;
        let mut child = self.notif_list.first_child();
        while let Some(c) = child {
            count += 1;
            child = c.next_sibling();
        }
        count
    }

    pub fn notif_scroll_max_height_for_test(&self) -> i32 {
        self.notif_scroll.max_content_height()
    }

    pub fn clear_notifications_for_test(&self) {
        self.clear_notifs_btn.emit_clicked();
    }

    pub fn rebuild_tray_indicators_for_test(&self) -> bool {
        (self.rebuild_mirror_tray)()
    }

    pub fn tray_indicator_count_for_test(&self) -> usize {
        let mut count = 0usize;
        let mut child = self.mirror_tray_flow.first_child();
        while let Some(c) = child {
            count += 1;
            child = c.next_sibling();
        }
        count
    }

    pub fn tray_indicator_visible_for_test(&self) -> bool {
        self.mirror_tray_wrap.is_visible()
    }

    fn sync_visibility(&self) {
        let auto_hide = self
            .controls
            .config
            .borrow()
            .is_feature_enabled("autoHideWithPanel");
        let fs_hide = self.last_mon_fullscreen.get() && auto_hide;
        let vis = !fs_hide && !self.last_mon_vm_blocked.get() && !self.last_overview.get();
        if self.window.is_visible() != vis {
            self.window.set_visible(vis);
        }
        if !vis {
            self.collapse();
        }
    }

    pub fn update(&self, mon: &MonitorSnapshot, overview_active: bool) {
        let new_dims = (mon.width.max(1) as f64, mon.height.max(1) as f64);
        if self.mon_dims.get() != new_dims {
            self.mon_dims.set(new_dims);
            self.notif_scroll
                .set_max_content_height(notification_scroll_max_height(new_dims.1));
            self.controls.blur_backdrop.queue_draw();
            self.controls.sync_expanded_layout();
        }
        self.last_mon_fullscreen.set(mon.fullscreen);
        self.last_mon_vm_blocked.set(mon.vm_blocked);
        self.last_overview.set(overview_active);
        self.sync_visibility();
    }
}

#[allow(clippy::too_many_arguments)]
fn show_transient_peek(
    controls: &NotchControls,
    peek_icon: &gtk::Image,
    peek_title: &gtk::Label,
    peek_body: &gtk::Label,
    peek_hovered: &Rc<Cell<bool>>,
    icon_name: &str,
    summary: &str,
    body: &str,
    duration: Duration,
) {
    peek_icon.set_icon_name(Some(icon_name));
    peek_title.set_text(summary);
    peek_body.set_text(body);
    peek_body.set_visible(!body.is_empty());
    controls.peeking.set(true);
    controls.peek_box.set_visible(true);
    controls.island.add_css_class("peek");
    controls.wrap.add_css_class("peek");
    controls.blur_backdrop.queue_draw();
    controls.schedule_input_region_sync();

    if let Some(id) = controls.peek_source.borrow_mut().take() {
        notchnux_core::remove_source_if_present(id);
    }
    let ctl = controls.clone();
    let hov = Rc::clone(peek_hovered);
    let src = glib::timeout_add_local(duration, move || {
        if hov.get() {
            return glib::ControlFlow::Continue;
        }
        *ctl.peek_source.borrow_mut() = None;
        ctl.peeking.set(false);
        ctl.peek_box.set_visible(false);
        ctl.island.remove_css_class("peek");
        ctl.wrap.remove_css_class("peek");
        ctl.blur_backdrop.queue_draw();
        if !ctl.expanded.get() {
            ctl.window.set_default_size(1, 1);
            ctl.window.queue_resize();
        }
        ctl.schedule_input_region_sync();
        glib::ControlFlow::Break
    });
    *controls.peek_source.borrow_mut() = Some(src);
}

fn build_power_popover(ipc: IpcClient, controls: NotchControls) -> gtk::Popover {
    let pop = gtk::Popover::new();
    pop.add_css_class("ringo-menu-popover");
    pop.add_css_class("ringo-notch-popover");
    pop.set_has_arrow(false);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
    vbox.set_size_request(196, -1);

    let items: [(&str, &str, CompositorCommand); 5] = [
        ("画面をロック", "system-lock-screen-symbolic", CompositorCommand::LockScreen),
        ("スリープ", "media-playback-pause-symbolic", CompositorCommand::PowerAction(PowerAction::Sleep)),
        ("ログアウト…", "system-log-out-symbolic", CompositorCommand::PowerAction(PowerAction::Logout)),
        ("再起動…", "view-refresh-symbolic", CompositorCommand::PowerAction(PowerAction::Restart)),
        ("システム終了…", "system-shutdown-symbolic", CompositorCommand::PowerAction(PowerAction::PowerOff)),
    ];
    for (label, icon, cmd) in items {
        let btn = gtk::Button::new();
        btn.add_css_class("ringo-menu-item");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Fill);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let ic = gtk::Image::from_icon_name(icon);
        ic.set_pixel_size(14);
        let lbl = gtk::Label::new(Some(label));
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        row.append(&ic);
        row.append(&lbl);
        btn.set_child(Some(&row));
        let p = pop.clone();
        let ctl = controls.clone();
        let ipc_c = ipc.clone();
        btn.connect_clicked(move |_| {
            p.popdown();
            ctl.set_expanded(false);
            ipc_c.send(cmd.clone());
        });
        vbox.append(&btn);
    }

    pop.set_child(Some(&vbox));
    pop
}

fn populate_notch_notifs(
    list: &gtk::Box,
    notifs: &Rc<RefCell<VecDeque<NotificationItem>>>,
    controls: &NotchControls,
    tab_badge: &Rc<RefCell<Option<gtk::Label>>>,
) {
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let items: Vec<NotificationItem> = notifs.borrow().iter().cloned().collect();
    let count = items.len();
    controls.sync_pill_notif_badge();
    if let Some(tb) = tab_badge.borrow().as_ref() {
        tb.set_text(&if count > 99 {
            "99+".to_string()
        } else {
            count.to_string()
        });
        tb.set_visible(count > 0);
    }

    if items.is_empty() {
        let empty = gtk::Label::new(Some("新しい通知はありません"));
        empty.add_css_class("ringo-muted");
        empty.set_xalign(0.0);
        list.append(&empty);
    } else {
        for n in &items {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
            col.set_hexpand(true);
            let title_txt = if !n.summary.is_empty() {
                n.summary.as_str()
            } else if !n.app_name.is_empty() {
                n.app_name.as_str()
            } else {
                "通知"
            };
            let title = gtk::Label::new(Some(title_txt));
            title.add_css_class("ringo-notch-pill-label");
            title.set_xalign(0.0);
            title.set_ellipsize(pango::EllipsizeMode::End);
            col.append(&title);
            if !n.body.is_empty() {
                let body = gtk::Label::new(Some(&n.body));
                body.add_css_class("ringo-muted");
                body.set_xalign(0.0);
                body.set_ellipsize(pango::EllipsizeMode::End);
                col.append(&body);
            }
            let rm = gtk::Button::from_icon_name("window-close-symbolic");
            rm.set_has_frame(false);
            let nid = n.id;
            let notifs_c = Rc::clone(notifs);
            let list_c = list.clone();
            let ctl_c = controls.clone();
            let tb_c = Rc::clone(tab_badge);
            rm.connect_clicked(move |_| {
                notifs_c.borrow_mut().retain(|x| x.id != nid);
                populate_notch_notifs(&list_c, &notifs_c, &ctl_c, &tb_c);
            });
            row.append(&col);
            row.append(&rm);
            list.append(&row);
        }
    }
    controls.sync_expanded_layout();
}

struct MetricDrawState {
    fraction: f64,
    history: VecDeque<f64>,
}

struct MetricGaugeTile {
    card: gtk::Box,
    ring_area: gtk::DrawingArea,
    spark_area: gtk::DrawingArea,
    center_lbl: gtk::Label,
    detail_lbl: gtk::Label,
    state: Rc<RefCell<MetricDrawState>>,
}

#[derive(Clone)]
struct MetricGaugeWeak {
    ring_area: glib::WeakRef<gtk::DrawingArea>,
    spark_area: glib::WeakRef<gtk::DrawingArea>,
    center_lbl: glib::WeakRef<gtk::Label>,
    detail_lbl: glib::WeakRef<gtk::Label>,
    state: Rc<RefCell<MetricDrawState>>,
}

impl MetricGaugeTile {
    fn downgrade(&self) -> MetricGaugeWeak {
        MetricGaugeWeak {
            ring_area: self.ring_area.downgrade(),
            spark_area: self.spark_area.downgrade(),
            center_lbl: self.center_lbl.downgrade(),
            detail_lbl: self.detail_lbl.downgrade(),
            state: Rc::clone(&self.state),
        }
    }
}

impl MetricGaugeWeak {
    fn update(&self, frac: f64, center_txt: &str, detail_txt: &str) {
        let clamped = if frac.is_finite() {
            frac.clamp(0.0, 1.0)
        } else {
            0.0
        };
        {
            let mut st = self.state.borrow_mut();
            st.fraction = clamped;
            push_metric_sample(&mut st.history, clamped);
        }
        if let Some(cl) = self.center_lbl.upgrade() {
            if cl.text().as_str() != center_txt {
                cl.set_text(center_txt);
            }
        }
        if let Some(dl) = self.detail_lbl.upgrade() {
            if dl.text().as_str() != detail_txt {
                dl.set_text(detail_txt);
            }
        }
        if let Some(ra) = self.ring_area.upgrade() {
            ra.queue_draw();
        }
        if let Some(sa) = self.spark_area.upgrade() {
            sa.queue_draw();
        }
    }
}

fn build_metric_gauge_tile(icon_name: &str, title: &str, initial_detail: &str) -> MetricGaugeTile {
    let state = Rc::new(RefCell::new(MetricDrawState {
        fraction: 0.0,
        history: VecDeque::with_capacity(MAX_METRIC_HISTORY),
    }));

    let card = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    card.add_css_class("ringo-notch-metric-card");
    card.set_hexpand(true);
    card.set_valign(gtk::Align::Center);

    let ring_overlay = gtk::Overlay::new();
    ring_overlay.set_halign(gtk::Align::Start);
    ring_overlay.set_valign(gtk::Align::Center);

    let ring_area = gtk::DrawingArea::new();
    ring_area.add_css_class("ringo-notch-accent");
    ring_area.set_content_width(54);
    ring_area.set_content_height(54);
    {
        let st_r = Rc::clone(&state);
        ring_area.set_draw_func(move |widget, cr, w, h| {
            if w <= 0 || h <= 0 {
                return;
            }
            let wf = w as f64;
            let hf = h as f64;
            let cx = wf * 0.5;
            let cy = hf * 0.5;
            let radius = (wf.min(hf) * 0.5 - 5.0).max(4.0);
            let pi = std::f64::consts::PI;
            let start = 0.75 * pi;
            let sweep = 1.5 * pi;

            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.set_line_width(4.8);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.13);
            cr.new_sub_path();
            cr.arc(cx, cy, radius, start, start + sweep);
            let _ = cr.stroke();

            let frac = st_r.borrow().fraction.clamp(0.0, 1.0);
            if frac > 0.005 {
                let color = widget.color();
                let accent = (color.red() as f64, color.green() as f64, color.blue() as f64);
                let (r, g, b) = metric_gauge_rgb(frac, accent);
                let end = start + sweep * frac;

                cr.set_line_width(8.4);
                cr.set_source_rgba(r, g, b, 0.22);
                cr.new_sub_path();
                cr.arc(cx, cy, radius, start, end);
                let _ = cr.stroke();

                cr.set_line_width(4.8);
                cr.set_source_rgba(r, g, b, 0.96);
                cr.new_sub_path();
                cr.arc(cx, cy, radius, start, end);
                let _ = cr.stroke();
            }
        });
    }

    let center_lbl = gtk::Label::new(Some("--"));
    center_lbl.add_css_class("ringo-notch-gauge-val");
    center_lbl.set_halign(gtk::Align::Center);
    center_lbl.set_valign(gtk::Align::Center);
    ring_overlay.set_child(Some(&ring_area));
    ring_overlay.add_overlay(&center_lbl);

    let info_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    info_col.set_hexpand(true);
    info_col.set_valign(gtk::Align::Center);

    let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let ic = gtk::Image::from_icon_name(icon_name);
    ic.set_pixel_size(13);
    ic.add_css_class("ringo-notch-pill-icon");
    let title_lbl = gtk::Label::new(Some(title));
    title_lbl.add_css_class("ringo-notch-metric-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_hexpand(true);
    let detail_lbl = gtk::Label::new(Some(initial_detail));
    detail_lbl.add_css_class("ringo-notch-metric-sub");
    detail_lbl.set_xalign(1.0);
    detail_lbl.set_ellipsize(pango::EllipsizeMode::End);
    hdr_row.append(&ic);
    hdr_row.append(&title_lbl);
    hdr_row.append(&detail_lbl);

    let spark_area = gtk::DrawingArea::new();
    spark_area.add_css_class("ringo-notch-accent");
    spark_area.set_content_height(22);
    spark_area.set_hexpand(true);
    {
        let st_s = Rc::clone(&state);
        spark_area.set_draw_func(move |widget, cr, w, h| {
            if w <= 2 || h <= 2 {
                return;
            }
            let wf = w as f64;
            let hf = h as f64;
            let x0 = 2.0;
            let x1 = (wf - 2.0).max(x0 + 1.0);
            let top = 3.0;
            let bottom = (hf - 3.0).max(top + 1.0);

            cr.set_line_width(1.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.09);
            cr.move_to(x0, bottom);
            cr.line_to(x1, bottom);
            let _ = cr.stroke();

            let st = st_s.borrow();
            let count = st.history.len();
            if count == 0 {
                return;
            }
            let color = widget.color();
            let accent = (color.red() as f64, color.green() as f64, color.blue() as f64);
            let latest = st.history.back().copied().unwrap_or(st.fraction);
            let (r, g, b) = metric_gauge_rgb(latest, accent);

            let span = x1 - x0;
            let y_for = |v: f64| bottom - v.clamp(0.0, 1.0) * (bottom - top);
            let pts: Vec<(f64, f64)> = if count == 1 {
                let y = y_for(st.history[0]);
                vec![(x0, y), (x1, y)]
            } else {
                st.history
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let px = x0 + span * (i as f64 / (count - 1) as f64);
                        (px, y_for(*v))
                    })
                    .collect()
            };

            let grad = gtk::cairo::LinearGradient::new(0.0, top, 0.0, bottom);
            grad.add_color_stop_rgba(0.0, r, g, b, 0.28);
            grad.add_color_stop_rgba(1.0, r, g, b, 0.02);
            cr.move_to(pts[0].0, bottom);
            for (px, py) in &pts {
                cr.line_to(*px, *py);
            }
            cr.line_to(pts[pts.len() - 1].0, bottom);
            cr.close_path();
            let _ = cr.set_source(&grad);
            let _ = cr.fill();

            cr.set_line_width(1.7);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.set_line_join(gtk::cairo::LineJoin::Round);
            cr.set_source_rgba(r, g, b, 0.92);
            cr.move_to(pts[0].0, pts[0].1);
            for (px, py) in pts.iter().skip(1) {
                cr.line_to(*px, *py);
            }
            let _ = cr.stroke();

            let (lx, ly) = pts[pts.len() - 1];
            cr.set_source_rgba(r, g, b, 0.98);
            cr.arc(lx, ly, 2.4, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        });
    }

    info_col.append(&hdr_row);
    info_col.append(&spark_area);
    card.append(&ring_overlay);
    card.append(&info_col);

    MetricGaugeTile {
        card,
        ring_area,
        spark_area,
        center_lbl,
        detail_lbl,
        state,
    }
}

#[derive(Clone)]
struct NotchControlTile {
    btn: gtk::Button,
    icon: gtk::Image,
    sub_lbl: gtk::Label,
}

#[derive(Clone)]
struct NotchControlTileWeak {
    btn: glib::WeakRef<gtk::Button>,
    icon: glib::WeakRef<gtk::Image>,
    sub_lbl: glib::WeakRef<gtk::Label>,
}

struct NotchSplitControlTile {
    container: gtk::Box,
    main_btn: gtk::Button,
    open_btn: gtk::Button,
    icon: gtk::Image,
    sub_lbl: gtk::Label,
}

#[derive(Clone)]
struct NotchSplitControlTileWeak {
    container: glib::WeakRef<gtk::Box>,
    icon: glib::WeakRef<gtk::Image>,
    sub_lbl: glib::WeakRef<gtk::Label>,
}

fn apply_notch_tile_state(
    active_widget: Option<&impl IsA<gtk::Widget>>,
    icon: Option<&gtk::Image>,
    sub_lbl: Option<&gtk::Label>,
    active: bool,
    icon_name: &str,
    subtitle: &str,
) {
    if let Some(w) = active_widget {
        if active {
            w.add_css_class("active");
        } else {
            w.remove_css_class("active");
        }
    }
    if let Some(ic) = icon {
        if ic.icon_name().as_deref() != Some(icon_name) {
            ic.set_icon_name(Some(icon_name));
        }
    }
    if let Some(sl) = sub_lbl {
        if sl.text().as_str() != subtitle {
            sl.set_text(subtitle);
        }
    }
}

impl NotchControlTile {
    fn downgrade(&self) -> NotchControlTileWeak {
        NotchControlTileWeak {
            btn: self.btn.downgrade(),
            icon: self.icon.downgrade(),
            sub_lbl: self.sub_lbl.downgrade(),
        }
    }
}

impl NotchControlTileWeak {
    fn set_state(&self, active: bool, icon_name: &str, subtitle: &str) {
        apply_notch_tile_state(
            self.btn.upgrade().as_ref(),
            self.icon.upgrade().as_ref(),
            self.sub_lbl.upgrade().as_ref(),
            active,
            icon_name,
            subtitle,
        );
    }
}

impl NotchSplitControlTile {
    fn downgrade(&self) -> NotchSplitControlTileWeak {
        NotchSplitControlTileWeak {
            container: self.container.downgrade(),
            icon: self.icon.downgrade(),
            sub_lbl: self.sub_lbl.downgrade(),
        }
    }
}

impl NotchSplitControlTileWeak {
    fn set_state(&self, active: bool, icon_name: &str, subtitle: &str) {
        apply_notch_tile_state(
            self.container.upgrade().as_ref(),
            self.icon.upgrade().as_ref(),
            self.sub_lbl.upgrade().as_ref(),
            active,
            icon_name,
            subtitle,
        );
    }
}

fn build_notch_control_tile_row(
    title: &str,
    subtitle: &str,
    icon_name: &str,
) -> (gtk::Box, gtk::Image, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_valign(gtk::Align::Center);
    row.set_hexpand(true);

    let circle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    circle.add_css_class("ringo-notch-ctrl-circle");
    circle.set_halign(gtk::Align::Center);
    circle.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(15);
    icon.set_hexpand(true);
    icon.set_vexpand(true);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    circle.append(&icon);

    let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
    col.set_valign(gtk::Align::Center);
    col.set_hexpand(true);
    let tl = gtk::Label::new(Some(title));
    tl.add_css_class("ringo-notch-ctrl-title");
    tl.set_xalign(0.0);
    tl.set_ellipsize(pango::EllipsizeMode::End);
    let sub_lbl = gtk::Label::new(Some(subtitle));
    sub_lbl.add_css_class("ringo-notch-ctrl-sub");
    sub_lbl.set_xalign(0.0);
    sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
    col.append(&tl);
    col.append(&sub_lbl);

    row.append(&circle);
    row.append(&col);
    (row, icon, sub_lbl)
}

fn build_notch_control_tile(title: &str, subtitle: &str, icon_name: &str) -> NotchControlTile {
    let btn = gtk::Button::new();
    btn.set_has_frame(false);
    btn.add_css_class("ringo-notch-ctrl-tile");
    btn.set_hexpand(true);
    let (row, icon, sub_lbl) = build_notch_control_tile_row(title, subtitle, icon_name);
    btn.set_child(Some(&row));
    NotchControlTile { btn, icon, sub_lbl }
}

fn build_notch_split_control_tile(
    title: &str,
    subtitle: &str,
    icon_name: &str,
    open_tooltip: &str,
) -> NotchSplitControlTile {
    let container = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    container.add_css_class("ringo-notch-ctrl-split");
    container.set_hexpand(true);

    let main_btn = gtk::Button::new();
    main_btn.set_has_frame(false);
    main_btn.add_css_class("ringo-notch-ctrl-split-main");
    main_btn.set_hexpand(true);
    let (row, icon, sub_lbl) = build_notch_control_tile_row(title, subtitle, icon_name);
    main_btn.set_child(Some(&row));

    let open_btn = gtk::Button::from_icon_name("go-next-symbolic");
    open_btn.set_has_frame(false);
    open_btn.add_css_class("ringo-notch-ctrl-split-chevron");
    open_btn.set_valign(gtk::Align::Center);
    open_btn.set_tooltip_text(Some(open_tooltip));

    container.append(&main_btn);
    container.append(&open_btn);

    NotchSplitControlTile {
        container,
        main_btn,
        open_btn,
        icon,
        sub_lbl,
    }
}

fn build_audio_slider_pill(
    init_vol: f64,
    init_muted: bool,
    icon_name: &str,
    tooltip: &str,
    on_toggle_mute: impl Fn() + 'static,
    on_set_vol: impl Fn(f64) + 'static,
) -> (gtk::Box, gtk::Button, gtk::Scale, gtk::Label, Rc<Cell<bool>>) {
    let pill = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    pill.add_css_class("ringo-notch-slider-pill");
    pill.set_hexpand(true);

    let mute_btn = gtk::Button::from_icon_name(icon_name);
    mute_btn.set_has_frame(false);
    mute_btn.add_css_class("ringo-notch-slider-icon-btn");
    if init_muted {
        mute_btn.add_css_class("muted");
    }
    mute_btn.set_tooltip_text(Some(tooltip));
    mute_btn.connect_clicked(move |_| on_toggle_mute());

    let val_lbl = gtk::Label::new(Some(&if init_muted {
        "消音".to_string()
    } else {
        format!("{}%", (init_vol * 100.0).round() as i32)
    }));
    val_lbl.add_css_class("ringo-notch-slider-val");
    val_lbl.set_xalign(1.0);

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.5, 0.02);
    scale.add_css_class("ringo-notch-slider");
    scale.set_draw_value(false);
    scale.set_value(init_vol);
    scale.set_hexpand(true);
    let syncing = Rc::new(Cell::new(false));
    {
        let sync_f = Rc::clone(&syncing);
        let weak_lbl = val_lbl.downgrade();
        scale.connect_value_changed(move |s| {
            let v = s.value();
            if let Some(lbl) = weak_lbl.upgrade() {
                lbl.set_text(&format!("{}%", (v * 100.0).round() as i32));
            }
            if !sync_f.get() {
                on_set_vol(v);
            }
        });
    }

    pill.append(&mute_btn);
    pill.append(&scale);
    pill.append(&val_lbl);
    (pill, mute_btn, scale, val_lbl, syncing)
}

fn sync_audio_slider(
    btn: Option<&gtk::Button>,
    scale: Option<&gtk::Scale>,
    val_lbl: Option<&gtk::Label>,
    syncing: &Rc<Cell<bool>>,
    volume: f64,
    muted: bool,
    icon: &str,
) {
    if let Some(b) = btn {
        if b.icon_name().as_deref() != Some(icon) {
            b.set_icon_name(icon);
        }
        if muted {
            b.add_css_class("muted");
        } else {
            b.remove_css_class("muted");
        }
    }
    if let Some(s) = scale {
        if (s.value() - volume).abs() > 0.005 {
            syncing.set(true);
            s.set_value(volume);
            syncing.set(false);
        }
    }
    if let Some(l) = val_lbl {
        let txt = if muted {
            "消音".to_string()
        } else {
            format!("{}%", (volume * 100.0).round() as i32)
        };
        if l.text().as_str() != txt {
            l.set_text(&txt);
        }
    }
}

fn build_notch_appearance_btn(label: &str, icon_name: &str) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.set_has_frame(false);
    btn.add_css_class("ringo-notch-app-choice");
    btn.set_hexpand(true);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_halign(gtk::Align::Center);
    row.set_valign(gtk::Align::Center);

    let circle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    circle.add_css_class("ringo-notch-app-circle");
    circle.set_halign(gtk::Align::Center);
    circle.set_valign(gtk::Align::Center);
    let ic = gtk::Image::from_icon_name(icon_name);
    ic.set_pixel_size(14);
    ic.set_hexpand(true);
    ic.set_vexpand(true);
    ic.set_halign(gtk::Align::Center);
    ic.set_valign(gtk::Align::Center);
    circle.append(&ic);

    let lbl = gtk::Label::new(Some(label));
    lbl.add_css_class("ringo-notch-app-label");
    row.append(&circle);
    row.append(&lbl);
    btn.set_child(Some(&row));
    btn
}

fn apply_appearance_classes(
    light_btn: &gtk::Button,
    dark_btn: &gtk::Button,
    auto_btn: &gtk::Button,
    mode: AppearanceMode,
    auto: bool,
) {
    light_btn.remove_css_class("active");
    dark_btn.remove_css_class("active");
    auto_btn.remove_css_class("active");
    if auto {
        auto_btn.add_css_class("active");
    } else if mode == AppearanceMode::Dark {
        dark_btn.add_css_class("active");
    } else {
        light_btn.add_css_class("active");
    }
}

fn apply_album_art(img: &gtk::Image, art_url: &str, size: i32) {
    if let Some(path_str) = art_url.strip_prefix("file://") {
        let p = PathBuf::from(path_str);
        if let Ok(pix) = gdk_pixbuf::Pixbuf::from_file_at_scale(&p, size, size, true) {
            let tex = gdk::Texture::for_pixbuf(&pix);
            img.set_paintable(Some(&tex));
            return;
        }
    }
    img.set_icon_name(Some("audio-x-generic-symbolic"));
}
