//! Authentic top-center obsidian NotchNux Dynamic Island (`Layer::Overlay`,
//! namespace `ringo-notch`, anchored `Edge::Top`, `exclusive_zone = -1`, `margin_top = 0`).
//!
//! Reads `~/.config/notchnux/config.json` via `notchnux_core::config::ConfigStore` and
//! reflects every preference live (accent, blur preset & radii, target monitor, tab order/
//! visibility, all 17 feature switches, tray mirroring, wallpaper rotation/tuning, and shelf).

use chrono::{Datelike, Local, Timelike, Utc};
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use notchnux_core::calendar::{format_event_time, CalendarStore};
use notchnux_core::config::{blur_preset, ConfigStore, TrayMirrorItem};
use notchnux_core::shelf::ShelfHelper;
use notchnux_core::wallpaper::WallpaperHelper;
use ringo_ipc::motion::{ease_out_quad, MENU_FADE_MS};
use ringo_ipc::{CompositorCommand, MonitorSnapshot, NotificationItem, PowerAction};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::glass::GlassBackdropCache;
use crate::ipc_client::IpcClient;
use crate::panel::weekday_ja_short;
use crate::sysinfo::{self, MediaCmd};
use crate::tray;
use crate::widgets::{build_calendar_grid, fetch_tokyo_weather};

const MAX_NOTCH_NOTIFS: usize = 30;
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

fn spawn_notch_prefs() {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ringo-shell-ui"));
    let exe_str = exe.to_string_lossy();
    if !sysinfo::spawn_detached_app(exe_str.as_ref(), &["--notch-prefs"]) {
        sysinfo::spawn_detached_app("ringo-notch-prefs", &[]);
    }
}

fn tab_meta(id: &str) -> (&'static str, &'static str) {
    match id {
        "media" => ("メディア", "audio-x-generic-symbolic"),
        "weather" => ("天気", "weather-few-clouds-symbolic"),
        "system" => ("コントロール", "emblem-system-symbolic"),
        "notifications" => ("通知", "preferences-system-notifications-symbolic"),
        "calendar" => ("カレンダー", "x-office-calendar-symbolic"),
        "shelf" => ("シェルフ", "view-list-symbolic"),
        "studio" => ("スタジオ", "camera-web-symbolic"),
        "wallpaper" => ("壁紙", "preferences-desktop-wallpaper-symbolic"),
        _ => ("その他", "applications-other-symbolic"),
    }
}

fn sync_input_region(window: &gtk::ApplicationWindow, island: &gtk::Box) {
    let Some(surface) = window.surface() else {
        return;
    };
    let Some(bounds) = island.compute_bounds(window) else {
        return;
    };
    let w = bounds.width().ceil() as i32;
    let h = bounds.height().ceil() as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    let rect = cairo::RectangleInt::new(
        bounds.x().floor().max(0.0) as i32,
        bounds.y().floor().max(0.0) as i32,
        w,
        h,
    );
    let region = cairo::Region::create_rectangle(&rect);
    surface.set_input_region(&region);
}

fn schedule_input_region_sync(window: &gtk::ApplicationWindow, island: &gtk::Box) {
    let ww = window.downgrade();
    let wi = island.downgrade();
    glib::idle_add_local_once(move || {
        if let (Some(w), Some(i)) = (ww.upgrade(), wi.upgrade()) {
            sync_input_region(&w, &i);
        }
    });
    let ww2 = window.downgrade();
    let wi2 = island.downgrade();
    glib::timeout_add_local_once(Duration::from_millis(70), move || {
        if let (Some(w), Some(i)) = (ww2.upgrade(), wi2.upgrade()) {
            sync_input_region(&w, &i);
        }
    });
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

#[derive(Clone)]
struct NotchControls {
    window: gtk::ApplicationWindow,
    wrap: gtk::Box,
    island: gtk::Box,
    blur_backdrop: gtk::DrawingArea,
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
}

impl NotchControls {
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
        schedule_input_region_sync(&self.window, &self.island);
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
            schedule_input_region_sync(&self.window, &self.island);
        } else {
            self.dash.set_visible(false);
            self.island.remove_css_class("expanded");
            self.wrap.remove_css_class("expanded");
            self.window.set_keyboard_mode(KeyboardMode::None);
            self.sync_pill_notif_badge();
            self.blur_backdrop.queue_draw();
            // Force Wayland layer-shell surface to shrink tightly back to collapsed pill bounds.
            self.window.set_default_size(1, 1);
            self.window.queue_resize();
            schedule_input_region_sync(&self.window, &self.island);
        }
    }
}

pub struct NotchWindow {
    pub window: gtk::ApplicationWindow,
    controls: NotchControls,
    clock_lbl: gtk::Label,
    power_btn: gtk::MenuButton,
    drop_hint: gtk::Label,
    peek_icon: gtk::Image,
    peek_title: gtk::Label,
    peek_body: gtk::Label,
    peek_hovered: Rc<Cell<bool>>,
    mon_dims: Rc<Cell<(f64, f64)>>,
    high_contrast: Rc<Cell<bool>>,
    last_mon_fullscreen: Cell<bool>,
    last_mon_vm_blocked: Cell<bool>,
    last_overview: Cell<bool>,
    shelf_helper: Rc<ShelfHelper>,
    shelf_list: gtk::Box,
    shelf_monitor: Option<gio::FileMonitor>,
    notif_list: gtk::Box,
    tab_notif_badge: Rc<RefCell<Option<gtk::Label>>>,
    switch_to_tab: Rc<dyn Fn(&str)>,
    rebuild_tabs: Rc<dyn Fn(&ConfigStore)>,
    rebuild_wallpaper_tab: Rc<dyn Fn()>,
    rebuild_mirror_tray: Rc<dyn Fn()>,
    sync_calendar_mode: Rc<dyn Fn(bool)>,
    sync_pill_indicators: Rc<dyn Fn()>,
    mirror_popovers: Rc<RefCell<Vec<gtk::Popover>>>,
    calendar_store: Option<CalendarStore>,
    clipboard_sig: Option<(gdk::Clipboard, glib::SignalHandlerId)>,
}

impl Drop for NotchWindow {
    fn drop(&mut self) {
        for pop in self.mirror_popovers.borrow_mut().drain(..) {
            pop.unparent();
        }
        if let Some(ref mon) = self.shelf_monitor {
            mon.cancel();
        }
        if let Some(ref cal) = self.calendar_store {
            cal.destroy_signals();
        }
        if let Some((cb, id)) = self.clipboard_sig.take() {
            cb.disconnect(id);
        }
    }
}

impl NotchWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        is_primary: bool,
        mon_snap: Option<&MonitorSnapshot>,
        blur_collapsed: GlassBackdropCache,
        blur_expanded: GlassBackdropCache,
        wallpaper_helper: Rc<RefCell<WallpaperHelper>>,
        config: Rc<RefCell<ConfigStore>>,
        init_high_contrast: bool,
        ipc: IpcClient,
    ) -> Self {
        let show_date_init = config.borrow().is_feature_enabled("showDateOnPill");
        let show_power_init = config.borrow().is_feature_enabled("showPowerButton");
        let stage_drag_init = config.borrow().is_feature_enabled("stageOnDrag");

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

        let blur_backdrop = gtk::DrawingArea::new();
        blur_backdrop.set_can_target(false);
        blur_backdrop.set_hexpand(true);
        blur_backdrop.set_vexpand(true);
        {
            let cfg_bd = Rc::clone(&config);
            let exp_bd = Rc::clone(&expanded);
            let peek_bd = Rc::clone(&peeking);
            let hc_bd = Rc::clone(&high_contrast);
            let dims_bd = Rc::clone(&mon_dims);
            let cache_col = blur_collapsed;
            let cache_exp = blur_expanded;
            blur_backdrop.set_draw_func(move |_da, cr, w, h| {
                if hc_bd.get() {
                    return;
                }
                let blur = cfg_bd.borrow().blur();
                if !blur.enabled {
                    return;
                }
                let preset = blur_preset(&blur.preset);
                let wf = w as f64;
                let hf = h as f64;
                let (mw, mh) = dims_bd.get();
                let is_large = exp_bd.get() || peek_bd.get();
                let radius = if exp_bd.get() {
                    28.0
                } else if peek_bd.get() {
                    24.0
                } else {
                    22.0
                };
                let sx = (mw - wf) * 0.5;
                let cache = if is_large { &cache_exp } else { &cache_col };
                cache.paint_notch_region(cr, wf, hf, sx, 0.0, mw, mh, radius, preset.brightness);
            });
        }

        let island = gtk::Box::new(gtk::Orientation::Vertical, 0);
        island.add_css_class("ringo-notch-island");
        island.set_halign(gtk::Align::Center);
        island.set_valign(gtk::Align::Start);

        // --- Collapsed top pill (34px tall, flush with y = 0) ---
        let pill_btn = gtk::Button::new();
        pill_btn.add_css_class("ringo-notch-pill-btn");
        pill_btn.set_has_frame(false);
        pill_btn.set_hexpand(true);

        let pill_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        pill_row.set_hexpand(true);
        pill_row.set_valign(gtk::Align::Center);

        // Left zone: 3-bar accent equalizer + clipped / marquee track title (hidden when idle).
        let music_box = gtk::Box::new(gtk::Orientation::Horizontal, 7);
        music_box.set_valign(gtk::Align::Center);
        music_box.set_visible(false);

        let eq_playing = Rc::new(Cell::new(false));
        let eq_phase = Rc::new(Cell::new(0.0_f64));
        let eq_area = gtk::DrawingArea::new();
        eq_area.add_css_class("ringo-notch-accent");
        eq_area.set_content_width(14);
        eq_area.set_content_height(12);
        eq_area.set_valign(gtk::Align::Center);
        {
            let ph = Rc::clone(&eq_phase);
            let pl = Rc::clone(&eq_playing);
            eq_area.set_draw_func(move |widget, cr, w, h| {
                let color = widget.color();
                let wf = w as f64;
                let hf = h as f64;
                let playing = pl.get();
                let t = ph.get();
                cr.set_source_rgba(
                    color.red() as f64,
                    color.green() as f64,
                    color.blue() as f64,
                    if playing { 0.96 } else { 0.55 },
                );
                for i in 0..3 {
                    let amp = if playing {
                        let phase = t + i as f64 * 1.9;
                        (0.28 + 0.68 * (0.5 + 0.5 * phase.sin())).clamp(0.22, 0.96)
                    } else {
                        [0.36, 0.52, 0.30][i]
                    };
                    let bh = (hf * amp).max(2.5);
                    let bx = i as f64 * (wf / 3.0) + 1.0;
                    let by = hf - bh;
                    cr.rectangle(bx, by, 2.5, bh);
                    let _ = cr.fill();
                }
            });
        }
        {
            let weak_eq = eq_area.downgrade();
            let weak_win_eq = window.downgrade();
            let playing_c = Rc::clone(&eq_playing);
            let expanded_c = Rc::clone(&expanded);
            let phase_c = Rc::clone(&eq_phase);
            glib::timeout_add_local(Duration::from_millis(85), move || {
                let (Some(area), Some(win)) = (weak_eq.upgrade(), weak_win_eq.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                if playing_c.get() && expanded_c.get() && win.is_visible() {
                    phase_c.set(phase_c.get() + 0.55);
                    area.queue_draw();
                }
                glib::ControlFlow::Continue
            });
        }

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
        {
            let weak_mt = music_title.downgrade();
            let weak_win_mq = window.downgrade();
            let full_c = Rc::clone(&full_track_text);
            let off_c = Rc::clone(&marquee_offset);
            let pl_c = Rc::clone(&eq_playing);
            let cfg_c = Rc::clone(&config);
            glib::timeout_add_local(Duration::from_millis(240), move || {
                let (Some(mt), Some(win)) = (weak_mt.upgrade(), weak_win_mq.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                if !win.is_visible() {
                    return glib::ControlFlow::Continue;
                }
                let full = full_c.borrow();
                if full.is_empty() {
                    return glib::ControlFlow::Continue;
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
                } else {
                    off_c.set(0);
                    if mt.text().as_str() != full.as_str() {
                        mt.set_text(&full);
                    }
                }
                glib::ControlFlow::Continue
            });
        }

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

        // --- Transient Notification / Clipboard Peek banner (430px wide) ---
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

        let header_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header_wrap.set_hexpand(true);
        header_wrap.set_valign(gtk::Align::Center);

        let tab_scroll = gtk::ScrolledWindow::new();
        tab_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        tab_scroll.set_hexpand(true);
        tab_scroll.set_propagate_natural_height(true);

        let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        tab_strip.add_css_class("ringo-notch-tab-strip");
        tab_scroll.set_child(Some(&tab_strip));
        header_wrap.append(&tab_scroll);

        let notifs: Rc<RefCell<VecDeque<NotificationItem>>> =
            Rc::new(RefCell::new(VecDeque::new()));
        let on_expand: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));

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
        };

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

        // Settings gear button -> launches standalone Notch Settings (`--notch-prefs`).
        let settings_btn = gtk::Button::new();
        settings_btn.set_has_frame(false);
        settings_btn.add_css_class("ringo-notch-header-btn");
        let set_ic = gtk::Image::from_icon_name("preferences-system-symbolic");
        set_ic.set_pixel_size(15);
        settings_btn.set_child(Some(&set_ic));
        settings_btn.set_tooltip_text(Some("ノッチの設定"));
        {
            let ctl = controls.clone();
            settings_btn.connect_clicked(move |_| {
                ctl.set_expanded(false);
                spawn_notch_prefs();
            });
        }
        header_wrap.append(&settings_btn);
        dash.append(&header_wrap);

        // Content Stack (all NotchNux tab kinds registered; header shows configured `visible_tabs()`).
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(140);
        stack.set_vhomogeneous(false);

        let active_tab_id: Rc<RefCell<String>> = Rc::new(RefCell::new({
            let vis = config.borrow().visible_tabs();
            vis.into_iter().next().unwrap_or_else(|| "media".to_string())
        }));
        let tab_btns: Rc<RefCell<Vec<(String, gtk::Button)>>> = Rc::new(RefCell::new(Vec::new()));
        let tab_notif_badge: Rc<RefCell<Option<gtk::Label>>> = Rc::new(RefCell::new(None));

        // 1. Media Tab (pure-Rust MPRIS2 + album art).
        let media_card = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        media_card.add_css_class("ringo-notch-card");
        let art_img = gtk::Image::from_icon_name("audio-x-generic-symbolic");
        art_img.set_pixel_size(56);
        let media_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
        media_col.set_hexpand(true);
        let track_lbl = gtk::Label::new(Some("再生中のメディアはありません"));
        track_lbl.add_css_class("ringo-notch-pill-label");
        track_lbl.set_xalign(0.0);
        track_lbl.set_ellipsize(pango::EllipsizeMode::End);
        let artist_lbl = gtk::Label::new(Some("MPRIS2 プレーヤー待機中"));
        artist_lbl.add_css_class("ringo-muted");
        artist_lbl.set_xalign(0.0);
        artist_lbl.set_ellipsize(pango::EllipsizeMode::End);
        let media_controls = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        media_controls.set_halign(gtk::Align::Start);
        let prev = gtk::Button::from_icon_name("media-skip-backward-symbolic");
        prev.set_has_frame(false);
        prev.connect_clicked(|_| sysinfo::media_control(MediaCmd::Previous));
        let play_btn = gtk::Button::from_icon_name("media-playback-start-symbolic");
        play_btn.set_has_frame(false);
        play_btn.connect_clicked(|_| sysinfo::media_control(MediaCmd::PlayPause));
        let next = gtk::Button::from_icon_name("media-skip-forward-symbolic");
        next.set_has_frame(false);
        next.connect_clicked(|_| sysinfo::media_control(MediaCmd::Next));
        let raise_btn = gtk::Button::from_icon_name("go-jump-symbolic");
        raise_btn.set_has_frame(false);
        raise_btn.set_tooltip_text(Some("プレーヤーを表示"));
        raise_btn.connect_clicked(|_| sysinfo::media_control(MediaCmd::Raise));
        media_controls.append(&prev);
        media_controls.append(&play_btn);
        media_controls.append(&next);
        media_controls.append(&raise_btn);
        media_col.append(&track_lbl);
        media_col.append(&artist_lbl);
        media_col.append(&media_controls);
        media_card.append(&art_img);
        media_card.append(&media_col);
        stack.add_named(&media_card, Some("media"));

        // 2. Weather Tab (live Open-Meteo Tokyo weather, async off-thread fetch).
        let weather_card = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        weather_card.add_css_class("ringo-notch-card");
        weather_card.set_valign(gtk::Align::Center);
        let weather_icon = gtk::Image::from_icon_name("weather-few-clouds-symbolic");
        weather_icon.set_pixel_size(40);
        let weather_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
        weather_col.set_hexpand(true);
        let weather_city = gtk::Label::new(Some("東京"));
        weather_city.add_css_class("ringo-notch-pill-label");
        weather_city.set_xalign(0.0);
        let weather_temp = gtk::Label::new(Some("--°"));
        weather_temp.add_css_class("ringo-widget-value");
        weather_temp.set_xalign(0.0);
        let weather_desc = gtk::Label::new(Some("天気を取得中…"));
        weather_desc.add_css_class("ringo-muted");
        weather_desc.set_xalign(0.0);
        weather_col.append(&weather_city);
        weather_col.append(&weather_temp);
        weather_col.append(&weather_desc);
        let weather_refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
        weather_refresh.set_has_frame(false);
        weather_refresh.set_valign(gtk::Align::Start);
        weather_refresh.set_tooltip_text(Some("天気を更新"));
        weather_card.append(&weather_icon);
        weather_card.append(&weather_col);
        weather_card.append(&weather_refresh);
        stack.add_named(&weather_card, Some("weather"));

        let spawn_weather_fetch = {
            let wt = weather_temp.downgrade();
            let wd = weather_desc.downgrade();
            let wi = weather_icon.downgrade();
            Rc::new(move || {
                let (tx, rx) = mpsc::channel::<Option<(String, String, String)>>();
                std::thread::Builder::new()
                    .name("ringo-notch-weather".to_string())
                    .spawn(move || {
                        let _ = tx.send(fetch_tokyo_weather());
                    })
                    .ok();
                let wt_c = wt.clone();
                let wd_c = wd.clone();
                let wi_c = wi.clone();
                glib::timeout_add_local(Duration::from_millis(400), move || {
                    let (Some(tl), Some(dl), Some(ic)) =
                        (wt_c.upgrade(), wd_c.upgrade(), wi_c.upgrade())
                    else {
                        return glib::ControlFlow::Break;
                    };
                    match rx.try_recv() {
                        Ok(Some((temp, desc, icon_name))) => {
                            tl.set_text(&temp);
                            dl.set_text(&desc);
                            ic.set_icon_name(Some(&icon_name));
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
            })
        };
        {
            let f = Rc::clone(&spawn_weather_fetch);
            weather_refresh.connect_clicked(move |_| f());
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

        // 3. System / Control Tab (live CPU / RAM / GPU + Quick Toggles + Mirrored Tray).
        let sys_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        sys_card.add_css_class("ringo-notch-card");
        let metrics_row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        metrics_row.set_homogeneous(true);
        let cpu_lbl = gtk::Label::new(Some("CPU --%"));
        cpu_lbl.add_css_class("ringo-notch-pill-label");
        let mem_lbl = gtk::Label::new(Some("RAM --%"));
        mem_lbl.add_css_class("ringo-notch-pill-label");
        let gpu_lbl = gtk::Label::new(Some("GPU --"));
        gpu_lbl.add_css_class("ringo-notch-pill-label");
        metrics_row.append(&cpu_lbl);
        metrics_row.append(&mem_lbl);
        metrics_row.append(&gpu_lbl);
        sys_card.append(&metrics_row);

        let sys_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        sys_actions.set_halign(gtk::Align::Center);
        let wifi_btn = gtk::Button::with_label("Wi-Fi");
        wifi_btn.set_has_frame(false);
        wifi_btn.add_css_class("ringo-notch-tab");
        wifi_btn.connect_clicked(|_| sysinfo::toggle_wifi());
        let bt_btn = gtk::Button::with_label("Bluetooth");
        bt_btn.set_has_frame(false);
        bt_btn.add_css_class("ringo-notch-tab");
        bt_btn.connect_clicked(|_| sysinfo::toggle_bluetooth());
        let dnd_btn = gtk::Button::with_label("おやすみ");
        dnd_btn.set_has_frame(false);
        dnd_btn.add_css_class("ringo-notch-tab");
        dnd_btn.connect_clicked(|_| {
            sysinfo::toggle_dnd();
        });
        let mute_btn = gtk::Button::with_label("消音");
        mute_btn.set_has_frame(false);
        mute_btn.add_css_class("ringo-notch-tab");
        mute_btn.connect_clicked(|_| sysinfo::toggle_sink_mute());
        sys_actions.append(&wifi_btn);
        sys_actions.append(&bt_btn);
        sys_actions.append(&dnd_btn);
        sys_actions.append(&mute_btn);
        sys_card.append(&sys_actions);

        let mirror_tray_wrap = gtk::Box::new(gtk::Orientation::Vertical, 4);
        mirror_tray_wrap.set_visible(false);
        let mirror_tray_hdr = gtk::Label::new(Some("トレイインジケーター"));
        mirror_tray_hdr.add_css_class("ringo-muted");
        mirror_tray_hdr.set_xalign(0.0);
        let mirror_tray_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        mirror_tray_box.set_halign(gtk::Align::Start);
        mirror_tray_wrap.append(&mirror_tray_hdr);
        mirror_tray_wrap.append(&mirror_tray_box);
        sys_card.append(&mirror_tray_wrap);

        let mirror_popovers: Rc<RefCell<Vec<gtk::Popover>>> = Rc::new(RefCell::new(Vec::new()));
        let rebuild_mirror_tray: Rc<dyn Fn()> = {
            let wrap_m = mirror_tray_wrap.clone();
            let box_m = mirror_tray_box.clone();
            let pops_m = Rc::clone(&mirror_popovers);
            let cfg_m = Rc::clone(&config);
            Rc::new(move || {
                // Keep open popovers alive while user interacts with them.
                if pops_m.borrow().iter().any(|p| p.is_visible()) {
                    return;
                }
                for pop in pops_m.borrow_mut().drain(..) {
                    pop.unparent();
                }
                while let Some(c) = box_m.first_child() {
                    box_m.remove(&c);
                }

                let items = tray::snapshot_items();
                if is_primary && !items.is_empty() {
                    let published: Vec<TrayMirrorItem> = items
                        .iter()
                        .map(|it| TrayMirrorItem {
                            id: format!("sni:{}", it.id),
                            label: it.effective_tooltip().unwrap_or(&it.id).to_string(),
                        })
                        .collect();
                    let _ = cfg_m.borrow_mut().publish_tray_mirror_items(&published);
                }

                let enabled = cfg_m.borrow().is_feature_enabled("mirrorTray");
                if !enabled {
                    wrap_m.set_visible(false);
                    return;
                }
                let custom = tray::snapshot_custom_icons();
                let mut count = 0usize;
                for it in &items {
                    let key = format!("sni:{}", it.id);
                    if !cfg_m.borrow().is_tray_mirror_enabled(&key) {
                        continue;
                    }
                    let (btn, pop) = tray::build_mirrored_tray_button(it, &custom);
                    box_m.append(&btn);
                    pops_m.borrow_mut().push(pop);
                    count += 1;
                }
                wrap_m.set_visible(count > 0);
            })
        };
        rebuild_mirror_tray();
        stack.add_named(&sys_card, Some("system"));

        // 4. Notifications Tab.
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
        notif_scroll.set_max_content_height(155);
        notif_scroll.set_propagate_natural_height(true);
        notif_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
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

        // 5. Calendar & Clock Tab (Japanese date + live clock + monthly grid + World Clock + GOA Agenda).
        let cal_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        cal_card.add_css_class("ringo-notch-card");
        let cal_top = gtk::Box::new(gtk::Orientation::Horizontal, 16);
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

        let calendar_store = Some(CalendarStore::new());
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
                    let empty = gtk::Label::new(Some("直近の予定はありません"));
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
        if let Some(ref store) = calendar_store {
            let pop = Rc::clone(&populate_agenda);
            store.set_on_updated(move || pop());
        }
        let sync_calendar_mode: Rc<dyn Fn(bool)> = {
            let active_c = Rc::clone(&cal_sync_active);
            let store_opt = calendar_store.clone();
            let pop = Rc::clone(&populate_agenda);
            Rc::new(move |enabled: bool| {
                let was = active_c.get();
                active_c.set(enabled);
                if let Some(ref store) = store_opt {
                    if enabled && !was {
                        store.init();
                    } else if !enabled && was {
                        store.destroy_signals();
                    }
                }
                pop();
            })
        };
        sync_calendar_mode(config.borrow().is_feature_enabled("calendarSync"));
        stack.add_named(&cal_card, Some("calendar"));

        // 6. AirDrop Shelf Tab (`~/.local/share/notchnux/shelf`).
        let shelf_helper = Rc::new(ShelfHelper::new());
        let shelf_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        shelf_card.add_css_class("ringo-notch-card");
        let drop_hint = gtk::Label::new(Some("ここにファイルをドロップして一時保管・AirDrop 送信"));
        drop_hint.add_css_class("ringo-notch-shelf-drop");
        drop_hint.add_css_class("ringo-muted");
        drop_hint.set_visible(stage_drag_init);
        shelf_card.append(&drop_hint);

        let shelf_scroll = gtk::ScrolledWindow::new();
        shelf_scroll.set_max_content_height(130);
        shelf_scroll.set_propagate_natural_height(true);
        shelf_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        let shelf_list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        shelf_scroll.set_child(Some(&shelf_list));
        shelf_card.append(&shelf_scroll);

        let shelf_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let air_btn = gtk::Button::with_label("AirDrop で送信");
        air_btn.set_has_frame(false);
        air_btn.add_css_class("ringo-notch-tab");
        air_btn.connect_clicked(|_| {
            if !sysinfo::spawn_detached_app("airdrop-rs", &[]) {
                sysinfo::spawn_detached_app("airdrop", &[]);
            }
        });
        let open_shelf_btn = gtk::Button::with_label("シェルフを開く");
        open_shelf_btn.set_has_frame(false);
        open_shelf_btn.add_css_class("ringo-notch-tab");
        {
            let sh = Rc::clone(&shelf_helper);
            open_shelf_btn.connect_clicked(move |_| {
                let dir = sh.shelf_dir();
                let dir_str = dir.to_string_lossy();
                sysinfo::spawn_detached_app("files-rs", &[dir_str.as_ref()]);
            });
        }
        let clear_shelf_btn = gtk::Button::with_label("クリア");
        clear_shelf_btn.set_has_frame(false);
        clear_shelf_btn.add_css_class("ringo-notch-tab");
        {
            let sh = Rc::clone(&shelf_helper);
            let sl = shelf_list.clone();
            clear_shelf_btn.connect_clicked(move |_| {
                sh.clear_shelf();
                populate_shelf_list(&sl, &sh);
            });
        }
        shelf_actions.append(&air_btn);
        shelf_actions.append(&open_shelf_btn);
        shelf_actions.append(&clear_shelf_btn);
        shelf_card.append(&shelf_actions);
        populate_shelf_list(&shelf_list, &shelf_helper);
        stack.add_named(&shelf_card, Some("shelf"));

        // Monitor shelf directory for external clears/changes (e.g. from Notch Settings).
        let shelf_monitor = gio::File::for_path(shelf_helper.shelf_dir())
            .monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            .ok();
        if let Some(ref mon_dir) = shelf_monitor {
            let sl = shelf_list.clone();
            let sh = Rc::clone(&shelf_helper);
            mon_dir.connect_changed(move |_, _, _, ev| {
                if matches!(
                    ev,
                    gio::FileMonitorEvent::Created
                        | gio::FileMonitorEvent::Deleted
                        | gio::FileMonitorEvent::Changed
                        | gio::FileMonitorEvent::ChangesDoneHint
                        | gio::FileMonitorEvent::MovedIn
                        | gio::FileMonitorEvent::MovedOut
                ) {
                    populate_shelf_list(&sl, &sh);
                }
            });
        }

        // 7. Studio Tab.
        let studio_card = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        studio_card.add_css_class("ringo-notch-card");
        let studio_lbl = gtk::Label::new(Some("カメラ・マイク設定"));
        studio_lbl.add_css_class("ringo-notch-pill-label");
        studio_lbl.set_hexpand(true);
        studio_lbl.set_xalign(0.0);
        let studio_open = gtk::Button::with_label("サウンド設定を開く");
        studio_open.set_has_frame(false);
        studio_open.add_css_class("ringo-notch-tab");
        studio_open.connect_clicked(|_| {
            sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "sound"]);
        });
        studio_card.append(&studio_lbl);
        studio_card.append(&studio_open);
        stack.add_named(&studio_card, Some("studio"));

        // 8. Wallpaper Tab (live filmstrip synced to `config.wallpaper()` via `WallpaperHelper`).
        let wp_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        wp_card.add_css_class("ringo-notch-card");
        let wp_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let wp_title_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        wp_title_col.set_hexpand(true);
        let wp_title_lbl = gtk::Label::new(Some("壁紙"));
        wp_title_lbl.add_css_class("ringo-notch-pill-label");
        wp_title_lbl.set_xalign(0.0);
        let wp_sub_lbl = gtk::Label::new(Some(""));
        wp_sub_lbl.add_css_class("ringo-muted");
        wp_sub_lbl.set_xalign(0.0);
        wp_sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
        wp_title_col.append(&wp_title_lbl);
        wp_title_col.append(&wp_sub_lbl);

        let wp_prev_btn = gtk::Button::from_icon_name("go-previous-symbolic");
        wp_prev_btn.set_has_frame(false);
        wp_prev_btn.set_tooltip_text(Some("前の壁紙"));
        let wp_next_btn = gtk::Button::from_icon_name("go-next-symbolic");
        wp_next_btn.set_has_frame(false);
        wp_next_btn.set_tooltip_text(Some("次の壁紙"));
        let wp_prefs_btn = gtk::Button::with_label("フォルダー設定…");
        wp_prefs_btn.set_has_frame(false);
        wp_prefs_btn.add_css_class("ringo-notch-tab");
        wp_prefs_btn.connect_clicked(|_| spawn_notch_prefs());
        wp_hdr.append(&wp_title_col);
        wp_hdr.append(&wp_prev_btn);
        wp_hdr.append(&wp_next_btn);
        wp_hdr.append(&wp_prefs_btn);
        wp_card.append(&wp_hdr);

        let wp_scroll = gtk::ScrolledWindow::new();
        wp_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        wp_scroll.set_propagate_natural_height(true);
        wp_scroll.set_max_content_height(92);
        let wp_strip = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        wp_scroll.set_child(Some(&wp_strip));
        wp_card.append(&wp_scroll);
        stack.add_named(&wp_card, Some("wallpaper"));

        let rebuild_wallpaper_tab: Rc<dyn Fn()> = {
            let strip = wp_strip.clone();
            let sub = wp_sub_lbl.clone();
            let prev_b = wp_prev_btn.clone();
            let next_b = wp_next_btn.clone();
            let wp_h = Rc::clone(&wallpaper_helper);
            let cfg_wp = Rc::clone(&config);
            let self_weak: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
            let self_weak_inner = Rc::clone(&self_weak);
            let f: Rc<dyn Fn()> = Rc::new(move || {
                while let Some(c) = strip.first_child() {
                    strip.remove(&c);
                }
                let wp_cfg = cfg_wp.borrow().wallpaper();
                if wp_cfg.folder.is_empty() {
                    sub.set_text("ノッチの設定で壁紙フォルダーを選択してください");
                    prev_b.set_sensitive(false);
                    next_b.set_sensitive(false);
                    return;
                }
                let items = {
                    let mut wh = wp_h.borrow_mut();
                    wh.configure(wp_cfg);
                    wh.get_wallpapers()
                };
                if items.is_empty() {
                    sub.set_text("このフォルダーに画像がありません");
                    prev_b.set_sensitive(false);
                    next_b.set_sensitive(false);
                    return;
                }
                prev_b.set_sensitive(items.len() > 1);
                next_b.set_sensitive(items.len() > 1);
                let cur_name = items
                    .iter()
                    .find(|i| i.current)
                    .map(|i| i.name.as_str())
                    .unwrap_or("壁紙を選択");
                sub.set_text(cur_name);

                for it in items.iter().take(24) {
                    let btn = gtk::Button::new();
                    btn.set_has_frame(false);
                    btn.add_css_class("ringo-notch-wp-thumb");
                    if it.current {
                        btn.add_css_class("active");
                    }
                    btn.set_tooltip_text(Some(&it.name));
                    let preview = wp_h.borrow().preview_path_for(&it.path);
                    let pic = gtk::Picture::for_filename(&preview);
                    pic.set_size_request(92, 56);
                    pic.set_content_fit(gtk::ContentFit::Cover);
                    btn.set_child(Some(&pic));

                    let p = it.path.clone();
                    let wh_c = Rc::clone(&wp_h);
                    let cb_c = Rc::clone(&self_weak_inner);
                    btn.connect_clicked(move |_| {
                        wh_c.borrow_mut().set_wallpaper(&p);
                        if let Some(ref rerun) = *cb_c.borrow() {
                            rerun();
                        }
                    });
                    strip.append(&btn);
                }
            });
            *self_weak.borrow_mut() = Some(Rc::clone(&f));
            f
        };
        {
            let wh = Rc::clone(&wallpaper_helper);
            let rw = Rc::clone(&rebuild_wallpaper_tab);
            wp_prev_btn.connect_clicked(move |_| {
                wh.borrow_mut().step(-1);
                rw();
            });
        }
        {
            let wh = Rc::clone(&wallpaper_helper);
            let rw = Rc::clone(&rebuild_wallpaper_tab);
            wp_next_btn.connect_clicked(move |_| {
                wh.borrow_mut().step(1);
                rw();
            });
        }

        let switch_to_tab: Rc<dyn Fn(&str)> = {
            let st_c = stack.clone();
            let btns_c = Rc::clone(&tab_btns);
            let cur_c = Rc::clone(&active_tab_id);
            let sh_c = Rc::clone(&shelf_helper);
            let sl_c = shelf_list.clone();
            let rw_c = Rc::clone(&rebuild_wallpaper_tab);
            let rm_c = Rc::clone(&rebuild_mirror_tray);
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
                match target_id {
                    "shelf" => populate_shelf_list(&sl_c, &sh_c),
                    "wallpaper" => rw_c(),
                    "system" => rm_c(),
                    _ => {}
                }
            })
        };

        {
            let sh_e = Rc::clone(&shelf_helper);
            let sl_e = shelf_list.clone();
            let rw_e = Rc::clone(&rebuild_wallpaper_tab);
            let rm_e = Rc::clone(&rebuild_mirror_tray);
            let cur_e = Rc::clone(&active_tab_id);
            *on_expand.borrow_mut() = Some(Rc::new(move || {
                match cur_e.borrow().as_str() {
                    "shelf" => populate_shelf_list(&sl_e, &sh_e),
                    "wallpaper" => rw_e(),
                    "system" => rm_e(),
                    _ => {}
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
            Rc::new(move |cfg: &ConfigStore| {
                while let Some(c) = strip.first_child() {
                    strip.remove(&c);
                }
                btns.borrow_mut().clear();
                *badge_slot.borrow_mut() = None;

                let mut visible = cfg.visible_tabs();
                if visible.is_empty() {
                    visible.push("media".to_string());
                }
                let mut current = cur.borrow().clone();
                if !visible.iter().any(|t| t == &current) {
                    current = visible[0].clone();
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
                st_c.set_visible_child_name(&current);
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

        // GTK DropTarget directly on the island accepts dragged files only when `stageOnDrag` is true.
        let drop_target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
        drop_target.set_types(&[gdk::FileList::static_type(), String::static_type()]);
        {
            let sh_d = Rc::clone(&shelf_helper);
            let sl_d = shelf_list.clone();
            let sw_d = Rc::clone(&switch_to_tab);
            let ctl_d = controls.clone();
            let dh_d = drop_hint.clone();
            let cfg_d = Rc::clone(&config);
            drop_target.connect_enter(move |_, _, _| {
                if !cfg_d.borrow().is_feature_enabled("stageOnDrag") {
                    return gdk::DragAction::empty();
                }
                dh_d.add_css_class("drag-hover");
                gdk::DragAction::COPY
            });
            let dh_l = drop_hint.clone();
            drop_target.connect_leave(move |_| {
                dh_l.remove_css_class("drag-hover");
            });
            let dh_drop = drop_hint.clone();
            let cfg_drop = Rc::clone(&config);
            drop_target.connect_drop(move |_, val, _, _| {
                dh_drop.remove_css_class("drag-hover");
                if !cfg_drop.borrow().is_feature_enabled("stageOnDrag") {
                    return false;
                }
                let mut added = false;
                if let Ok(fl) = val.get::<gdk::FileList>() {
                    for f in fl.files() {
                        if let Some(p) = f.path() {
                            added |= sh_d.add_file(&p.display().to_string());
                        }
                    }
                } else if let Ok(s) = val.get::<String>() {
                    for line in s.lines() {
                        let t = line.trim();
                        if !t.is_empty() && !t.starts_with('#') {
                            added |= sh_d.add_file(t);
                        }
                    }
                }
                if added {
                    populate_shelf_list(&sl_d, &sh_d);
                    sw_d("shelf");
                    ctl_d.set_expanded(true);
                }
                added
            });
        }
        island.add_controller(drop_target);

        // Clipboard auto-staging (`stageOnClipboard` & `singleClipboardItem`) on primary Notch only.
        let clipboard_sig = if is_primary {
            gdk::Display::default().map(|display| {
                let clipboard = display.clipboard();
                let cfg_cb = Rc::clone(&config);
                let sh_cb = Rc::clone(&shelf_helper);
                let sl_cb = shelf_list.clone();
                let ctl_cb = controls.clone();
                let pi_cb = peek_icon.clone();
                let pt_cb = peek_title.clone();
                let pb_cb = peek_body.clone();
                let hov_cb = Rc::clone(&peek_hovered);
                let last_staged: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
                let id = clipboard.connect_changed(move |cb| {
                    let (stage_on, single_item) = {
                        let c = cfg_cb.borrow();
                        (
                            c.is_feature_enabled("stageOnClipboard"),
                            c.is_feature_enabled("singleClipboardItem"),
                        )
                    };
                    if !stage_on {
                        return;
                    }
                    let sh = Rc::clone(&sh_cb);
                    let sl = sl_cb.clone();
                    let ctl = ctl_cb.clone();
                    let pi = pi_cb.clone();
                    let pt = pt_cb.clone();
                    let pb = pb_cb.clone();
                    let hov = Rc::clone(&hov_cb);
                    let last = Rc::clone(&last_staged);
                    cb.read_text_async(gio::Cancellable::NONE, move |res| {
                        let Ok(Some(gtext)) = res else {
                            return;
                        };
                        let text = gtext.trim().to_string();
                        if text.is_empty() || *last.borrow() == text {
                            return;
                        }
                        *last.borrow_mut() = text.clone();
                        if single_item {
                            sh.clear_shelf();
                        }
                        let added = if let Some(path_str) = text.strip_prefix("file://") {
                            let decoded = path_str.trim();
                            sh.add_file(&format!("file://{decoded}"))
                        } else {
                            sh.add_text_snippet(&text)
                        };
                        if added {
                            populate_shelf_list(&sl, &sh);
                            if !ctl.expanded.get() {
                                let preview: String = text.chars().take(42).collect();
                                show_transient_peek(
                                    &ctl,
                                    &pi,
                                    &pt,
                                    &pb,
                                    &hov,
                                    "edit-copy-symbolic",
                                    "コピーをシェルフに保存しました",
                                    &preview,
                                    Duration::from_secs(3),
                                );
                            }
                        }
                    });
                });
                (clipboard, id)
            })
        } else {
            None
        };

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

        // Keep Wayland input region tightly fitted to the visible dark island on map.
        {
            let win_m = window.clone();
            let isl_m = island.clone();
            window.connect_map(move |_| {
                schedule_input_region_sync(&win_m, &isl_m);
            });
        }

        let sync_pill_indicators: Rc<dyn Fn()> = {
            let pl = clock_lbl.clone();
            let bb = batt_box.clone();
            let bi = batt_icon.clone();
            let bl = batt_lbl.clone();
            let pb = priv_box.clone();
            let mi = mic_priv.clone();
            let ci = cam_priv.clone();
            let cfg_p = Rc::clone(&config);
            let ctl_p = controls.clone();
            Rc::new(move || {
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
                let t = sysinfo::snapshot();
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

                mi.remove_css_class("priv-green");
                mi.remove_css_class("priv-orange");
                mi.remove_css_class("priv-red");
                let mut any_priv = false;
                if show_priv {
                    if t.audio_in.muted {
                        mi.set_icon_name(Some("microphone-disabled-symbolic"));
                        mi.add_css_class("priv-red");
                        mi.set_visible(true);
                        any_priv = true;
                    } else if t.mic_in_use {
                        mi.set_icon_name(Some("audio-input-microphone-symbolic"));
                        mi.add_css_class("priv-orange");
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
        let weak_track = track_lbl.downgrade();
        let weak_artist = artist_lbl.downgrade();
        let weak_play = play_btn.downgrade();
        let weak_art = art_img.downgrade();
        let weak_eq = eq_area.downgrade();
        let weak_cpu = cpu_lbl.downgrade();
        let weak_mem = mem_lbl.downgrade();
        let weak_gpu = gpu_lbl.downgrade();
        let weak_wifi = wifi_btn.downgrade();
        let weak_bt = bt_btn.downgrade();
        let weak_dnd = dnd_btn.downgrade();
        let weak_mute = mute_btn.downgrade();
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
        let sync_pill_loop = Rc::clone(&sync_pill_indicators);
        let rebuild_mirror_loop = Rc::clone(&rebuild_mirror_tray);
        let last_art_url: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
        let mut last_music_visible = false;
        let mut last_tray_rev = u64::MAX;

        let refresh_dashboard: Rc<dyn Fn(&sysinfo::SystemTelemetry, chrono::DateTime<Local>)> = {
            let weak_track = weak_track.clone();
            let weak_artist = weak_artist.clone();
            let weak_play = weak_play.clone();
            let weak_art = weak_art.clone();
            let weak_cpu = weak_cpu.clone();
            let weak_mem = weak_mem.clone();
            let weak_gpu = weak_gpu.clone();
            let weak_wifi = weak_wifi.clone();
            let weak_bt = weak_bt.clone();
            let weak_dnd = weak_dnd.clone();
            let weak_mute = weak_mute.clone();
            let weak_date = weak_date.clone();
            let weak_clock_big = weak_clock_big.clone();
            let weak_world = weak_world.clone();
            let weak_cal_slot = weak_cal_slot.clone();
            let cal_ymd_d = Rc::clone(&cal_ymd_loop);
            let cal_store_d = calendar_store.clone();
            let last_art_d = Rc::clone(&last_art_url);
            Rc::new(move |t: &sysinfo::SystemTelemetry, now: chrono::DateTime<Local>| {
                let has_media = t.media.has_track();
                if has_media {
                    if let Some(tl) = weak_track.upgrade() {
                        if tl.text().as_str() != t.media.title {
                            tl.set_text(&t.media.title);
                        }
                    }
                    if let Some(al) = weak_artist.upgrade() {
                        let sub = if t.media.album.is_empty() {
                            t.media.artist.clone()
                        } else if t.media.artist.is_empty() {
                            t.media.album.clone()
                        } else {
                            format!("{} — {}", t.media.artist, t.media.album)
                        };
                        if al.text().as_str() != sub {
                            al.set_text(&sub);
                        }
                    }
                } else {
                    if let Some(tl) = weak_track.upgrade() {
                        if tl.text().as_str() != "再生中のメディアはありません" {
                            tl.set_text("再生中のメディアはありません");
                        }
                    }
                    if let Some(al) = weak_artist.upgrade() {
                        if al.text().as_str() != "MPRIS2 プレーヤー待機中" {
                            al.set_text("MPRIS2 プレーヤー待機中");
                        }
                    }
                }
                if let Some(pb) = weak_play.upgrade() {
                    let want_icon = if t.media.playing {
                        "media-playback-pause-symbolic"
                    } else {
                        "media-playback-start-symbolic"
                    };
                    if pb.icon_name().as_deref() != Some(want_icon) {
                        pb.set_icon_name(want_icon);
                    }
                }
                if *last_art_d.borrow() != t.media.art_url {
                    *last_art_d.borrow_mut() = t.media.art_url.clone();
                    if let Some(ai) = weak_art.upgrade() {
                        if let Some(path_str) = t.media.art_url.strip_prefix("file://") {
                            let p = PathBuf::from(path_str);
                            if let Ok(pix) = gdk_pixbuf::Pixbuf::from_file_at_scale(&p, 56, 56, true) {
                                let tex = gdk::Texture::for_pixbuf(&pix);
                                ai.set_paintable(Some(&tex));
                            } else {
                                ai.set_icon_name(Some("audio-x-generic-symbolic"));
                            }
                        } else {
                            ai.set_icon_name(Some("audio-x-generic-symbolic"));
                        }
                    }
                }

                // System metrics + quick toggles.
                if let Some(cl) = weak_cpu.upgrade() {
                    let s = format!("CPU {:.0}%", t.cpu_percent);
                    if cl.text().as_str() != s {
                        cl.set_text(&s);
                    }
                }
                if let Some(ml) = weak_mem.upgrade() {
                    let s = format!(
                        "RAM {:.1}/{:.0} GB ({:.0}%)",
                        t.mem_used_gb, t.mem_total_gb, t.mem_percent
                    );
                    if ml.text().as_str() != s {
                        ml.set_text(&s);
                    }
                }
                if let Some(gl) = weak_gpu.upgrade() {
                    let gtxt = match (t.gpu_percent, t.gpu_temp_c) {
                        (Some(u), Some(c)) => format!("GPU {:.0}% ({:.0}°C)", u, c),
                        (Some(u), None) => format!("GPU {:.0}%", u),
                        (None, Some(c)) => format!("GPU {:.0}°C", c),
                        (None, None) => "GPU 待機中".to_string(),
                    };
                    if gl.text().as_str() != gtxt {
                        gl.set_text(&gtxt);
                    }
                }
                if let Some(wb) = weak_wifi.upgrade() {
                    if t.wifi.enabled && t.wifi.connected {
                        wb.add_css_class("active");
                    } else {
                        wb.remove_css_class("active");
                    }
                }
                if let Some(bb) = weak_bt.upgrade() {
                    if t.bluetooth.powered {
                        bb.add_css_class("active");
                    } else {
                        bb.remove_css_class("active");
                    }
                }
                if let Some(db) = weak_dnd.upgrade() {
                    if t.dnd {
                        db.add_css_class("active");
                    } else {
                        db.remove_css_class("active");
                    }
                }
                if let Some(mb) = weak_mute.upgrade() {
                    if t.audio_out.muted {
                        mb.add_css_class("active");
                    } else {
                        mb.remove_css_class("active");
                    }
                }

                // Calendar & Clock tab.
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
            let refresh_on_exp = Rc::clone(&refresh_dashboard);
            let cal_store_exp = calendar_store.clone();
            *controls.on_expand.borrow_mut() = Some(Rc::new(move || {
                if let Some(prev) = prev_on_expand.as_ref() {
                    prev();
                }
                if let Some(ref cal) = cal_store_exp {
                    cal.refresh_if_stale(300);
                }
                let t = sysinfo::snapshot();
                refresh_on_exp(&t, Local::now());
            }));
        }

        let refresh_loop = Rc::clone(&refresh_dashboard);
        glib::timeout_add_seconds_local(1, move || {
            if weak_clock_pill.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            let Some(win) = weak_window.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !win.is_visible() {
                return glib::ControlFlow::Continue;
            }

            sync_pill_loop();

            let tray_rev = tray::tray_revision();
            if tray_rev != last_tray_rev {
                last_tray_rev = tray_rev;
                rebuild_mirror_loop();
            }

            let now = Local::now();
            let t = sysinfo::snapshot();

            // Pill left music zone (only visible when MPRIS2 track exists).
            let has_media = t.media.has_track();
            let playing_changed = eq_flag.get() != t.media.playing;
            eq_flag.set(t.media.playing);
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
                    schedule_input_region_sync(&win, &isl);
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
                refresh_loop(&t, now);
            }

            glib::ControlFlow::Continue
        });

        window.present();

        Self {
            window,
            controls,
            clock_lbl,
            power_btn,
            drop_hint,
            peek_icon,
            peek_title,
            peek_body,
            peek_hovered,
            mon_dims,
            high_contrast,
            last_mon_fullscreen: Cell::new(mon_snap.is_some_and(|m| m.fullscreen)),
            last_mon_vm_blocked: Cell::new(mon_snap.is_some_and(|m| m.vm_blocked)),
            last_overview: Cell::new(false),
            shelf_helper,
            shelf_list,
            shelf_monitor,
            notif_list,
            tab_notif_badge,
            switch_to_tab,
            rebuild_tabs,
            rebuild_wallpaper_tab,
            rebuild_mirror_tray,
            sync_calendar_mode,
            sync_pill_indicators,
            mirror_popovers,
            calendar_store,
            clipboard_sig,
        }
    }

    pub fn apply_config(&self, high_contrast: bool) {
        self.high_contrast.set(high_contrast);
        let (show_power, stage_drag, notif_peek, cal_sync, show_date) = {
            let cfg = self.controls.config.borrow();
            (
                cfg.is_feature_enabled("showPowerButton"),
                cfg.is_feature_enabled("stageOnDrag"),
                cfg.is_feature_enabled("notifPeek"),
                cfg.is_feature_enabled("calendarSync"),
                cfg.is_feature_enabled("showDateOnPill"),
            )
        };
        (self.rebuild_tabs)(&self.controls.config.borrow());
        self.power_btn.set_visible(show_power);
        self.drop_hint.set_visible(stage_drag);
        self.clock_lbl
            .set_text(&format_pill_clock(Local::now(), show_date));
        if !notif_peek {
            self.controls.clear_peek();
        }
        (self.sync_pill_indicators)();
        (self.sync_calendar_mode)(cal_sync);
        (self.rebuild_mirror_tray)();
        (self.rebuild_wallpaper_tab)();
        populate_shelf_list(&self.shelf_list, &self.shelf_helper);
        self.controls.blur_backdrop.queue_draw();
        self.sync_visibility();
        if !self.controls.expanded.get() {
            self.window.set_default_size(1, 1);
            self.window.queue_resize();
        }
        schedule_input_region_sync(&self.window, &self.controls.island);
    }

    pub fn refresh_backdrop(&self) {
        self.controls.blur_backdrop.queue_draw();
    }

    pub fn add_dropped_files(&self, uris: &[String]) {
        if !self.controls.config.borrow().is_feature_enabled("stageOnDrag") {
            return;
        }
        let mut added = false;
        for u in uris {
            added |= self.shelf_helper.add_file(u);
        }
        if added {
            populate_shelf_list(&self.shelf_list, &self.shelf_helper);
            (self.switch_to_tab)("shelf");
            self.controls.set_expanded(true);
        }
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

    pub fn collapse(&self) {
        self.controls.set_expanded(false);
    }

    pub fn set_expanded_for_test(&self, expanded: bool) {
        self.controls.set_expanded(expanded);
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
            self.controls.blur_backdrop.queue_draw();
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
    schedule_input_region_sync(&controls.window, &controls.island);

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
        schedule_input_region_sync(&ctl.window, &ctl.island);
        glib::ControlFlow::Break
    });
    *controls.peek_source.borrow_mut() = Some(src);
}

fn build_power_popover(ipc: IpcClient, controls: NotchControls) -> gtk::Popover {
    let pop = gtk::Popover::new();
    pop.add_css_class("ringo-menu-popover");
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

fn populate_shelf_list(list: &gtk::Box, helper: &Rc<ShelfHelper>) {
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let files = helper.get_files();
    if files.is_empty() {
        let empty = gtk::Label::new(Some("シェルフは空です"));
        empty.add_css_class("ringo-muted");
        empty.set_xalign(0.0);
        list.append(&empty);
        return;
    }
    for f in files.iter().take(12) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let ic = gtk::Image::from_icon_name(&f.icon_name);
        ic.set_pixel_size(16);
        let name = gtk::Label::new(Some(&format!("{} ({})", f.name, f.size_str)));
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(pango::EllipsizeMode::End);

        let open_btn = gtk::Button::from_icon_name("document-open-symbolic");
        open_btn.set_has_frame(false);
        open_btn.set_tooltip_text(Some("開く"));
        let p_open = f.path.clone();
        open_btn.connect_clicked(move |_| {
            let p_str = p_open.to_string_lossy();
            sysinfo::spawn_detached_app("xdg-open", &[p_str.as_ref()]);
        });

        let rm_btn = gtk::Button::from_icon_name("window-close-symbolic");
        rm_btn.set_has_frame(false);
        rm_btn.set_tooltip_text(Some("シェルフから削除"));
        let p_rm = f.path.clone();
        let list_c = list.clone();
        let sh_c = Rc::clone(helper);
        rm_btn.connect_clicked(move |_| {
            let _ = std::fs::remove_file(&p_rm);
            populate_shelf_list(&list_c, &sh_c);
        });

        row.append(&ic);
        row.append(&name);
        row.append(&open_btn);
        row.append(&rm_btn);
        list.append(&row);
    }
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
        return;
    }

    for n in items.iter().take(10) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        col.set_hexpand(true);
        let title = gtk::Label::new(Some(&n.summary));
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
