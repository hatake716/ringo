//! Per-monitor 28px macOS top menu bar (`Layer::Top`, exclusive zone = 28, namespace `ringo-glass-panel`).
//! Modeled directly on `desktop/ringo/extensions/ringo-desktop/stylesheet.css` & `lib/menu-bar.js`.
//! Integrates Ringo Logo Apple Menu (with shortcut hints), horizontal virtual-desktop dot indicators
//! matching the left workspace bar, Fcitx5 IME indicator (`あ`/`A`), Spotlight trigger, live
//! Volume/Wi-Fi/Bluetooth/Battery/DND status indicators, Control Center toggle, and Japanese Clock.
//! (3rd-party SNI system tray icons are consolidated inside the Notch Control tab.)

use chrono::{Datelike, Local, Timelike, Weekday};
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use ringo_ipc::{
    AppearanceMode, CompositorCommand, MonitorSnapshot, OverviewMode, WindowSnapshot,
    WorkspaceSnapshot,
};
use std::cell::Cell;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::app_resolver;
use crate::glass::{make_dynamic_glass_backdrop, GlassBackdropCache, GpuGlassBackdrop};
use crate::ipc_client::IpcClient;
use crate::style::{bar_alpha, PanelCornerStyle};
use crate::sysinfo;

pub const PANEL_HEIGHT: i32 = 28;
pub const LEFT_BAR_WIDTH: i32 = PANEL_HEIGHT;
pub const LEFT_BAR_APP_ICON_SIZE: i32 = 18;
/// Matches macOS 27 window corner radius (`ringo-gtk4.css:1318`, `scene.rs:1335`).
pub const INNER_CORNER_RADIUS: i32 = 20;
/// Matches compositor window squircle SDF smoothing (`scene.rs:1779`, `n = mix(2, 4, 0.55) = 3.1`).
pub const INNER_CORNER_SQUIRCLE_SMOOTHING: f64 = 0.55;

static IME_ACTIVE: AtomicBool = AtomicBool::new(false);
static IME_POLLER_STARTED: AtomicBool = AtomicBool::new(false);

fn ensure_ime_poller() {
    if IME_POLLER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            let mut proxy: Option<zbus::Proxy<'static>> = None;
            let mut backoff = ringo_ipc::AdaptiveInterval::new(600, 10_000);
            let mut prev_ime = IME_ACTIVE.load(Ordering::Relaxed);
            loop {
                let changed = if let Some(ref p) = proxy {
                    match p.call::<_, _, i32>("State", &()).await {
                        Ok(state) => {
                            let active = state == 2;
                            IME_ACTIVE.store(active, Ordering::Relaxed);
                            let diff = active != prev_ime;
                            prev_ime = active;
                            diff
                        }
                        Err(_) => {
                            IME_ACTIVE.store(false, Ordering::Relaxed);
                            proxy = None;
                            prev_ime = false;
                            false
                        }
                    }
                } else {
                    if let Some(conn) = sysinfo::session_connection().await {
                        proxy = zbus::Proxy::new(
                            &conn,
                            "org.fcitx.Fcitx5",
                            "/controller",
                            "org.fcitx.Fcitx.Controller1",
                        )
                        .await
                        .ok();
                    }
                    false
                };
                let pressure = ringo_ipc::PressureLevel::from_u8(
                    sysinfo::current_pressure_level_u8(),
                );
                if changed {
                    backoff.note_change();
                } else {
                    backoff.note_unchanged();
                }
                let sleep_dur = backoff.next_delay(pressure);
                tokio::time::sleep(sleep_dur).await;
            }
        });
    }
}

/// Canonical 20×20 unbitten Ringo emblem silhouette shared via `ringo_common::emblem`
/// with greetd/tuigreet, fastfetch, Plymouth, and About This Computer.
fn ringo_emblem_grid() -> &'static (usize, usize, Vec<(usize, usize, usize)>) {
    static GRID: OnceLock<(usize, usize, Vec<(usize, usize, usize)>)> = OnceLock::new();
    GRID.get_or_init(ringo_common::emblem::silhouette_spans)
}

fn draw_ringo_emblem_box(
    cr: &cairo::Context,
    w: i32,
    h: i32,
    size: f64,
    y_nudge: f64,
    color: gdk::RGBA,
) {
    let (cols, rows, spans) = ringo_emblem_grid();
    if *cols == 0 || *rows == 0 {
        return;
    }
    cr.set_source_rgba(
        color.red() as f64,
        color.green() as f64,
        color.blue() as f64,
        color.alpha() as f64,
    );
    let box_sz = size.min(w as f64).min(h as f64).max(1.0);
    let cell = (box_sz / (*cols as f64)).min(box_sz / (*rows as f64));
    let gw = (*cols as f64) * cell;
    let gh = (*rows as f64) * cell;
    let ox = ((w as f64) - gw) * 0.5;
    let oy = (((h as f64) - gh) * 0.5 + y_nudge).clamp(0.0, ((h as f64) - gh).max(0.0));
    for &(row, x_start, x_end) in spans {
        let x0 = ox + (x_start as f64) * cell;
        let x1 = ox + (x_end as f64) * cell;
        let y0 = oy + (row as f64) * cell;
        let y1 = oy + ((row + 1) as f64) * cell;
        cr.move_to(x0, y0);
        cr.line_to(x1, y0);
        cr.line_to(x1, y1);
        cr.line_to(x0, y1);
        cr.close_path();
    }
    let _ = cr.fill();
}

#[allow(dead_code)]
fn draw_ringo_emblem(cr: &cairo::Context, w: i32, h: i32, color: gdk::RGBA) {
    draw_ringo_emblem_box(cr, w, h, w.min(h) as f64, 0.0, color);
}

/// Draws the canonical 20×20 unbitten Ringo emblem SSOT using the current CSS foreground color
/// so it stays synchronized with the system tray icons and adaptive Light/Dark contrast.
fn build_ringo_logo_glyph() -> gtk::DrawingArea {
    let da = gtk::DrawingArea::new();
    da.add_css_class("ringo-panel-glyph");
    da.set_content_width(16);
    da.set_content_height(16);
    da.set_halign(gtk::Align::Center);
    da.set_valign(gtk::Align::Center);
    da.set_draw_func(|widget, cr, w, h| {
        draw_ringo_emblem_box(cr, w, h, 15.0, -0.5, widget.color());
    });
    da
}

/// Draws the authentic macOS twin-toggle Control Center glyph (`macos-control-center-symbolic.svg`)
/// using the current CSS foreground color so it dynamically tracks Light/Dark adaptive contrast.
fn build_control_center_glyph() -> gtk::DrawingArea {
    let da = gtk::DrawingArea::new();
    da.add_css_class("ringo-panel-glyph");
    da.set_content_width(14);
    da.set_content_height(14);
    da.set_halign(gtk::Align::Center);
    da.set_valign(gtk::Align::Center);
    da.set_draw_func(|widget, cr, w, h| {
        let color = widget.color();
        cr.set_source_rgba(
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
            color.alpha() as f64,
        );
        let s = (w.min(h) as f64) / 16.0;
        let _ = cr.save();
        cr.scale(s, s);

        let draw_toggle = |cy: f64, knob_right: bool| {
            let r = 3.0_f64;
            let x0 = 4.0_f64;
            let x1 = 12.0_f64;
            cr.set_line_width(1.25);
            cr.new_sub_path();
            cr.arc(x1, cy, r - 0.6, -std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2);
            cr.arc(x0, cy, r - 0.6, std::f64::consts::FRAC_PI_2, 3.0 * std::f64::consts::FRAC_PI_2);
            cr.close_path();
            let _ = cr.stroke();

            let kx = if knob_right { x1 } else { x0 };
            cr.new_sub_path();
            cr.arc(kx, cy, 1.85, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        };

        draw_toggle(4.5, true);
        draw_toggle(11.5, false);
        let _ = cr.restore();
    });
    da
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarSpaceItem {
    pub target_workspace: usize,
    pub col: usize,
    pub name: String,
    pub is_fullscreen: bool,
}

/// Computes the horizontal spaces in the active row and the active dot index for `monitor_slot`
/// (ordered left-to-right identically to `ringo-comp::RingoState::ordered_outputs()`).
pub fn build_top_bar_spaces(
    workspaces: &[WorkspaceSnapshot],
    active_workspace: usize,
    monitor_slot: usize,
) -> (Vec<TopBarSpaceItem>, usize) {
    let (active_row, active_col) = workspaces
        .iter()
        .find(|w| w.index == active_workspace)
        .map(|w| (w.row, w.col))
        .unwrap_or((0, 0));

    let mut row_spaces: Vec<&WorkspaceSnapshot> = workspaces
        .iter()
        .filter(|w| w.row == active_row)
        .collect();
    row_spaces.sort_by_key(|w| w.col);

    if row_spaces.is_empty() {
        return (
            vec![TopBarSpaceItem {
                target_workspace: 0,
                col: 0,
                name: String::new(),
                is_fullscreen: false,
            }],
            0,
        );
    }

    let active_pos = row_spaces
        .iter()
        .position(|w| w.col == active_col)
        .unwrap_or(0);
    let mon_active_pos = active_pos
        .saturating_add(monitor_slot)
        .min(row_spaces.len() - 1);

    let items = row_spaces
        .iter()
        .enumerate()
        .map(|(pos, ws)| {
            let target_pos = pos.saturating_sub(monitor_slot);
            TopBarSpaceItem {
                target_workspace: row_spaces[target_pos].index,
                col: ws.col,
                name: ws.name.clone(),
                is_fullscreen: ws.is_fullscreen_space,
            }
        })
        .collect();

    (items, mon_active_pos)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftBarAppItem {
    pub window_id: u64,
    pub desktop_id: Option<String>,
    pub display_name: String,
    pub title: String,
    pub focused: bool,
    pub minimized: bool,
}

fn fallback_window_display_name(w: &WindowSnapshot) -> String {
    let app_id = w.app_id.trim();
    if !app_id.is_empty() {
        let seg = app_id.rsplit('.').next().unwrap_or(app_id);
        let mut chars = seg.chars();
        if let Some(first) = chars.next() {
            return format!("{}{}", first.to_uppercase(), chars.as_str());
        }
    }
    let wm_class = w.wm_class.trim();
    if !wm_class.is_empty() {
        return wm_class.to_string();
    }
    let wm_instance = w.wm_class_instance.trim();
    if !wm_instance.is_empty() {
        return wm_instance.to_string();
    }
    let title = w.title.trim();
    if !title.is_empty() {
        return title.chars().take(24).collect();
    }
    "App".to_string()
}

pub fn build_left_bar_open_apps_with<F>(
    windows: &[WindowSnapshot],
    mut resolve: F,
) -> Vec<LeftBarAppItem>
where
    F: FnMut(&WindowSnapshot) -> Option<(String, String)>,
{
    let mut items: Vec<LeftBarAppItem> = Vec::with_capacity(windows.len());

    for w in windows {
        if app_resolver::is_shell_ui_app_id(&w.app_id) {
            continue;
        }
        let (desktop_id, display_name) = if let Some((did, name)) = resolve(w) {
            let trimmed_name = name.trim();
            let resolved_name = if trimmed_name.is_empty() {
                fallback_window_display_name(w)
            } else {
                trimmed_name.to_string()
            };
            (Some(did), resolved_name)
        } else {
            (None, fallback_window_display_name(w))
        };

        items.push(LeftBarAppItem {
            window_id: w.id,
            desktop_id,
            display_name,
            title: w.title.trim().to_string(),
            focused: w.focused,
            minimized: w.minimized,
        });
    }

    items
}

pub fn build_left_bar_open_apps(
    windows: &[WindowSnapshot],
    favorites: &[String],
) -> Vec<LeftBarAppItem> {
    build_left_bar_open_apps_with(windows, |w| {
        app_resolver::resolve_window_record(w, favorites).map(|rec| {
            let name = if rec.name.trim().is_empty() {
                app_resolver::resolve_desktop_display_name(&rec.desktop_id)
            } else {
                rec.name
            };
            (rec.desktop_id, name)
        })
    })
}

fn format_left_bar_app_tooltip(item: &LeftBarAppItem) -> String {
    let base = if !item.title.is_empty() && !item.title.eq_ignore_ascii_case(&item.display_name) {
        format!("{} — {}", item.display_name, item.title)
    } else {
        item.display_name.clone()
    };
    if item.minimized {
        format!("{base} (最小化)")
    } else {
        base
    }
}

fn left_bar_apps_scroll_max_height(left_h: i32) -> i32 {
    ((left_h - 120) / 2).max(48)
}

pub struct PanelWindow {
    pub _monitor_name: String,
    pub window: gtk::ApplicationWindow,
    overlay: gtk::Overlay,
    bar: gtk::CenterBox,
    clock_btn: gtk::Button,
    backdrop: GpuGlassBackdrop,
    logo_glyph: gtk::DrawingArea,
    cc_glyph: gtk::DrawingArea,
    mon_dims: Rc<Cell<(f64, f64)>>,
    top_bar_spaces_box: gtk::Box,
    top_bar_spaces_state: std::cell::RefCell<(Vec<TopBarSpaceItem>, usize)>,
    top_bar_space_buttons: Rc<std::cell::RefCell<Vec<gtk::Button>>>,
    top_scroll_strip: gtk::ApplicationWindow,
    left_bar: gtk::ApplicationWindow,
    left_bar_overlay: gtk::Overlay,
    left_bar_backdrop: GpuGlassBackdrop,
    left_bar_box: gtk::CenterBox,
    left_bar_apps_scroll: gtk::ScrolledWindow,
    left_bar_apps_box: gtk::Box,
    left_bar_apps_key: std::cell::RefCell<String>,
    left_bar_apps_items: Rc<std::cell::RefCell<Vec<LeftBarAppItem>>>,
    left_bar_app_buttons: Rc<std::cell::RefCell<Vec<gtk::Button>>>,
    left_bar_rows_box: gtk::Box,
    left_bar_top_offset: Rc<Cell<f64>>,
    left_bar_rows_state: Cell<(usize, usize)>,
    left_bar_row_buttons: Rc<std::cell::RefCell<Vec<gtk::Button>>>,
    left_bar_ipc: IpcClient,
    corner_win: gtk::ApplicationWindow,
    corner_area: gtk::DrawingArea,
    corner_style: Rc<Cell<PanelCornerStyle>>,
    hide_panel: Cell<bool>,
    reclaim_space: Cell<bool>,
    user_hidden: Cell<bool>,
    top_scroll: Cell<bool>,
    last_mon_vis: Cell<bool>,
    last_overview: Rc<Cell<bool>>,
    last_vis_state: Cell<Option<(bool, bool, bool, bool, bool, i32, i32, bool, bool, bool)>>,
    last_hide_date_menu: Cell<Option<bool>>,
    last_dark_glyph: Cell<Option<bool>>,
}

impl Drop for PanelWindow {
    fn drop(&mut self) {
        self.top_scroll_strip.set_visible(false);
        self.top_scroll_strip.destroy();
        self.corner_win.set_visible(false);
        self.corner_win.destroy();
        self.left_bar.set_visible(false);
        self.left_bar.destroy();
    }
}

impl PanelWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        monitor_name: String,
        mon_snap: Option<&MonitorSnapshot>,
        glass_cache: GlassBackdropCache,
        ipc: IpcClient,
        on_toggle_cc: Rc<dyn Fn()>,
        on_toggle_nc: Rc<dyn Fn()>,
        on_show_force_quit: Rc<dyn Fn()>,
        on_show_keybindings: Rc<dyn Fn()>,
    ) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(true)
            .css_classes(["ringo-layer"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Top);
        window.set_namespace(Some("ringo-glass-panel"));
        window.set_monitor(Some(monitor));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(PANEL_HEIGHT);
        window.set_keyboard_mode(KeyboardMode::None);

        let geo = monitor.geometry();
        let init_w = mon_snap.map(|m| m.width as f64).unwrap_or_else(|| geo.width().max(1280) as f64);
        let init_h = mon_snap.map(|m| m.height as f64).unwrap_or_else(|| geo.height().max(720) as f64);
        let mon_dims = Rc::new(Cell::new((init_w, init_h)));
        window.set_default_size(init_w as i32, PANEL_HEIGHT);

        let left_glass_cache = glass_cache.clone();
        let corner_glass_cache = glass_cache.clone();
        let dims_bg = Rc::clone(&mon_dims);
        let backdrop = make_dynamic_glass_backdrop(glass_cache, 0.0, move |_w, _h| {
            let (mw, mh) = dims_bg.get();
            (0.0, 0.0, mw, mh)
        });
        backdrop.set_size_request(-1, PANEL_HEIGHT);
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(false);

        let bar = gtk::CenterBox::new();
        bar.add_css_class("ringo-panel");
        bar.add_css_class("has-left-bar");
        bar.set_size_request(-1, PANEL_HEIGHT);
        bar.set_hexpand(true);

        // Scroll wheel (horizontal or vertical) on top bar switches Spaces 1 screen per scroll.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let ipc_scroll = ipc.clone();
        let scroll_acc = Rc::new(Cell::new(0.0_f64));
        let scroll_acc_c = Rc::clone(&scroll_acc);
        scroll.connect_scroll(move |_, dx, dy| {
            let delta = if dx.abs() > dy.abs() { dx } else { dy };
            let next = scroll_acc_c.get() + delta;
            if next >= 0.85 {
                scroll_acc_c.set(0.0);
                ipc_scroll.send(CompositorCommand::StepWorkspace(1));
            } else if next <= -0.85 {
                scroll_acc_c.set(0.0);
                ipc_scroll.send(CompositorCommand::StepWorkspace(-1));
            } else {
                scroll_acc_c.set(next);
            }
            glib::Propagation::Stop
        });
        bar.add_controller(scroll);

        // --- Left: Ringo (NixOS) Apple Menu + horizontal workspace dot indicators ---
        let left = gtk::Box::new(gtk::Orientation::Horizontal, 1);
        left.set_valign(gtk::Align::Center);
        let ringo_btn = gtk::MenuButton::new();
        ringo_btn.add_css_class("ringo-panel-logo-btn");
        ringo_btn.set_has_frame(false);
        let logo_glyph = build_ringo_logo_glyph();
        ringo_btn.set_child(Some(&logo_glyph));
        ringo_btn.set_tooltip_text(Some("Ringo メニュー"));
        ringo_btn.set_popover(Some(&build_ringo_menu(
            ipc.clone(),
            on_show_force_quit,
            on_show_keybindings,
        )));
        left.append(&ringo_btn);

        let top_bar_spaces_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        top_bar_spaces_box.add_css_class("ringo-top-bar-spaces");
        top_bar_spaces_box.set_halign(gtk::Align::Start);
        top_bar_spaces_box.set_valign(gtk::Align::Center);
        left.append(&top_bar_spaces_box);

        let initial_top_spaces = vec![TopBarSpaceItem {
            target_workspace: 0,
            col: 0,
            name: String::new(),
            is_fullscreen: false,
        }];
        let top_bar_space_buttons = Rc::new(std::cell::RefCell::new(Vec::new()));
        rebuild_top_bar_pills(
            &top_bar_spaces_box,
            &top_bar_space_buttons,
            &ipc,
            &initial_top_spaces,
            0,
        );
        bar.set_start_widget(Some(&left));

        // Center stays clean — NotchWindow hangs as its own Layer::Overlay pill flush at top-center.

        // --- Right (macOS 27 canonical order, left-to-right; SNI Tray lives in the Notch Control tab):
        //     [IME あ/A] [Bluetooth] [Sound] [Wi-Fi] [Battery] [Focus/DND] [Spotlight] [Control Center] [Date & Time] ---
        let right = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        right.set_valign(gtk::Align::Center);

        // Fcitx5 / Mozc IME status badge (`あ` / `A`) shared across all displays (macOS parity).
        ensure_ime_poller();
        let ime_btn = gtk::Button::new();
        ime_btn.add_css_class("ringo-panel-icon-btn");
        ime_btn.set_has_frame(false);
        let ime_lbl = gtk::Label::new(Some(if IME_ACTIVE.load(Ordering::Relaxed) { "あ" } else { "A" }));
        ime_lbl.add_css_class("ringo-ime-badge");
        ime_btn.set_child(Some(&ime_lbl));
        ime_btn.set_tooltip_text(Some("日本語入力切替 (Fcitx5 / Mozc)"));
        ime_btn.connect_clicked(|_| {
            let mut cmd = Command::new("fcitx5-remote");
            cmd.arg("-t");
            sysinfo::spawn_and_reap(cmd);
        });
        right.append(&ime_btn);

        // Live Bluetooth indicator (shown when Bluetooth hardware is present).
        let bt_btn = gtk::Button::new();
        bt_btn.add_css_class("ringo-panel-icon-btn");
        bt_btn.set_has_frame(false);
        let bt_icon = gtk::Image::from_icon_name("bluetooth-active-symbolic");
        bt_icon.set_pixel_size(14);
        bt_btn.set_child(Some(&bt_icon));
        bt_btn.set_tooltip_text(Some("Bluetooth"));
        bt_btn.set_visible(false);
        bt_btn.connect_clicked(|_| sysinfo::toggle_bluetooth());
        let bt_rc = gtk::GestureClick::builder().button(3).build();
        bt_rc.connect_pressed(|_, _, _, _| {
            sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "bluetooth"]);
        });
        bt_btn.add_controller(bt_rc);
        right.append(&bt_btn);

        // Live Volume indicator.
        let vol_btn = gtk::Button::new();
        vol_btn.add_css_class("ringo-panel-icon-btn");
        vol_btn.set_has_frame(false);
        let vol_icon = gtk::Image::from_icon_name("audio-volume-high-symbolic");
        vol_icon.set_pixel_size(14);
        vol_btn.set_child(Some(&vol_icon));
        vol_btn.set_tooltip_text(Some("音量 (スクロールで調整・クリックでミュート)"));
        vol_btn.connect_clicked(|_| sysinfo::toggle_sink_mute());
        let vol_scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        vol_scroll.connect_scroll(|_, _dx, dy| {
            sysinfo::step_sink_volume(if dy < 0.0 { 5 } else { -5 });
            glib::Propagation::Stop
        });
        vol_btn.add_controller(vol_scroll);
        right.append(&vol_btn);

        // Live Network / Wi-Fi indicator.
        let net_btn = gtk::Button::new();
        net_btn.add_css_class("ringo-panel-icon-btn");
        net_btn.set_has_frame(false);
        let net_icon = gtk::Image::from_icon_name("network-wireless-signal-excellent-symbolic");
        net_icon.set_pixel_size(14);
        net_btn.set_child(Some(&net_icon));
        net_btn.set_tooltip_text(Some("Wi-Fi / ネットワーク設定"));
        net_btn.connect_clicked(|_| {
            let wifi = sysinfo::snapshot().wifi;
            let panel = if wifi.available && !(wifi.connected && wifi.ssid == "有線LAN") {
                "wifi"
            } else {
                "network"
            };
            sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", panel]);
        });
        right.append(&net_btn);

        // Battery indicator (auto-shown only when UPower reports a real battery).
        let batt_btn = gtk::Button::new();
        batt_btn.add_css_class("ringo-panel-icon-btn");
        batt_btn.set_has_frame(false);
        let batt_row = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        let batt_icon = gtk::Image::from_icon_name("battery-good-symbolic");
        batt_icon.set_pixel_size(14);
        let batt_lbl = gtk::Label::new(Some(""));
        batt_lbl.add_css_class("ringo-clock-label");
        batt_row.append(&batt_icon);
        batt_row.append(&batt_lbl);
        batt_btn.set_child(Some(&batt_row));
        batt_btn.set_visible(false);
        batt_btn.connect_clicked(|_| {
            sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "power"]);
        });
        right.append(&batt_btn);

        // Focus / Do Not Disturb indicator (auto-shown when active, positioned left of Spotlight per macOS 27).
        let dnd_btn = gtk::Button::new();
        dnd_btn.add_css_class("ringo-panel-icon-btn");
        dnd_btn.set_has_frame(false);
        let dnd_icon = gtk::Image::from_icon_name("weather-clear-night-symbolic");
        dnd_icon.set_pixel_size(13);
        dnd_btn.set_child(Some(&dnd_icon));
        dnd_btn.set_tooltip_text(Some("おやすみモード中 (クリックで解除)"));
        dnd_btn.set_visible(false);
        dnd_btn.connect_clicked(|_| {
            sysinfo::toggle_dnd();
        });
        right.append(&dnd_btn);

        // Spotlight trigger.
        let spot_btn = gtk::Button::new();
        spot_btn.add_css_class("ringo-panel-icon-btn");
        spot_btn.set_has_frame(false);
        let spot_img = gtk::Image::from_icon_name("system-search-symbolic");
        spot_img.set_pixel_size(14);
        spot_btn.set_child(Some(&spot_img));
        spot_btn.set_tooltip_text(Some("Ringo Spotlight (Super+Space)"));
        spot_btn.connect_clicked(|_| {
            sysinfo::spawn_detached_app("nix-spotlight", &[]);
        });
        right.append(&spot_btn);

        // Control Center toggle (authentic macOS twin-toggle vector glyph, immediately left of Date & Time).
        let cc_btn = gtk::Button::new();
        cc_btn.add_css_class("ringo-panel-icon-btn");
        cc_btn.set_has_frame(false);
        let cc_glyph = build_control_center_glyph();
        cc_btn.set_child(Some(&cc_glyph));
        cc_btn.set_tooltip_text(Some("コントロールセンター"));
        cc_btn.connect_clicked(move |_| on_toggle_cc());
        right.append(&cc_btn);

        // Japanese Date & Time / Notification Center toggle (rightmost edge per macOS 27).
        let clock_btn = gtk::Button::new();
        clock_btn.add_css_class("ringo-panel-clock-btn");
        clock_btn.set_has_frame(false);
        let clock_label = gtk::Label::new(Some(&format_clock_ja()));
        clock_label.add_css_class("ringo-clock-label");
        clock_btn.set_child(Some(&clock_label));
        clock_btn.set_tooltip_text(Some("通知センター"));
        clock_btn.connect_clicked(move |_| on_toggle_nc());
        right.append(&clock_btn);

        bar.set_end_widget(Some(&right));

        let overlay = gtk::Overlay::new();
        overlay.add_css_class("ringo-panel-wrap");
        overlay.set_child(Some(&backdrop));
        overlay.add_overlay(&bar);
        overlay.set_measure_overlay(&bar, true);
        window.set_child(Some(&overlay));
        window.present();

        // Thin transparent top-edge scroll strip used when `hidePanel && topScroll`.
        let top_scroll_strip = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(true)
            .css_classes(["ringo-layer"])
            .build();
        top_scroll_strip.init_layer_shell();
        top_scroll_strip.set_layer(Layer::Top);
        top_scroll_strip.set_namespace(Some("ringo-top-scroll"));
        top_scroll_strip.set_monitor(Some(monitor));
        top_scroll_strip.set_anchor(Edge::Top, true);
        top_scroll_strip.set_anchor(Edge::Left, true);
        top_scroll_strip.set_anchor(Edge::Right, true);
        top_scroll_strip.set_exclusive_zone(-1);
        top_scroll_strip.set_keyboard_mode(KeyboardMode::None);
        top_scroll_strip.set_default_size(init_w as i32, 4);
        let strip_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        strip_box.set_size_request(-1, 4);
        strip_box.set_hexpand(true);
        let ts_scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let ipc_ts = ipc.clone();
        let ts_acc = Rc::new(Cell::new(0.0_f64));
        ts_scroll.connect_scroll(move |_, _dx, dy| {
            let next = ts_acc.get() + dy;
            if next >= 0.85 {
                ts_acc.set(0.0);
                ipc_ts.send(CompositorCommand::StepWorkspace(1));
            } else if next <= -0.85 {
                ts_acc.set(0.0);
                ipc_ts.send(CompositorCommand::StepWorkspace(-1));
            } else {
                ts_acc.set(next);
            }
            glib::Propagation::Stop
        });
        strip_box.add_controller(ts_scroll);
        top_scroll_strip.set_child(Some(&strip_box));
        top_scroll_strip.set_visible(false);

        // Left-edge vertical workspace scroll bar matching the top menu bar's 28px width.
        let left_bar = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(true)
            .css_classes(["ringo-layer"])
            .build();
        left_bar.init_layer_shell();
        left_bar.set_layer(Layer::Top);
        left_bar.set_namespace(Some("ringo-glass-left-bar"));
        left_bar.set_monitor(Some(monitor));
        left_bar.set_anchor(Edge::Left, true);
        left_bar.set_anchor(Edge::Top, true);
        left_bar.set_anchor(Edge::Bottom, true);
        left_bar.set_exclusive_zone(LEFT_BAR_WIDTH);
        left_bar.set_keyboard_mode(KeyboardMode::None);
        let left_init_h = (init_h as i32 - PANEL_HEIGHT).max(1);
        left_bar.set_default_size(LEFT_BAR_WIDTH, left_init_h);

        let left_bar_top_offset = Rc::new(Cell::new(PANEL_HEIGHT as f64));
        let dims_left = Rc::clone(&mon_dims);
        let top_off_left = Rc::clone(&left_bar_top_offset);
        let left_bar_backdrop = make_dynamic_glass_backdrop(left_glass_cache, 0.0, move |_w, _h| {
            let (mw, mh) = dims_left.get();
            (0.0, top_off_left.get(), mw, mh)
        });
        left_bar_backdrop.set_size_request(LEFT_BAR_WIDTH, -1);
        left_bar_backdrop.set_hexpand(false);
        left_bar_backdrop.set_vexpand(true);

        let left_bar_box = gtk::CenterBox::new();
        left_bar_box.set_orientation(gtk::Orientation::Vertical);
        left_bar_box.add_css_class("ringo-left-bar");
        left_bar_box.add_css_class("has-top-bar");
        left_bar_box.set_size_request(LEFT_BAR_WIDTH, -1);
        left_bar_box.set_hexpand(false);
        left_bar_box.set_vexpand(true);

        // Vertical scroll wheel on the 28px left bar steps vertical workspace rows by 1.
        let lb_scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let ipc_lb_scroll = ipc.clone();
        let lb_scroll_acc = Rc::new(Cell::new(0.0_f64));
        lb_scroll.connect_scroll(move |_, _dx, dy| {
            let next = lb_scroll_acc.get() + dy;
            if next >= 0.85 {
                lb_scroll_acc.set(0.0);
                ipc_lb_scroll.send(CompositorCommand::StepWorkspaceRow(1));
            } else if next <= -0.85 {
                lb_scroll_acc.set(0.0);
                ipc_lb_scroll.send(CompositorCommand::StepWorkspaceRow(-1));
            } else {
                lb_scroll_acc.set(next);
            }
            glib::Propagation::Stop
        });
        left_bar_box.add_controller(lb_scroll);

        let left_bar_apps_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
        left_bar_apps_box.add_css_class("ringo-left-bar-apps");
        left_bar_apps_box.set_halign(gtk::Align::Center);
        left_bar_apps_box.set_valign(gtk::Align::Start);

        let left_bar_apps_scroll = gtk::ScrolledWindow::new();
        left_bar_apps_scroll.add_css_class("ringo-left-bar-apps-scroll");
        left_bar_apps_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::External);
        left_bar_apps_scroll.set_propagate_natural_width(true);
        left_bar_apps_scroll.set_propagate_natural_height(true);
        left_bar_apps_scroll.set_min_content_width(0);
        left_bar_apps_scroll.set_min_content_height(0);
        left_bar_apps_scroll.set_max_content_height(left_bar_apps_scroll_max_height(left_init_h));
        left_bar_apps_scroll.set_kinetic_scrolling(false);
        left_bar_apps_scroll.set_overlay_scrolling(true);
        left_bar_apps_scroll.set_halign(gtk::Align::Center);
        left_bar_apps_scroll.set_valign(gtk::Align::Start);
        left_bar_apps_scroll.set_visible(false);
        left_bar_apps_scroll.set_child(Some(&left_bar_apps_box));
        left_bar_box.set_start_widget(Some(&left_bar_apps_scroll));

        let left_bar_rows_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        left_bar_rows_box.add_css_class("ringo-left-bar-rows");
        left_bar_rows_box.set_halign(gtk::Align::Center);
        left_bar_rows_box.set_valign(gtk::Align::Center);
        left_bar_rows_box.set_vexpand(false);
        left_bar_box.set_center_widget(Some(&left_bar_rows_box));

        let left_bar_apps_items = Rc::new(std::cell::RefCell::new(Vec::new()));
        let left_bar_app_buttons = Rc::new(std::cell::RefCell::new(Vec::new()));
        let left_bar_row_buttons = Rc::new(std::cell::RefCell::new(Vec::new()));
        let left_bar_ipc = ipc.clone();
        let last_overview = Rc::new(Cell::new(false));
        rebuild_left_bar_pills(&left_bar_rows_box, &left_bar_row_buttons, &left_bar_ipc, 2, 0);

        let left_bar_overlay = gtk::Overlay::new();
        left_bar_overlay.add_css_class("ringo-left-bar-wrap");
        left_bar_overlay.set_child(Some(&left_bar_backdrop));
        left_bar_overlay.add_overlay(&left_bar_box);
        left_bar_overlay.set_measure_overlay(&left_bar_box, true);
        left_bar.set_child(Some(&left_bar_overlay));
        left_bar.present();

        // Click-through 21x21 concave macOS 27 squircle fillet joining top menu bar and left bar.
        let corner_size = INNER_CORNER_RADIUS + 1;
        let corner_win = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        corner_win.init_layer_shell();
        corner_win.set_layer(Layer::Top);
        corner_win.set_namespace(Some("ringo-glass-corner"));
        corner_win.set_monitor(Some(monitor));
        corner_win.set_anchor(Edge::Top, true);
        corner_win.set_anchor(Edge::Left, true);
        corner_win.set_exclusive_zone(-1);
        corner_win.set_margin(Edge::Left, LEFT_BAR_WIDTH - 1);
        corner_win.set_margin(Edge::Top, PANEL_HEIGHT - 1);
        corner_win.set_keyboard_mode(KeyboardMode::None);
        corner_win.set_default_size(corner_size, corner_size);
        corner_win.set_can_target(false);

        let corner_style = Rc::new(Cell::new(PanelCornerStyle::default()));
        let corner_area = gtk::DrawingArea::new();
        corner_area.set_content_width(corner_size);
        corner_area.set_content_height(corner_size);
        corner_area.set_can_target(false);
        let dims_corner = Rc::clone(&mon_dims);
        let style_corner = Rc::clone(&corner_style);
        corner_area.set_draw_func(move |_da, cr, _w, _h| {
            let (mw, mh) = dims_corner.get();
            draw_inner_corner_fillet(cr, &corner_glass_cache, mw, mh, style_corner.get());
        });
        corner_win.connect_map(|w| {
            if let Some(surface) = w.surface() {
                let empty = cairo::Region::create();
                surface.set_input_region(&empty);
            }
        });
        corner_win.set_child(Some(&corner_area));
        corner_win.present();

        // Update Japanese clock, IME badge & live telemetry icons via weak refs (zero leaks on monitor unplug).
        let weak_label = clock_label.downgrade();
        let weak_ime = ime_lbl.downgrade();
        let weak_vol_icon = vol_icon.downgrade();
        let weak_vol_btn = vol_btn.downgrade();
        let weak_net_icon = net_icon.downgrade();
        let weak_net_btn = net_btn.downgrade();
        let weak_bt_btn = bt_btn.downgrade();
        let weak_bt_icon = bt_icon.downgrade();
        let weak_batt_btn = batt_btn.downgrade();
        let weak_batt_icon = batt_icon.downgrade();
        let weak_batt_lbl = batt_lbl.downgrade();
        let weak_dnd = dnd_btn.downgrade();
        let mut last_rev = u64::MAX;
        let mut last_tray_rev = u64::MAX;
        let mut last_bt_avail = false;
        let mut last_ime: Option<bool> = None;

        let weak_win_timer = window.downgrade();
        glib::timeout_add_local(std::time::Duration::from_millis(1000), move || {
            let Some(lbl) = weak_label.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if weak_win_timer
                .upgrade()
                .is_some_and(|w| !w.is_visible())
            {
                return glib::ControlFlow::Continue;
            }
            if sysinfo::is_screen_locked() {
                return glib::ControlFlow::Continue;
            }
            let clock_text = format_clock_ja();
            if lbl.text().as_str() != clock_text {
                lbl.set_text(&clock_text);
            }

            let ime_now = IME_ACTIVE.load(Ordering::Relaxed);
            if last_ime != Some(ime_now) {
                last_ime = Some(ime_now);
                if let Some(il) = weak_ime.upgrade() {
                    il.set_text(if ime_now { "あ" } else { "A" });
                    if ime_now {
                        il.add_css_class("ime-active");
                    } else {
                        il.remove_css_class("ime-active");
                    }
                }
            }

            let tray_rev = crate::tray::tray_revision();
            let rev = sysinfo::telemetry_revision();
            if rev != last_rev {
                last_rev = rev;
                let t = sysinfo::snapshot();
                last_bt_avail = t.bluetooth.available;

                if let (Some(vi), Some(vb)) = (weak_vol_icon.upgrade(), weak_vol_btn.upgrade()) {
                    let pct = (t.audio_out.volume * 100.0).round() as i32;
                    let icon = if t.audio_out.muted || pct <= 0 {
                        "audio-volume-muted-symbolic"
                    } else if pct < 34 {
                        "audio-volume-low-symbolic"
                    } else if pct < 70 {
                        "audio-volume-medium-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    };
                    vi.set_icon_name(Some(icon));
                    let tip = if t.audio_out.muted {
                        "音量: 消音中 (クリックで解除)".to_string()
                    } else {
                        format!("音量: {pct}% (スクロールで調整・クリックで消音)")
                    };
                    vb.set_tooltip_text(Some(&tip));
                }

                if let (Some(ni), Some(nb)) = (weak_net_icon.upgrade(), weak_net_btn.upgrade()) {
                    let (icon, tip) = if t.wifi.connected && t.wifi.ssid == "有線LAN" {
                        ("network-wired-symbolic", "有線LAN 接続済み".to_string())
                    } else if t.wifi.enabled && t.wifi.connected {
                        let ic = if t.wifi.signal >= 75 {
                            "network-wireless-signal-excellent-symbolic"
                        } else if t.wifi.signal >= 50 {
                            "network-wireless-signal-good-symbolic"
                        } else if t.wifi.signal >= 25 {
                            "network-wireless-signal-ok-symbolic"
                        } else {
                            "network-wireless-signal-weak-symbolic"
                        };
                        (ic, format!("Wi-Fi: {} ({}%)", t.wifi.ssid, t.wifi.signal))
                    } else if t.wifi.available && t.wifi.enabled && !t.wifi.connected {
                        (
                            "network-wireless-signal-none-symbolic",
                            "Wi-Fi: 未接続 (クリックで設定)".to_string(),
                        )
                    } else if !t.wifi.available && !t.wifi.connected {
                        ("network-wired-disconnected-symbolic", "ネットワーク未接続".to_string())
                    } else {
                        (
                            "network-wireless-offline-symbolic",
                            "Wi-Fi オフ (クリックで設定)".to_string(),
                        )
                    };
                    ni.set_icon_name(Some(icon));
                    nb.set_tooltip_text(Some(&tip));
                }

                if let (Some(bb), Some(bi)) = (weak_bt_btn.upgrade(), weak_bt_icon.upgrade()) {
                    bb.set_visible(t.bluetooth.available && !crate::tray::has_active_item_id("blueman"));
                    if t.bluetooth.available {
                        bi.set_icon_name(Some(if t.bluetooth.powered {
                            "bluetooth-active-symbolic"
                        } else {
                            "bluetooth-disabled-symbolic"
                        }));
                        let tip = if !t.bluetooth.powered {
                            "Bluetooth: オフ (クリックでオン)".to_string()
                        } else if t.bluetooth.connected_devices.is_empty() {
                            "Bluetooth: オン".to_string()
                        } else {
                            format!("Bluetooth: {}", t.bluetooth.connected_devices.join(", "))
                        };
                        bb.set_tooltip_text(Some(&tip));
                    }
                }

                if let (Some(bb), Some(bi), Some(bl)) = (
                    weak_batt_btn.upgrade(),
                    weak_batt_icon.upgrade(),
                    weak_batt_lbl.upgrade(),
                ) {
                    if let Some(primary_bat) = t.batteries.iter().find(|b| b.is_primary) {
                        bb.set_visible(true);
                        bi.set_icon_name(Some(&primary_bat.icon_name));
                        let pct = primary_bat.percentage.round() as i32;
                        bl.set_text(&format!("{pct}%"));
                        if pct <= 20 && !primary_bat.charging {
                            bb.add_css_class("ringo-panel-warn");
                        } else {
                            bb.remove_css_class("ringo-panel-warn");
                        }
                        bb.set_tooltip_text(Some(&format!(
                            "{}: {}%{}",
                            primary_bat.name,
                            pct,
                            if primary_bat.charging { " (充電中)" } else { "" }
                        )));
                    } else {
                        bb.set_visible(false);
                    }
                }

                if let Some(di) = weak_dnd.upgrade() {
                    di.set_visible(t.dnd);
                }
            }
            if tray_rev != last_tray_rev {
                last_tray_rev = tray_rev;
                if let Some(bb) = weak_bt_btn.upgrade() {
                    bb.set_visible(last_bt_avail && !crate::tray::has_active_item_id("blueman"));
                }
            }
            glib::ControlFlow::Continue
        });

        Self {
            _monitor_name: monitor_name,
            window,
            overlay,
            bar,
            clock_btn,
            backdrop,
            logo_glyph,
            cc_glyph,
            mon_dims,
            top_bar_spaces_box,
            top_bar_spaces_state: std::cell::RefCell::new((initial_top_spaces, 0)),
            top_bar_space_buttons,
            top_scroll_strip,
            left_bar,
            left_bar_overlay,
            left_bar_backdrop,
            left_bar_box,
            left_bar_apps_scroll,
            left_bar_apps_box,
            left_bar_apps_key: std::cell::RefCell::new(String::new()),
            left_bar_apps_items,
            left_bar_app_buttons,
            left_bar_rows_box,
            left_bar_top_offset,
            left_bar_rows_state: Cell::new((2, 0)),
            left_bar_row_buttons,
            left_bar_ipc,
            corner_win,
            corner_area,
            corner_style,
            hide_panel: Cell::new(false),
            reclaim_space: Cell::new(false),
            user_hidden: Cell::new(false),
            top_scroll: Cell::new(false),
            last_mon_vis: Cell::new(true),
            last_overview,
            last_vis_state: Cell::new(None),
            last_hide_date_menu: Cell::new(None),
            last_dark_glyph: Cell::new(None),
        }
    }

    pub fn toggle_user_hidden(&self) -> bool {
        let next = !self.user_hidden.get();
        self.user_hidden.set(next);
        self.sync_panel_visibility();
        next
    }

    fn sync_panel_visibility(&self) {
        let mon_vis = self.last_mon_vis.get();
        let user_hidden = self.user_hidden.get();
        let hide = self.hide_panel.get() || user_hidden;
        let reclaim = (self.hide_panel.get() && self.reclaim_space.get()) || user_hidden;
        let top_scroll = self.top_scroll.get();
        let overview = self.last_overview.get();
        let (mw_f, mh_f) = self.mon_dims.get();
        let mw_i32 = mw_f.ceil().max(1.0) as i32;
        let mh_i32 = mh_f.ceil().max(1.0) as i32;
        let has_surface = self.window.surface().is_some();
        let left_has_surface = self.left_bar.surface().is_some();
        let corner_has_surface = self.corner_win.surface().is_some();
        let state = (
            mon_vis,
            hide,
            reclaim,
            top_scroll,
            overview,
            mw_i32,
            mh_i32,
            has_surface,
            left_has_surface,
            corner_has_surface,
        );
        if self.last_vis_state.get() == Some(state) {
            return;
        }
        self.last_vis_state.set(Some(state));

        if !hide {
            self.window.set_exclusive_zone(PANEL_HEIGHT);
            self.overlay.set_opacity(1.0);
            if let Some(surface) = self.window.surface() {
                let rect = cairo::RectangleInt::new(0, 0, mw_i32, PANEL_HEIGHT);
                let region = cairo::Region::create_rectangle(&rect);
                surface.set_input_region(&region);
            }
            self.window.set_visible(mon_vis);
            self.top_scroll_strip.set_visible(false);
        } else if reclaim {
            self.window.set_exclusive_zone(0);
            self.window.set_visible(false);
            self.top_scroll_strip.set_visible(top_scroll && mon_vis && !overview);
        } else {
            self.window.set_exclusive_zone(PANEL_HEIGHT);
            self.overlay.set_opacity(0.0);
            if let Some(surface) = self.window.surface() {
                let empty = cairo::Region::create();
                surface.set_input_region(&empty);
            }
            self.window.set_visible(mon_vis);
            self.top_scroll_strip.set_visible(top_scroll && mon_vis && !overview);
        }

        // Left workspace bar sits below top menu bar (or extends to y=0 when top bar is reclaimed),
        // hides only on fullscreen/VM-blocked, and stays visible and interactive alongside the
        // 20px concave squircle corner during Overview so the top bar and left bar stay unified.
        let show_corner = mon_vis && !hide;
        if show_corner {
            self.bar.add_css_class("has-left-bar");
            self.left_bar_box.add_css_class("has-top-bar");
        } else {
            self.bar.remove_css_class("has-left-bar");
            self.left_bar_box.remove_css_class("has-top-bar");
        }
        self.corner_win.set_visible(show_corner);
        if show_corner {
            if let Some(surface) = self.corner_win.surface() {
                let empty = cairo::Region::create();
                surface.set_input_region(&empty);
            }
        }
        let left_top = if hide && reclaim { 0 } else { PANEL_HEIGHT };
        let left_h = (mh_i32 - left_top).max(1);
        self.left_bar_apps_scroll
            .set_max_content_height(left_bar_apps_scroll_max_height(left_h));
        if (self.left_bar_top_offset.get() - left_top as f64).abs() > 0.5 {
            self.left_bar_top_offset.set(left_top as f64);
            self.left_bar_backdrop.queue_draw();
        }
        self.left_bar.set_default_size(LEFT_BAR_WIDTH, left_h);
        if !mon_vis {
            self.left_bar.set_exclusive_zone(0);
            self.left_bar.set_visible(false);
        } else {
            self.left_bar.set_exclusive_zone(LEFT_BAR_WIDTH);
            self.left_bar_overlay.set_opacity(1.0);
            if let Some(surface) = self.left_bar.surface() {
                let rect = cairo::RectangleInt::new(0, 0, LEFT_BAR_WIDTH, left_h);
                let region = cairo::Region::create_rectangle(&rect);
                surface.set_input_region(&region);
            }
            self.left_bar.set_visible(true);
        }
    }

    pub fn apply_notch_panel_config(
        &self,
        hide_panel: bool,
        reclaim_space: bool,
        hide_date_menu: bool,
        top_scroll: bool,
        mon: Option<&MonitorSnapshot>,
        overview_active: bool,
    ) {
        if self.last_hide_date_menu.get() != Some(hide_date_menu) {
            self.last_hide_date_menu.set(Some(hide_date_menu));
            self.clock_btn.set_visible(!hide_date_menu);
        }
        self.hide_panel.set(hide_panel);
        self.reclaim_space.set(hide_panel && reclaim_space);
        self.top_scroll.set(top_scroll);
        if let Some(m) = mon {
            self.last_mon_vis.set(!m.fullscreen && !m.vm_blocked);
        }
        self.last_overview.set(overview_active);
        self.sync_panel_visibility();
    }

    pub fn update(
        &self,
        mon: &MonitorSnapshot,
        mode: AppearanceMode,
        top_bar_tint: f64,
    ) {
        self.last_mon_vis.set(!mon.fullscreen && !mon.vm_blocked);
        let new_dims = (mon.width.max(1) as f64, mon.height.max(1) as f64);
        if self.mon_dims.get() != new_dims {
            self.mon_dims.set(new_dims);
            self.window.set_default_size(mon.width.max(1), PANEL_HEIGHT);
            self.top_scroll_strip.set_default_size(mon.width.max(1), 4);
            let left_top = if self.reclaim_space.get() || self.user_hidden.get() {
                0
            } else {
                PANEL_HEIGHT
            };
            self.left_bar
                .set_default_size(LEFT_BAR_WIDTH, (mon.height.max(1) - left_top).max(1));
            self.backdrop.queue_draw();
            self.left_bar_backdrop.queue_draw();
            self.corner_area.queue_draw();
        }
        self.sync_panel_visibility();
        // Per-monitor adaptive menu-bar glyph contrast (`menu-bar.js` formula).
        let alpha = bar_alpha(top_bar_tint, mode);
        let bar_luma = if mode == AppearanceMode::Light { 0.93 } else { 0.01 };
        let eff_luma = mon.wallpaper_luma.clamp(0.0, 1.0) * (1.0 - alpha) + bar_luma * alpha;
        let dark_glyph = eff_luma > 0.60;
        if self.last_dark_glyph.get() != Some(dark_glyph) {
            self.last_dark_glyph.set(Some(dark_glyph));
            if dark_glyph {
                self.bar.add_css_class("macos-panel-dark");
                self.bar.remove_css_class("macos-panel-light");
                self.left_bar_box.add_css_class("macos-panel-dark");
                self.left_bar_box.remove_css_class("macos-panel-light");
            } else {
                self.bar.add_css_class("macos-panel-light");
                self.bar.remove_css_class("macos-panel-dark");
                self.left_bar_box.add_css_class("macos-panel-light");
                self.left_bar_box.remove_css_class("macos-panel-dark");
            }
            self.logo_glyph.queue_draw();
            self.cc_glyph.queue_draw();
        }
    }

    pub fn update_workspace_cols(&self, spaces: &[TopBarSpaceItem], active_idx: usize) {
        let fallback;
        let items: &[TopBarSpaceItem] = if spaces.is_empty() {
            fallback = [TopBarSpaceItem {
                target_workspace: 0,
                col: 0,
                name: String::new(),
                is_fullscreen: false,
            }];
            &fallback
        } else {
            spaces
        };
        let active = active_idx.min(items.len() - 1);
        {
            let cur = self.top_bar_spaces_state.borrow();
            if cur.1 == active && cur.0.as_slice() == items {
                return;
            }
        }
        *self.top_bar_spaces_state.borrow_mut() = (items.to_vec(), active);
        rebuild_top_bar_pills(
            &self.top_bar_spaces_box,
            &self.top_bar_space_buttons,
            &self.left_bar_ipc,
            items,
            active,
        );
    }

    pub fn update_workspace_rows(&self, row_count: usize, active_row: usize) {
        let count = row_count.max(1);
        let active = active_row.min(count - 1);
        let state = (count, active);
        if self.left_bar_rows_state.get() == state {
            return;
        }
        self.left_bar_rows_state.set(state);
        rebuild_left_bar_pills(
            &self.left_bar_rows_box,
            &self.left_bar_row_buttons,
            &self.left_bar_ipc,
            count,
            active,
        );
    }

    pub fn update_open_apps(&self, windows: &[WindowSnapshot], favorites: &[String]) {
        let items = build_left_bar_open_apps(windows, favorites);
        self.update_open_apps_prepared(&items, windows);
    }

    pub fn update_open_apps_prepared(&self, items: &[LeftBarAppItem], windows: &[WindowSnapshot]) {
        let resolver_gen = app_resolver::resolver_generation();
        let icon_cache_gen = app_resolver::icon_cache_generation();
        let icon_theme_name = app_resolver::active_icon_theme_name();

        let mut key_parts = Vec::with_capacity(items.len() + 3);
        key_parts.push(resolver_gen.to_string());
        key_parts.push(icon_cache_gen.to_string());
        key_parts.push(icon_theme_name);
        for item in items {
            if let Some(did) = item.desktop_id.as_deref() {
                key_parts.push(format!("{}={}", item.window_id, did));
            } else if let Some(w) = windows.iter().find(|w| w.id == item.window_id) {
                key_parts.push(format!(
                    "{}=raw:{}:{}:{}",
                    item.window_id, w.app_id, w.wm_class, w.wm_class_instance
                ));
            } else {
                key_parts.push(format!("{}=none", item.window_id));
            }
        }
        let key = key_parts.join("|");

        *self.left_bar_apps_items.borrow_mut() = items.to_vec();
        self.left_bar_apps_scroll.set_visible(!items.is_empty());

        let can_update_in_place = *self.left_bar_apps_key.borrow() == key
            && self.left_bar_app_buttons.borrow().len() == items.len();
        if can_update_in_place {
            let btns = self.left_bar_app_buttons.borrow();
            for (btn, item) in btns.iter().zip(items.iter()) {
                if item.focused {
                    btn.add_css_class("focused");
                } else {
                    btn.remove_css_class("focused");
                }
                if item.minimized {
                    btn.add_css_class("minimized");
                } else {
                    btn.remove_css_class("minimized");
                }
                let tip = format_left_bar_app_tooltip(item);
                if btn.tooltip_text().as_deref() != Some(tip.as_str()) {
                    btn.set_tooltip_text(Some(&tip));
                }
            }
            return;
        }

        *self.left_bar_apps_key.borrow_mut() = key;
        rebuild_left_bar_app_buttons(
            &self.left_bar_apps_box,
            &self.left_bar_app_buttons,
            &self.left_bar_apps_items,
            &self.left_bar_ipc,
            &self.last_overview,
            items,
            windows,
        );
    }

    pub fn left_bar_app_count_for_test(&self) -> usize {
        self.left_bar_app_buttons.borrow().len()
    }

    pub fn left_bar_focused_app_for_test(&self) -> Option<usize> {
        self.left_bar_app_buttons
            .borrow()
            .iter()
            .position(|btn| btn.has_css_class("focused"))
    }

    pub fn left_bar_apps_visible_for_test(&self) -> bool {
        self.left_bar_apps_scroll.is_visible()
    }

    pub fn left_bar_min_height_for_test(&self) -> i32 {
        self.left_bar.preferred_size().0.height()
    }

    pub fn click_left_bar_app_for_test(&self, idx: usize) -> bool {
        if let Some(btn) = self.left_bar_app_buttons.borrow().get(idx).cloned() {
            btn.emit_clicked();
            true
        } else {
            false
        }
    }

    pub fn left_bar_preferred_width_for_test(&self) -> i32 {
        self.left_bar.preferred_size().1.width()
    }

    pub fn corner_fillet_visible_for_test(&self) -> bool {
        self.corner_win.is_visible()
    }

    pub fn corner_fillet_size_for_test(&self) -> (i32, i32) {
        let nat = self.corner_win.preferred_size().1;
        (nat.width(), nat.height())
    }

    pub fn set_corner_style(&self, style: PanelCornerStyle) {
        if self.corner_style.get() != style {
            self.corner_style.set(style);
            self.corner_area.queue_draw();
        }
    }

    pub fn panel_has_left_bar_class_for_test(&self) -> bool {
        self.bar.has_css_class("has-left-bar")
    }

    pub fn left_bar_row_count_for_test(&self) -> usize {
        self.left_bar_row_buttons.borrow().len()
    }

    pub fn click_left_bar_row_for_test(&self, row: usize) -> bool {
        if let Some(btn) = self.left_bar_row_buttons.borrow().get(row).cloned() {
            btn.emit_clicked();
            true
        } else {
            false
        }
    }

    pub fn top_bar_space_count_for_test(&self) -> usize {
        self.top_bar_space_buttons.borrow().len()
    }

    pub fn top_bar_active_space_for_test(&self) -> Option<usize> {
        self.top_bar_space_buttons
            .borrow()
            .iter()
            .position(|btn| btn.has_css_class("active"))
    }

    pub fn click_top_bar_space_for_test(&self, idx: usize) -> bool {
        if let Some(btn) = self.top_bar_space_buttons.borrow().get(idx).cloned() {
            btn.emit_clicked();
            true
        } else {
            false
        }
    }

    pub fn has_tray_widget_for_test(&self) -> bool {
        let bar_w = self.bar.upcast_ref::<gtk::Widget>();
        widget_tree_has_css_class(bar_w, "ringo-tray")
            || widget_tree_has_css_class(bar_w, "ringo-tray-btn")
    }

    pub fn refresh_backdrop(&self) {
        self.backdrop.queue_draw();
        self.left_bar_backdrop.queue_draw();
        self.corner_area.queue_draw();
        self.logo_glyph.queue_draw();
        self.cc_glyph.queue_draw();
    }

    pub fn is_bound_to(&self, monitor: &gdk::Monitor) -> bool {
        self.window.monitor().as_ref() == Some(monitor)
            && self.left_bar.monitor().as_ref() == Some(monitor)
            && self.corner_win.monitor().as_ref() == Some(monitor)
            && self.top_scroll_strip.monitor().as_ref() == Some(monitor)
    }
}

fn widget_tree_has_css_class(root: &gtk::Widget, cls: &str) -> bool {
    if root.has_css_class(cls) {
        return true;
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if widget_tree_has_css_class(&c, cls) {
            return true;
        }
        child = c.next_sibling();
    }
    false
}

/// Renders the 21×21 concave macOS 27 squircle corner fillet at screen `(27, 27)`:
/// - Fills only the spandrel inside `lx >= 1.0 && ly >= 1.0` (screen `x >= 28, y >= 28`)
///   outside the `R = 20.0, n = 3.1` superellipse curve so there is zero double-blending
///   over the top menu bar or left workspace bar.
/// - Strokes a continuous 1px rim along `R = 20.5` connecting `.ringo-panel.has-left-bar`
///   at `(21.0, 0.5)` (= screen `(48.0, 27.5)`) to `.ringo-left-bar.has-top-bar` at
///   `(0.5, 21.0)` (= screen `(27.5, 48.0)`).
fn draw_inner_corner_fillet(
    cr: &cairo::Context,
    glass_cache: &GlassBackdropCache,
    mon_w: f64,
    mon_h: f64,
    style: PanelCornerStyle,
) {
    const SAMPLES: usize = 32;
    let n = 2.0 + 2.0 * INNER_CORNER_SQUIRCLE_SMOOTHING;
    let exp = 2.0 / n;
    let r = INNER_CORNER_RADIUS as f64;
    let c = r + 1.0;

    let _ = cr.save();
    cr.new_path();
    cr.move_to(1.0, 1.0);
    cr.line_to(c, 1.0);
    for i in 1..=SAMPLES {
        let t = (std::f64::consts::FRAC_PI_2) * (1.0 - i as f64 / SAMPLES as f64);
        let x = c - r * t.cos().max(0.0).powf(exp);
        let y = c - r * t.sin().max(0.0).powf(exp);
        cr.line_to(x, y);
    }
    cr.close_path();
    cr.clip();

    glass_cache.paint_region(
        cr,
        c,
        c,
        (LEFT_BAR_WIDTH - 1) as f64,
        (PANEL_HEIGHT - 1) as f64,
        mon_w,
        mon_h,
        0.0,
    );
    cr.set_source_rgba(style.bg[0], style.bg[1], style.bg[2], style.bg[3]);
    let _ = cr.paint();
    let _ = cr.restore();

    let r_rim = r + 0.5;
    let _ = cr.save();
    cr.new_path();
    cr.move_to(c, 0.5);
    for i in 1..=SAMPLES {
        let t = (std::f64::consts::FRAC_PI_2) * (1.0 - i as f64 / SAMPLES as f64);
        let x = c - r_rim * t.cos().max(0.0).powf(exp);
        let y = c - r_rim * t.sin().max(0.0).powf(exp);
        cr.line_to(x, y);
    }
    cr.set_source_rgba(style.rim[0], style.rim[1], style.rim[2], style.rim[3]);
    cr.set_line_width(1.0);
    cr.set_line_cap(cairo::LineCap::Butt);
    let _ = cr.stroke();
    let _ = cr.restore();
}

fn rebuild_top_bar_pills(
    spaces_box: &gtk::Box,
    buttons: &Rc<std::cell::RefCell<Vec<gtk::Button>>>,
    ipc: &IpcClient,
    spaces: &[TopBarSpaceItem],
    active_idx: usize,
) {
    if spaces.is_empty() {
        return;
    }
    let active = active_idx.min(spaces.len() - 1);
    {
        let btns = buttons.borrow();
        let can_update_in_place = btns.len() == spaces.len()
            && btns.iter().zip(spaces.iter()).all(|(btn, item)| {
                let want_tip = if item.is_fullscreen && !item.name.is_empty() {
                    format!("{} へ切り替え", item.name)
                } else {
                    format!("デスクトップ {} へ切り替え", item.col + 1)
                };
                btn.tooltip_text().as_deref() == Some(want_tip.as_str())
            });
        if can_update_in_place {
            for (i, btn) in btns.iter().enumerate() {
                let is_active = i == active;
                if is_active && !btn.has_css_class("active") {
                    btn.add_css_class("active");
                } else if !is_active && btn.has_css_class("active") {
                    btn.remove_css_class("active");
                }
                if let Some(pill) = btn.child() {
                    if is_active && !pill.has_css_class("active") {
                        pill.add_css_class("active");
                    } else if !is_active && pill.has_css_class("active") {
                        pill.remove_css_class("active");
                    }
                }
            }
            return;
        }
    }
    while let Some(child) = spaces_box.first_child() {
        spaces_box.remove(&child);
    }
    let mut btns = buttons.borrow_mut();
    btns.clear();
    for (i, item) in spaces.iter().enumerate() {
        let btn = gtk::Button::new();
        btn.add_css_class("ringo-top-bar-space-btn");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Center);
        btn.set_valign(gtk::Align::Center);
        let tooltip = if item.is_fullscreen && !item.name.is_empty() {
            format!("{} へ切り替え", item.name)
        } else {
            format!("デスクトップ {} へ切り替え", item.col + 1)
        };
        btn.set_tooltip_text(Some(&tooltip));

        let pill = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        pill.add_css_class("ringo-top-bar-pill");
        pill.set_halign(gtk::Align::Center);
        pill.set_valign(gtk::Align::Center);
        if i == active {
            btn.add_css_class("active");
            pill.add_css_class("active");
        }
        btn.set_child(Some(&pill));

        let ipc_btn = ipc.clone();
        let target = item.target_workspace;
        btn.connect_clicked(move |_| {
            ipc_btn.send(CompositorCommand::SwitchWorkspace(target));
        });
        spaces_box.append(&btn);
        btns.push(btn);
    }
}

fn rebuild_left_bar_pills(
    rows_box: &gtk::Box,
    buttons: &Rc<std::cell::RefCell<Vec<gtk::Button>>>,
    ipc: &IpcClient,
    row_count: usize,
    active_row: usize,
) {
    let count = row_count.max(1);
    let active = active_row.min(count - 1);
    while let Some(child) = rows_box.first_child() {
        rows_box.remove(&child);
    }
    let mut btns = buttons.borrow_mut();
    btns.clear();
    for r in 0..count {
        let btn = gtk::Button::new();
        btn.add_css_class("ringo-left-bar-row-btn");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Center);
        btn.set_valign(gtk::Align::Center);
        btn.set_tooltip_text(Some(&format!("段 {} へ切り替え", r + 1)));

        let pill = gtk::Box::new(gtk::Orientation::Vertical, 0);
        pill.add_css_class("ringo-left-bar-pill");
        pill.set_halign(gtk::Align::Center);
        pill.set_valign(gtk::Align::Center);
        if r == active {
            btn.add_css_class("active");
            pill.add_css_class("active");
        }
        btn.set_child(Some(&pill));

        let ipc_btn = ipc.clone();
        btn.connect_clicked(move |_| {
            ipc_btn.send(CompositorCommand::SwitchWorkspaceRow(r));
        });
        rows_box.append(&btn);
        btns.push(btn);
    }
}

#[allow(clippy::too_many_arguments)]
fn rebuild_left_bar_app_buttons(
    apps_box: &gtk::Box,
    buttons: &Rc<std::cell::RefCell<Vec<gtk::Button>>>,
    items_rc: &Rc<std::cell::RefCell<Vec<LeftBarAppItem>>>,
    ipc: &IpcClient,
    overview_rc: &Rc<Cell<bool>>,
    items: &[LeftBarAppItem],
    windows: &[WindowSnapshot],
) {
    while let Some(child) = apps_box.first_child() {
        apps_box.remove(&child);
    }
    let mut btns = buttons.borrow_mut();
    btns.clear();

    for (idx, item) in items.iter().enumerate() {
        let matching_win = windows.iter().find(|w| w.id == item.window_id);
        let matching_slice: Vec<&WindowSnapshot> = matching_win.into_iter().collect();
        let rec = item
            .desktop_id
            .as_deref()
            .and_then(app_resolver::desktop_record);
        let icon = app_resolver::build_app_icon_image(
            rec.as_ref(),
            item.desktop_id.as_deref(),
            &matching_slice,
            LEFT_BAR_APP_ICON_SIZE,
        );

        let btn = gtk::Button::new();
        btn.add_css_class("ringo-left-bar-app-btn");
        btn.set_has_frame(false);
        btn.set_focus_on_click(false);
        btn.set_halign(gtk::Align::Center);
        btn.set_valign(gtk::Align::Center);
        if item.focused {
            btn.add_css_class("focused");
        }
        if item.minimized {
            btn.add_css_class("minimized");
        }
        btn.set_tooltip_text(Some(&format_left_bar_app_tooltip(item)));
        btn.set_child(Some(&icon));

        let items_c = Rc::clone(items_rc);
        let ipc_c = ipc.clone();
        let ov_c = Rc::clone(overview_rc);
        btn.connect_clicked(move |_| {
            let target_id = items_c.borrow().get(idx).map(|it| it.window_id);
            if let Some(wid) = target_id {
                if ov_c.get() {
                    ipc_c.send(CompositorCommand::SetOverviewMode(OverviewMode::Closed));
                }
                ipc_c.send(CompositorCommand::FocusWindow(wid));
            }
        });

        apps_box.append(&btn);
        btns.push(btn);
    }
}

pub fn weekday_ja_short(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "月",
        Weekday::Tue => "火",
        Weekday::Wed => "水",
        Weekday::Thu => "木",
        Weekday::Fri => "金",
        Weekday::Sat => "土",
        Weekday::Sun => "日",
    }
}

fn format_clock_ja() -> String {
    let now = Local::now();
    format!(
        "{}月{}日({}) {:02}:{:02}",
        now.month(),
        now.day(),
        weekday_ja_short(now.weekday()),
        now.hour(),
        now.minute()
    )
}

fn build_ringo_menu(
    ipc: IpcClient,
    on_show_force_quit: Rc<dyn Fn()>,
    on_show_keybindings: Rc<dyn Fn()>,
) -> gtk::Popover {
    let pop = gtk::Popover::new();
    pop.add_css_class("ringo-menu-popover");
    pop.set_has_arrow(false);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 1);
    vbox.set_size_request(248, -1);

    let add_btn = |label: &str, shortcut: Option<&str>, f: Box<dyn Fn()>| {
        let btn = gtk::Button::new();
        btn.add_css_class("ringo-menu-item");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Fill);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let lbl = gtk::Label::new(Some(label));
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        row.append(&lbl);
        if let Some(sc) = shortcut {
            let sl = gtk::Label::new(Some(sc));
            sl.add_css_class("ringo-menu-shortcut");
            row.append(&sl);
        }
        btn.set_child(Some(&row));
        let p = pop.clone();
        btn.connect_clicked(move |_| {
            p.popdown();
            f();
        });
        vbox.append(&btn);
    };

    let add_sep = || {
        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep.add_css_class("ringo-menu-sep");
        vbox.append(&sep);
    };

    add_btn("このコンピュータについて", None, Box::new(|| {
        sysinfo::spawn_detached_app("nixos-about", &[]);
    }));
    add_sep();
    add_btn("システム設定…", None, Box::new(|| {
        sysinfo::spawn_detached_app("nixos-system-settings", &[]);
    }));
    add_btn("App Store…", None, Box::new(|| {
        sysinfo::spawn_detached_app("ringo-software", &[]);
    }));
    add_sep();
    add_btn("キーボードショートカット一覧…", Some("Super+K"), Box::new(move || on_show_keybindings()));
    add_btn("強制終了…", Some("⌥⌘⎋"), Box::new(move || on_show_force_quit()));
    add_sep();

    let ipc_s = ipc.clone();
    add_btn("スリープ", None, Box::new(move || ipc_s.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::Sleep))));
    let ipc_r = ipc.clone();
    add_btn("再起動…", None, Box::new(move || ipc_r.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::Restart))));
    let ipc_p = ipc.clone();
    add_btn("システム終了…", None, Box::new(move || ipc_p.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::PowerOff))));
    add_sep();
    let ipc_l = ipc.clone();
    add_btn("画面をロック", Some("⌃⌘L"), Box::new(move || ipc_l.send(CompositorCommand::LockScreen)));
    let ipc_lo = ipc;
    add_btn("ログアウト…", Some("⇧⌘Q"), Box::new(move || ipc_lo.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::Logout))));

    pop.set_child(Some(&vbox));
    pop
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_lit(spans: &[(usize, usize, usize)], col: usize, row: usize) -> bool {
        spans
            .iter()
            .any(|&(r, start, end)| r == row && col >= start && col < end)
    }

    #[test]
    fn ringo_emblem_grid_matches_unbitten_silhouette() {
        let (cols, rows, spans) = ringo_emblem_grid();
        assert_eq!(*cols, 20);
        assert_eq!(*rows, 20);

        let lit_count: usize = spans.iter().map(|&(_, s, e)| e - s).sum();
        assert_eq!(lit_count, 268);

        // Leaf & stem on rows 0..=3.
        assert!(is_lit(spans, 11, 0) && is_lit(spans, 12, 0));
        assert!(is_lit(spans, 10, 1) && is_lit(spans, 11, 1) && is_lit(spans, 12, 1));
        assert!(is_lit(spans, 9, 2) && is_lit(spans, 10, 2) && is_lit(spans, 11, 2));
        assert!(is_lit(spans, 9, 3) && is_lit(spans, 10, 3));

        // Strict left-right symmetry on all body rows 4..20 (no bite).
        for row in 4..20 {
            for col in 0..20 {
                assert_eq!(
                    is_lit(spans, col, row),
                    is_lit(spans, 19 - col, row),
                    "row {row} col {col} is asymmetric"
                );
            }
        }

        // Plump cheeks at both col 0 and col 19 on rows 8..=12.
        for row in 8..=12 {
            assert!(is_lit(spans, 0, row), "left cheek missing at row {row}");
            assert!(is_lit(spans, 19, row), "right cheek missing at row {row}");
        }

        // Twin bottom lobes at row 19.
        for c in 0..20 {
            let expected = (5..=7).contains(&c) || (12..=14).contains(&c);
            assert_eq!(is_lit(spans, c, 19), expected, "row 19 col {c}");
        }
    }

    #[test]
    fn draw_ringo_emblem_renders_white_and_dark() {
        let cases = [
            (gdk::RGBA::new(1.0, 1.0, 1.0, 1.0), 255u8, 255u8, 255u8, 255u8),
            (gdk::RGBA::new(0.0, 0.0, 0.0, 0.85), 0u8, 0u8, 0u8, 217u8),
        ];
        for (rgba, er, eg, eb, ea) in cases {
            let mut surface =
                cairo::ImageSurface::create(cairo::Format::ARgb32, 16, 16).expect("surface");
            {
                let cr = cairo::Context::new(&surface).expect("context");
                draw_ringo_emblem(&cr, 16, 16, rgba);
            }
            surface.flush();
            let stride = surface.stride() as usize;
            let data = surface.data().expect("surface data");

            // ARGB32 on little-endian stores bytes as [B, G, R, A].
            let corner = &data[0..4];
            assert_eq!(corner[3], 0, "top-left corner should stay transparent");

            let center_idx = 8 * stride + 8 * 4;
            let center = &data[center_idx..center_idx + 4];
            assert_eq!(center[2], er, "red channel");
            assert_eq!(center[1], eg, "green channel");
            assert_eq!(center[0], eb, "blue channel");
            assert!((center[3] as i32 - ea as i32).abs() <= 1, "alpha channel {}", center[3]);
        }
    }

    #[test]
    fn draw_inner_corner_fillet_matches_macos_squircle_geometry() {
        let size = INNER_CORNER_RADIUS + 1;
        let mut surface =
            cairo::ImageSurface::create(cairo::Format::ARgb32, size, size).expect("surface");
        let cache = GlassBackdropCache::new();
        let style = PanelCornerStyle {
            bg: [0.1, 0.2, 0.3, 1.0],
            rim: [1.0, 1.0, 1.0, 0.5],
        };
        {
            let cr = cairo::Context::new(&surface).expect("context");
            draw_inner_corner_fillet(&cr, &cache, 1920.0, 1080.0, style);
        }
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().expect("surface data");
        let alpha_at = |x: usize, y: usize| data[y * stride + x * 4 + 3];

        // Spandrel corner at screen (32, 32) is filled; (33, 33) too.
        assert_eq!(alpha_at(1, 1), 255, "spandrel corner must be filled");
        assert_eq!(alpha_at(2, 2), 255, "squircle diagonal inside spandrel must be filled");
        // (6, 6) stays transparent for n=3.1 squircle (whereas a circular arc n=2.0 would fill it).
        assert_eq!(alpha_at(6, 6), 0, "macOS squircle must stay transparent at (6, 6)");
        assert_eq!(alpha_at(10, 10), 0, "curve interior must stay transparent");
        assert_eq!(alpha_at(20, 20), 0, "window corner region must stay transparent");
        // Top/left bar overlap margin stays unfilled at (0, 0).
        assert_eq!(alpha_at(0, 0), 0, "overlap corner (0, 0) must stay transparent");
        // 1px rim meets top hairline at (20, 0) and left hairline at (0, 20).
        assert!(alpha_at(20, 0) > 0, "top rim endpoint must connect at (20, 0)");
        assert!(alpha_at(0, 20) > 0, "left rim endpoint must connect at (0, 20)");
    }

    fn ws(index: usize, row: usize, col: usize, name: &str) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            index,
            row,
            col,
            name: name.to_string(),
            is_fullscreen_space: false,
            window_count: 0,
        }
    }

    #[test]
    fn build_top_bar_spaces_filters_active_row_and_tracks_position() {
        let spaces = vec![
            ws(0, 0, 0, "Desktop 1-1"),
            ws(1, 0, 1, "Desktop 1-2"),
            ws(2, 0, 2, "Desktop 1-3"),
            ws(3, 1, 0, "Desktop 2-1"),
            ws(4, 1, 1, "Desktop 2-2"),
        ];

        let (items, active) = build_top_bar_spaces(&spaces, 1, 0);
        assert_eq!(items.len(), 3);
        assert_eq!(active, 1);
        assert_eq!(items[0].target_workspace, 0);
        assert_eq!(items[1].target_workspace, 1);
        assert_eq!(items[2].target_workspace, 2);

        let (row2_items, row2_active) = build_top_bar_spaces(&spaces, 4, 0);
        assert_eq!(row2_items.len(), 2);
        assert_eq!(row2_active, 1);
        assert_eq!(row2_items[0].target_workspace, 3);
        assert_eq!(row2_items[1].target_workspace, 4);
    }

    #[test]
    fn build_top_bar_spaces_maps_dual_monitor_slots_and_targets() {
        let spaces = vec![
            ws(0, 0, 0, "Desktop 1-1"),
            ws(1, 0, 1, "Desktop 1-2"),
            ws(2, 0, 2, "Desktop 1-3"),
        ];

        let (slot0, active0) = build_top_bar_spaces(&spaces, 0, 0);
        assert_eq!(active0, 0);
        assert_eq!(slot0[2].target_workspace, 2);

        let (slot1, active1) = build_top_bar_spaces(&spaces, 0, 1);
        assert_eq!(active1, 1);
        assert_eq!(slot1[0].target_workspace, 0);
        assert_eq!(slot1[1].target_workspace, 0);
        assert_eq!(slot1[2].target_workspace, 1);
    }

    #[test]
    fn build_top_bar_spaces_handles_empty_workspaces_fallback() {
        let (items, active) = build_top_bar_spaces(&[], 0, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(active, 0);
        assert_eq!(items[0].target_workspace, 0);
    }

    fn win(
        id: u64,
        app_id: &str,
        monitor: &str,
        focused: bool,
        minimized: bool,
    ) -> WindowSnapshot {
        WindowSnapshot {
            id,
            app_id: app_id.to_string(),
            title: format!("Win {id}"),
            wm_class: app_id.to_string(),
            wm_class_instance: app_id.to_string(),
            pid: Some(100 + id as u32),
            workspace: 0,
            monitor: monitor.to_string(),
            rect: ringo_ipc::RectI32::new(0, 0, 800, 600),
            focused,
            minimized,
            fullscreen: false,
            tiled: ringo_ipc::TiledState::None,
            is_x11: false,
            is_steam_game: false,
            is_vm: false,
            gtk_application_id: None,
            gtk_app_menu_object_path: None,
            gtk_menubar_object_path: None,
            gtk_window_object_path: None,
            gtk_unique_bus_name: None,
        }
    }

    #[test]
    fn build_left_bar_open_apps_lists_each_window_separately_and_filters_shell_ui() {
        let windows = vec![
            win(1, "org.ringo.ShellUI", "DP-2", false, false),
            win(2, "firefox", "DP-2", false, false),
            win(3, "custom-raw-app", "HDMI-A-1", false, true),
            win(4, "firefox-bin", "HDMI-A-1", true, false),
            win(5, "org.ringo.ShellUISmoke", "DP-2", false, false),
            win(6, "org.ringo.Terminal", "DP-2", false, true),
        ];

        let items = build_left_bar_open_apps_with(&windows, |w| match w.app_id.as_str() {
            "firefox" | "firefox-bin" => {
                Some(("firefox.desktop".to_string(), "Firefox".to_string()))
            }
            "org.ringo.Terminal" => Some((
                "org.ringo.Terminal.desktop".to_string(),
                "Ringo Terminal".to_string(),
            )),
            _ => None,
        });

        assert_eq!(items.len(), 4);
        assert_eq!(items[0].window_id, 2);
        assert_eq!(items[0].desktop_id.as_deref(), Some("firefox.desktop"));
        assert_eq!(items[0].display_name, "Firefox");
        assert_eq!(items[0].title, "Win 2");
        assert!(!items[0].focused);
        assert!(!items[0].minimized);

        assert_eq!(items[1].window_id, 3);
        assert_eq!(items[1].desktop_id, None);
        assert_eq!(items[1].display_name, "Custom-raw-app");
        assert!(!items[1].focused);
        assert!(items[1].minimized);

        assert_eq!(items[2].window_id, 4);
        assert_eq!(items[2].desktop_id.as_deref(), Some("firefox.desktop"));
        assert_eq!(items[2].display_name, "Firefox");
        assert_eq!(items[2].title, "Win 4");
        assert!(items[2].focused);
        assert!(!items[2].minimized);

        assert_eq!(items[3].window_id, 6);
        assert_eq!(
            items[3].desktop_id.as_deref(),
            Some("org.ringo.Terminal.desktop")
        );
        assert_eq!(items[3].display_name, "Ringo Terminal");
        assert!(items[3].minimized);
    }

    #[test]
    fn format_left_bar_app_tooltip_distinguishes_titles_and_minimized() {
        let with_title = LeftBarAppItem {
            window_id: 1,
            desktop_id: Some("firefox.desktop".into()),
            display_name: "Firefox".into(),
            title: "Docs".into(),
            focused: true,
            minimized: false,
        };
        assert_eq!(format_left_bar_app_tooltip(&with_title), "Firefox — Docs");

        let same_title = LeftBarAppItem {
            window_id: 2,
            desktop_id: Some("firefox.desktop".into()),
            display_name: "Firefox".into(),
            title: "firefox".into(),
            focused: false,
            minimized: false,
        };
        assert_eq!(format_left_bar_app_tooltip(&same_title), "Firefox");

        let minimized_item = LeftBarAppItem {
            window_id: 3,
            desktop_id: Some("org.ringo.Terminal.desktop".into()),
            display_name: "Ringo Terminal".into(),
            title: "fish".into(),
            focused: false,
            minimized: true,
        };
        assert_eq!(
            format_left_bar_app_tooltip(&minimized_item),
            "Ringo Terminal — fish (最小化)"
        );
    }
}
