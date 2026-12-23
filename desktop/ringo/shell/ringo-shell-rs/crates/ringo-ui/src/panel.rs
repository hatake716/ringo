//! Per-monitor 32px macOS top menu bar (`Layer::Top`, exclusive zone = 32, namespace `ringo-glass-panel`).
//! Modeled directly on `desktop/ringo/extensions/ringo-desktop/stylesheet.css` & `lib/menu-bar.js`.
//! Integrates Ringo Logo Apple Menu (with shortcut hints), clickable bold active app / Global Menu,
//! SNI Tray, Fcitx5 IME indicator (`あ`/`A`), Spotlight trigger, live Volume/Wi-Fi/Bluetooth/Battery/DND
//! status indicators, Control Center toggle, and Japanese-localized Clock / Notification Center toggle.

use chrono::{Datelike, Local, Timelike, Weekday};
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use ringo_ipc::{AppearanceMode, CompositorCommand, MonitorSnapshot, WindowSnapshot};
use std::cell::Cell;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::glass::{make_dynamic_glass_backdrop, GlassBackdropCache};
use crate::global_menu::GlobalMenuBar;
use crate::ipc_client::IpcClient;
use crate::style::bar_alpha;
use crate::sysinfo;
use crate::tray::TrayManager;

pub const PANEL_HEIGHT: i32 = 32;

static IME_ACTIVE: AtomicBool = AtomicBool::new(false);
static IME_POLLER_STARTED: AtomicBool = AtomicBool::new(false);

fn ensure_ime_poller() {
    if IME_POLLER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            let mut proxy: Option<zbus::Proxy<'static>> = None;
            loop {
                if proxy.is_none() {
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
                }
                if let Some(ref p) = proxy {
                    match p.call::<_, _, i32>("State", &()).await {
                        Ok(state) => {
                            IME_ACTIVE.store(state == 2, Ordering::Relaxed);
                        }
                        Err(_) => {
                            IME_ACTIVE.store(false, Ordering::Relaxed);
                            proxy = None;
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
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

fn draw_ringo_emblem(cr: &cairo::Context, w: i32, h: i32, color: gdk::RGBA) {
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
    let cell = ((w as f64) / (*cols as f64)).min((h as f64) / (*rows as f64));
    let ox = ((w as f64) - (*cols as f64) * cell) * 0.5;
    let oy = ((h as f64) - (*rows as f64) * cell) * 0.5;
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
        draw_ringo_emblem(cr, w, h, widget.color());
    });
    da
}

/// Draws the authentic macOS twin-toggle Control Center glyph (`macos-control-center-symbolic.svg`)
/// using the current CSS foreground color so it dynamically tracks Light/Dark adaptive contrast.
fn build_control_center_glyph() -> gtk::DrawingArea {
    let da = gtk::DrawingArea::new();
    da.add_css_class("ringo-panel-glyph");
    da.set_content_width(16);
    da.set_content_height(16);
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

pub struct PanelWindow {
    pub _monitor_name: String,
    pub window: gtk::ApplicationWindow,
    overlay: gtk::Overlay,
    bar: gtk::CenterBox,
    clock_btn: gtk::Button,
    backdrop: gtk::DrawingArea,
    logo_glyph: gtk::DrawingArea,
    cc_glyph: gtk::DrawingArea,
    mon_dims: Rc<Cell<(f64, f64)>>,
    global_menu: GlobalMenuBar,
    _tray: TrayManager,
    top_scroll_strip: gtk::ApplicationWindow,
    hide_panel: Cell<bool>,
    reclaim_space: Cell<bool>,
    user_hidden: Cell<bool>,
    top_scroll: Cell<bool>,
    last_mon_vis: Cell<bool>,
    last_overview: Cell<bool>,
    last_vis_state: Cell<Option<(bool, bool, bool, bool, bool, i32, bool)>>,
    last_hide_date_menu: Cell<Option<bool>>,
    last_dark_glyph: Cell<Option<bool>>,
}

impl Drop for PanelWindow {
    fn drop(&mut self) {
        self.top_scroll_strip.set_visible(false);
        self.top_scroll_strip.destroy();
    }
}

impl PanelWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        monitor: &gdk::Monitor,
        monitor_name: String,
        is_primary: bool,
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

        // --- Left: Ringo (NixOS) Apple Menu + clickable active app / Global Menu ---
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

        let global_menu = GlobalMenuBar::new(ipc.clone());
        left.append(&global_menu.container);
        bar.set_start_widget(Some(&left));

        // Center stays clean — NotchWindow hangs as its own Layer::Overlay pill flush at top-center.

        // --- Right (macOS 27 canonical order, left-to-right):
        //     [3rd-party SNI Tray] [IME あ/A] [Bluetooth] [Sound] [Wi-Fi] [Battery] [Focus/DND] [Spotlight] [Control Center] [Date & Time] ---
        let right = gtk::Box::new(gtk::Orientation::Horizontal, 1);
        right.set_valign(gtk::Align::Center);
        let tray = TrayManager::new(is_primary);
        right.append(&tray.container);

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
        bt_icon.set_pixel_size(15);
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
        vol_icon.set_pixel_size(16);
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
        net_icon.set_pixel_size(16);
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
        let batt_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let batt_icon = gtk::Image::from_icon_name("battery-good-symbolic");
        batt_icon.set_pixel_size(15);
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
        dnd_icon.set_pixel_size(14);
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
        spot_img.set_pixel_size(15);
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

        glib::timeout_add_local(std::time::Duration::from_millis(400), move || {
            let Some(lbl) = weak_label.upgrade() else {
                return glib::ControlFlow::Break;
            };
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
            global_menu,
            _tray: tray,
            top_scroll_strip,
            hide_panel: Cell::new(false),
            reclaim_space: Cell::new(false),
            user_hidden: Cell::new(false),
            top_scroll: Cell::new(false),
            last_mon_vis: Cell::new(true),
            last_overview: Cell::new(false),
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
        let mw_i32 = self.mon_dims.get().0.ceil().max(1.0) as i32;
        let has_surface = self.window.surface().is_some();
        let state = (mon_vis, hide, reclaim, top_scroll, overview, mw_i32, has_surface);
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
        focused: Option<&WindowSnapshot>,
        mode: AppearanceMode,
        top_bar_tint: f64,
    ) {
        self.last_mon_vis.set(!mon.fullscreen && !mon.vm_blocked);
        let new_dims = (mon.width.max(1) as f64, mon.height.max(1) as f64);
        if self.mon_dims.get() != new_dims {
            self.mon_dims.set(new_dims);
            self.window.set_default_size(mon.width.max(1), PANEL_HEIGHT);
            self.top_scroll_strip.set_default_size(mon.width.max(1), 4);
            self.backdrop.queue_draw();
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
            } else {
                self.bar.add_css_class("macos-panel-light");
                self.bar.remove_css_class("macos-panel-dark");
            }
            self.logo_glyph.queue_draw();
            self.cc_glyph.queue_draw();
        }
        self.global_menu.update_focused(focused);
    }

    pub fn refresh_backdrop(&self) {
        self.backdrop.queue_draw();
        self.logo_glyph.queue_draw();
        self.cc_glyph.queue_draw();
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
}
