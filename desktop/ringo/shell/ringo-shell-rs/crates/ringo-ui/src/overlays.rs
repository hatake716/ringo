//! macOS Liquid Glass Control Center, Notification Center + Banners, top-right OSD,
//! and Frosted Modal System Dialogs (`gtk4-layer-shell` overlay windows, strictly bounded history).
//!
//! Uses pure-Rust `crate::sysinfo` (MPRIS2, NetworkManager, BlueZ, PipeWire, Backlight, DND)
//! with zero unavailable CLI dependencies (`playerctl`, `brightnessctl`, `system-settings`).

use chrono::{Datelike, Local, TimeZone, Timelike};
use gio::prelude::*;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use notchnux_core::calendar::CalendarStore;
use ringo_ipc::{
    AppearanceMode, CompositorCommand, EndSessionAction, EndSessionRequest, NotificationItem,
    OsdEvent, OsdKind, PolkitRequest, ScreenshotMode, WindowSnapshot,
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use crate::glass::{make_dynamic_glass_backdrop, GlassBackdropCache, GpuGlassBackdrop};
use crate::ipc_client::IpcClient;
use crate::panel::PANEL_HEIGHT;
use crate::sysinfo::{self, MediaCmd};

const MAX_NOTIFICATIONS: usize = 100;
/// Outer drop-shadow padding defined in `.ringo-cc-outer`, `.ringo-nc-column`, and `.ringo-osd-outer`.
const OVERLAY_SHADOW_TOP: i32 = 4;
const OVERLAY_SHADOW_RIGHT: i32 = 10;
/// Visible macOS 27 gaps: 8px below 32px Menu Bar, 12px from right screen edge (OSD: 10px below Menu Bar).
const OVERLAY_VISIBLE_TOP: i32 = PANEL_HEIGHT + 8;
const OVERLAY_VISIBLE_RIGHT: i32 = 12;
const OVERLAY_TOP_MARGIN: i32 = OVERLAY_VISIBLE_TOP - OVERLAY_SHADOW_TOP;
const OVERLAY_RIGHT_MARGIN: i32 = OVERLAY_VISIBLE_RIGHT - OVERLAY_SHADOW_RIGHT;
const OSD_VISIBLE_TOP: i32 = PANEL_HEIGHT + 10;
const OSD_TOP_MARGIN: i32 = OSD_VISIBLE_TOP - OVERLAY_SHADOW_TOP;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayToggleAction {
    OpenOnMonitor,
    Close,
    MoveToMonitor,
}

fn rebind_layer_window_monitor(window: &gtk::ApplicationWindow, monitor: &gdk::Monitor) -> bool {
    if window.monitor().as_ref() == Some(monitor) {
        return false;
    }
    if window.is_visible() {
        window.set_visible(false);
        window.set_monitor(Some(monitor));
        window.set_visible(true);
    } else {
        window.set_monitor(Some(monitor));
    }
    true
}

pub fn plan_overlay_toggle(
    is_visible: bool,
    current_monitor: Option<&str>,
    target_monitor: &str,
) -> OverlayToggleAction {
    if !is_visible {
        OverlayToggleAction::OpenOnMonitor
    } else if current_monitor == Some(target_monitor) {
        OverlayToggleAction::Close
    } else {
        OverlayToggleAction::MoveToMonitor
    }
}

pub struct ControlCenter {
    pub window: gtk::ApplicationWindow,
    backdrop: GpuGlassBackdrop,
    mon_dims: Rc<Cell<(f64, f64)>>,
    monitor_name: RefCell<Option<String>>,
    light_btn: gtk::Button,
    dark_btn: gtk::Button,
    auto_btn: gtk::Button,
    tiling_mode_btn: gtk::Button,
    tiling_mode_sub: gtk::Label,
    tiling_mode_active: Rc<Cell<bool>>,
    ipc: IpcClient,
}

impl ControlCenter {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: &gtk::Application,
        glass_cache: GlassBackdropCache,
        ipc: IpcClient,
        initial_mode: AppearanceMode,
        initial_auto: bool,
        on_appearance: Rc<dyn Fn(AppearanceMode, bool)>,
        initial_tiling_mode: bool,
        on_tiling_mode: Rc<dyn Fn(bool)>,
    ) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-glass-control-center"));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_margin(Edge::Top, OVERLAY_TOP_MARGIN);
        window.set_margin(Edge::Right, OVERLAY_RIGHT_MARGIN);
        window.set_keyboard_mode(KeyboardMode::OnDemand);

        let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let dims_bg = Rc::clone(&mon_dims);
        let backdrop = make_dynamic_glass_backdrop(glass_cache, 24.0, move |w, _h| {
            let (mw, mh) = dims_bg.get();
            let sx = (mw - w - OVERLAY_VISIBLE_RIGHT as f64).max(0.0);
            let sy = OVERLAY_VISIBLE_TOP as f64;
            (sx, sy, mw, mh)
        });

        let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
        root.add_css_class("ringo-popover");
        root.set_size_request(336, -1);

        // --- Row 1: macOS 27 2-column Bento Header (Left: Connectivity stack, Right: Focus & Quick Controls) ---
        let bento = gtk::Grid::new();
        bento.set_column_spacing(8);
        bento.set_column_homogeneous(true);

        let make_live_btn = |css_class: &str, title: &str, subtitle: &str, icon: &str| {
            let btn = gtk::Button::new();
            btn.add_css_class(css_class);
            btn.set_has_frame(false);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 9);
            row.set_valign(gtk::Align::Center);
            row.set_hexpand(true);

            let circle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            circle.add_css_class("ringo-tile-circle");
            circle.set_halign(gtk::Align::Center);
            circle.set_valign(gtk::Align::Center);
            circle.set_hexpand(false);
            circle.set_vexpand(false);
            let img = gtk::Image::from_icon_name(icon);
            img.set_pixel_size(16);
            img.set_hexpand(true);
            img.set_vexpand(true);
            img.set_halign(gtk::Align::Center);
            img.set_valign(gtk::Align::Center);
            circle.append(&img);

            let labels = gtk::Box::new(gtk::Orientation::Vertical, 1);
            labels.set_valign(gtk::Align::Center);
            labels.set_hexpand(true);
            let tl = gtk::Label::new(Some(title));
            tl.add_css_class("ringo-tile-title");
            tl.set_xalign(0.0);
            tl.set_ellipsize(pango::EllipsizeMode::End);
            let sl = gtk::Label::new(Some(subtitle));
            sl.add_css_class("ringo-tile-sub");
            sl.set_xalign(0.0);
            sl.set_ellipsize(pango::EllipsizeMode::End);
            labels.append(&tl);
            labels.append(&sl);

            row.append(&circle);
            row.append(&labels);
            btn.set_child(Some(&row));
            (btn, img, sl)
        };

        // Left Bento Card: Wi-Fi / Bluetooth / AirDrop connectivity stack (macOS Control Center signature).
        let conn_card = gtk::Box::new(gtk::Orientation::Vertical, 2);
        conn_card.add_css_class("ringo-cc-group");

        // Wi-Fi row: left-click toggles Wi-Fi via NM D-Bus, chevron or right-click opens Wi-Fi settings.
        let (wifi_btn, wifi_img, wifi_sub) = make_live_btn(
            "ringo-cc-group-row",
            "Wi-Fi",
            "確認中…",
            "network-wireless-signal-excellent-symbolic",
        );
        wifi_btn.set_hexpand(true);
        wifi_btn.connect_clicked(|_| sysinfo::toggle_wifi());
        {
            let win_w = window.clone();
            let rc = gtk::GestureClick::builder().button(3).build();
            rc.connect_pressed(move |_, _, _, _| {
                win_w.set_visible(false);
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "wifi"]);
            });
            wifi_btn.add_controller(rc);
        }
        let wifi_row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        wifi_row.append(&wifi_btn);
        let wifi_open_btn = gtk::Button::from_icon_name("go-next-symbolic");
        wifi_open_btn.add_css_class("ringo-cc-group-row");
        wifi_open_btn.set_has_frame(false);
        wifi_open_btn.set_valign(gtk::Align::Center);
        wifi_open_btn.set_tooltip_text(Some("Wi-Fi 設定を開く"));
        {
            let win_w = window.clone();
            wifi_open_btn.connect_clicked(move |_| {
                win_w.set_visible(false);
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "wifi"]);
            });
        }
        wifi_row.append(&wifi_open_btn);
        conn_card.append(&wifi_row);

        // Bluetooth row: left-click toggles BlueZ power, right-click opens Bluetooth settings.
        let (bt_btn, bt_img, bt_sub) = make_live_btn(
            "ringo-cc-group-row",
            "Bluetooth",
            "確認中…",
            "bluetooth-active-symbolic",
        );
        bt_btn.connect_clicked(|_| sysinfo::toggle_bluetooth());
        {
            let rc = gtk::GestureClick::builder().button(3).build();
            rc.connect_pressed(|_, _, _, _| {
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "bluetooth"]);
            });
            bt_btn.add_controller(rc);
        }
        conn_card.append(&bt_btn);

        // File Sharing row
        let (air_btn, _, _) = make_live_btn(
            "ringo-cc-group-row",
            "ファイル共有",
            "端末と送受信",
            "network-transmit-receive-symbolic",
        );
        {
            let win_ad = window.clone();
            air_btn.connect_clicked(move |_| {
                win_ad.set_visible(false);
                if !sysinfo::spawn_detached_app("airdrop-rs", &[]) {
                    sysinfo::spawn_detached_app("airdrop", &[]);
                }
            });
        }
        conn_card.append(&air_btn);
        bento.attach(&conn_card, 0, 0, 1, 1);

        // Right Bento Column: Focus (おやすみモード) + Night Shift + compact Screenshot / Lock pills.
        let right_col = gtk::Box::new(gtk::Orientation::Vertical, 8);

        let (dnd_btn, _, dnd_sub) = make_live_btn(
            "ringo-tile",
            "おやすみモード",
            "オフ",
            "weather-clear-night-symbolic",
        );
        dnd_btn.connect_clicked(|_| {
            sysinfo::toggle_dnd();
        });
        right_col.append(&dnd_btn);

        let (nl_btn, _, nl_sub) = make_live_btn(
            "ringo-tile",
            "Night Shift",
            "オフ",
            "night-light-symbolic",
        );
        nl_btn.connect_clicked(|_| sysinfo::toggle_night_light());
        right_col.append(&nl_btn);

        let util_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        util_box.set_homogeneous(true);
        let ss_btn = gtk::Button::new();
        ss_btn.add_css_class("ringo-tile");
        ss_btn.set_has_frame(false);
        ss_btn.set_tooltip_text(Some("スクリーンショット"));
        let ss_ic = gtk::Image::from_icon_name("camera-photo-symbolic");
        ss_ic.set_pixel_size(18);
        ss_btn.set_child(Some(&ss_ic));
        {
            let ipc_ss = ipc.clone();
            let win_ss = window.clone();
            ss_btn.connect_clicked(move |_| {
                win_ss.set_visible(false);
                ipc_ss.send(CompositorCommand::TriggerScreenshot {
                    mode: ScreenshotMode::Full,
                });
            });
        }
        let lk_btn = gtk::Button::new();
        lk_btn.add_css_class("ringo-tile");
        lk_btn.set_has_frame(false);
        lk_btn.set_tooltip_text(Some("画面をロック (Super+Ctrl+L)"));
        let lk_ic = gtk::Image::from_icon_name("system-lock-screen-symbolic");
        lk_ic.set_pixel_size(18);
        lk_btn.set_child(Some(&lk_ic));
        {
            let ipc_lk = ipc.clone();
            let win_lk = window.clone();
            lk_btn.connect_clicked(move |_| {
                win_lk.set_visible(false);
                ipc_lk.send(CompositorCommand::LockScreen);
            });
        }
        util_box.append(&ss_btn);
        util_box.append(&lk_btn);
        right_col.append(&util_box);
        bento.attach(&right_col, 1, 0, 1, 1);
        root.append(&bento);

        // --- Row 1b: Tiling Window Mode toggle (right-click opens Desktop & Dock settings) ---
        let (tiling_mode_btn, _, tiling_mode_sub) = make_live_btn(
            "ringo-tile",
            "タイリングウィンドウモード",
            if initial_tiling_mode { "オン" } else { "オフ" },
            "view-grid-symbolic",
        );
        let tiling_mode_active = Rc::new(Cell::new(initial_tiling_mode));
        {
            let active_flag = Rc::clone(&tiling_mode_active);
            let on_tm = on_tiling_mode;
            tiling_mode_btn.connect_clicked(move |_| {
                let next = !active_flag.get();
                active_flag.set(next);
                on_tm(next);
            });
        }
        {
            let rc = gtk::GestureClick::builder().button(3).build();
            rc.connect_pressed(|_, _, _, _| {
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "desktop"]);
            });
            tiling_mode_btn.add_controller(rc);
        }
        root.append(&tiling_mode_btn);

        // --- Row 2: Display Section (Brightness slider + 3-way macOS Appearance Chooser grouped per APPEARANCE.md §7) ---
        let display_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        display_card.add_css_class("ringo-cc-slider-card");
        let br_hdr = gtk::Label::new(Some("ディスプレイ"));
        br_hdr.add_css_class("ringo-cc-section-title");
        br_hdr.set_xalign(0.0);
        display_card.append(&br_hdr);

        let br_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let br_icon = gtk::Image::from_icon_name("display-brightness-symbolic");
        br_icon.set_pixel_size(16);
        br_icon.set_valign(gtk::Align::Center);
        let br_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.05, 1.0, 0.02);
        br_scale.add_css_class("ringo-mac-slider");
        br_scale.set_draw_value(false);
        br_scale.set_value(1.0);
        br_scale.set_hexpand(true);
        let br_syncing = Rc::new(Cell::new(false));
        {
            let sync_f = Rc::clone(&br_syncing);
            br_scale.connect_value_changed(move |s| {
                if !sync_f.get() {
                    sysinfo::set_brightness(s.value());
                }
            });
        }
        br_row.append(&br_icon);
        br_row.append(&br_scale);
        br_row.set_visible(false);
        let br_sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        br_sep.add_css_class("ringo-cc-sub-sep");
        br_sep.set_visible(false);
        display_card.append(&br_row);
        display_card.append(&br_sep);

        let app_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        app_box.set_homogeneous(true);

        let make_app_choice = |label: &str, icon: &str, on_click: Box<dyn Fn()>| {
            let btn = gtk::Button::new();
            btn.add_css_class("ringo-cc-app-btn");
            btn.set_has_frame(false);
            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            col.set_halign(gtk::Align::Center);
            let circle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            circle.add_css_class("ringo-tile-circle");
            circle.set_halign(gtk::Align::Center);
            circle.set_valign(gtk::Align::Center);
            circle.set_hexpand(false);
            circle.set_vexpand(false);
            let img = gtk::Image::from_icon_name(icon);
            img.set_pixel_size(16);
            img.set_hexpand(true);
            img.set_vexpand(true);
            img.set_halign(gtk::Align::Center);
            img.set_valign(gtk::Align::Center);
            circle.append(&img);
            let lbl = gtk::Label::new(Some(label));
            lbl.add_css_class("ringo-cc-app-label");
            col.append(&circle);
            col.append(&lbl);
            btn.set_child(Some(&col));
            btn.connect_clicked(move |_| on_click());
            btn
        };

        let on_l = on_appearance.clone();
        let light_btn = make_app_choice(
            "ライト",
            "weather-clear-symbolic",
            Box::new(move || on_l(AppearanceMode::Light, false)),
        );
        let on_d = on_appearance.clone();
        let dark_btn = make_app_choice(
            "ダーク",
            "weather-clear-night-symbolic",
            Box::new(move || on_d(AppearanceMode::Dark, false)),
        );
        let on_a = on_appearance;
        let auto_btn = make_app_choice(
            "自動",
            "preferences-desktop-theme-symbolic",
            Box::new(move || on_a(AppearanceMode::Light, true)),
        );
        app_box.append(&light_btn);
        app_box.append(&dark_btn);
        app_box.append(&auto_btn);
        display_card.append(&app_box);
        root.append(&display_card);

        // --- Row 3: Unified Sound Card (Output + Microphone Input grouped per macOS 27 Control Center) ---
        let sound_card = gtk::Box::new(gtk::Orientation::Vertical, 5);
        sound_card.add_css_class("ringo-cc-slider-card");
        let vol_hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let vol_hdr = gtk::Label::new(Some("サウンド"));
        vol_hdr.add_css_class("ringo-cc-section-title");
        vol_hdr.set_xalign(0.0);
        vol_hdr.set_hexpand(true);
        let vol_pct = gtk::Label::new(Some("75%"));
        vol_pct.add_css_class("ringo-tile-sub");
        vol_hdr_row.append(&vol_hdr);
        vol_hdr_row.append(&vol_pct);

        let vol_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let vol_mute_btn = gtk::Button::from_icon_name("audio-volume-high-symbolic");
        vol_mute_btn.set_has_frame(false);
        vol_mute_btn.add_css_class("ringo-cc-icon-btn");
        vol_mute_btn.connect_clicked(|_| sysinfo::toggle_sink_mute());
        let vol_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.5, 0.02);
        vol_scale.add_css_class("ringo-mac-slider");
        vol_scale.set_draw_value(false);
        vol_scale.set_value(sysinfo::snapshot().audio_out.volume);
        vol_scale.set_hexpand(true);
        let vol_syncing = Rc::new(Cell::new(false));
        {
            let sync_f = Rc::clone(&vol_syncing);
            let pct_c = vol_pct.clone();
            vol_scale.connect_value_changed(move |s| {
                let v = s.value();
                pct_c.set_text(&format!("{}%", (v * 100.0).round() as i32));
                if !sync_f.get() {
                    sysinfo::set_sink_volume(v);
                }
            });
        }
        vol_row.append(&vol_mute_btn);
        vol_row.append(&vol_scale);
        sound_card.append(&vol_hdr_row);
        sound_card.append(&vol_row);

        let sound_sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sound_sep.add_css_class("ringo-cc-sub-sep");
        sound_card.append(&sound_sep);

        let mic_hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let mic_hdr = gtk::Label::new(Some("マイク入力"));
        mic_hdr.add_css_class("ringo-cc-section-title");
        mic_hdr.set_xalign(0.0);
        mic_hdr.set_hexpand(true);
        let mic_pct = gtk::Label::new(Some("75%"));
        mic_pct.add_css_class("ringo-tile-sub");
        mic_hdr_row.append(&mic_hdr);
        mic_hdr_row.append(&mic_pct);

        let mic_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let mic_mute_btn = gtk::Button::from_icon_name("audio-input-microphone-symbolic");
        mic_mute_btn.set_has_frame(false);
        mic_mute_btn.add_css_class("ringo-cc-icon-btn");
        mic_mute_btn.connect_clicked(|_| sysinfo::toggle_source_mute());
        let mic_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.5, 0.02);
        mic_scale.add_css_class("ringo-mac-slider");
        mic_scale.set_draw_value(false);
        mic_scale.set_value(sysinfo::snapshot().audio_in.volume);
        mic_scale.set_hexpand(true);
        let mic_syncing = Rc::new(Cell::new(false));
        {
            let sync_f = Rc::clone(&mic_syncing);
            let pct_c = mic_pct.clone();
            mic_scale.connect_value_changed(move |s| {
                let v = s.value();
                pct_c.set_text(&format!("{}%", (v * 100.0).round() as i32));
                if !sync_f.get() {
                    sysinfo::set_source_volume(v);
                }
            });
        }
        mic_row.append(&mic_mute_btn);
        mic_row.append(&mic_scale);
        sound_card.append(&mic_hdr_row);
        sound_card.append(&mic_row);
        root.append(&sound_card);

        // --- Row 4: Now Playing macOS card (pure-Rust MPRIS2) ---
        let np = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        np.add_css_class("ringo-cc-slider-card");
        let np_icon = gtk::Image::from_icon_name("audio-x-generic-symbolic");
        np_icon.set_pixel_size(24);
        let np_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        np_col.set_hexpand(true);
        let np_lbl = gtk::Label::new(Some("再生中のメディアなし"));
        np_lbl.add_css_class("ringo-tile-title");
        np_lbl.set_xalign(0.0);
        np_lbl.set_ellipsize(pango::EllipsizeMode::End);
        let np_sub = gtk::Label::new(Some("メディア"));
        np_sub.add_css_class("ringo-tile-sub");
        np_sub.set_xalign(0.0);
        np_sub.set_ellipsize(pango::EllipsizeMode::End);
        np_col.append(&np_lbl);
        np_col.append(&np_sub);
        let prev = gtk::Button::from_icon_name("media-skip-backward-symbolic");
        prev.set_has_frame(false);
        prev.add_css_class("ringo-cc-icon-btn");
        prev.connect_clicked(|_| sysinfo::media_control(MediaCmd::Previous));
        let play = gtk::Button::from_icon_name("media-playback-start-symbolic");
        play.set_has_frame(false);
        play.add_css_class("ringo-cc-icon-btn");
        play.connect_clicked(|_| sysinfo::media_control(MediaCmd::PlayPause));
        let next = gtk::Button::from_icon_name("media-skip-forward-symbolic");
        next.set_has_frame(false);
        next.add_css_class("ringo-cc-icon-btn");
        next.connect_clicked(|_| sysinfo::media_control(MediaCmd::Next));
        np.append(&np_icon);
        np.append(&np_col);
        np.append(&prev);
        np.append(&play);
        np.append(&next);
        root.append(&np);

        let frame = gtk::Overlay::new();
        frame.add_css_class("ringo-cc-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.set_child(Some(&backdrop));
        frame.add_overlay(&root);
        frame.set_measure_overlay(&root, true);

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.add_css_class("ringo-cc-outer");
        outer.append(&frame);

        window.set_child(Some(&outer));
        window.set_visible(false);

        let key_ctrl = gtk::EventControllerKey::new();
        let win_esc = window.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape && win_esc.is_visible() {
                win_esc.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key_ctrl);

        // Live 500ms telemetry sync into Control Center tiles/sliders/Now Playing,
        // plus immediate sync on `map` so opening renders fresh values on frame 1.
        let last_rev = Rc::new(Cell::new(u64::MAX));
        let sync_telemetry: Rc<dyn Fn()> = {
            let last_rev = Rc::clone(&last_rev);
            Rc::new(move || {
                let rev = sysinfo::telemetry_revision();
                if rev != last_rev.get() {
                    last_rev.set(rev);
                    let t = sysinfo::snapshot();

                    // Wi-Fi tile
                    if t.wifi.connected {
                        wifi_btn.add_css_class("active");
                        wifi_sub.set_text(if t.wifi.ssid.is_empty() { "接続済み" } else { &t.wifi.ssid });
                        wifi_img.set_icon_name(Some(if t.wifi.ssid == "有線LAN" {
                            "network-wired-symbolic"
                        } else {
                            "network-wireless-signal-excellent-symbolic"
                        }));
                    } else if t.wifi.enabled {
                        wifi_btn.add_css_class("active");
                        wifi_sub.set_text("未接続");
                        wifi_img.set_icon_name(Some("network-wireless-signal-none-symbolic"));
                    } else {
                        wifi_btn.remove_css_class("active");
                        wifi_sub.set_text("オフ");
                        wifi_img.set_icon_name(Some("network-wireless-offline-symbolic"));
                    }

                    // Bluetooth tile
                    if t.bluetooth.powered {
                        bt_btn.add_css_class("active");
                        bt_img.set_icon_name(Some("bluetooth-active-symbolic"));
                        if let Some(first) = t.bluetooth.connected_devices.first() {
                            bt_sub.set_text(first);
                        } else {
                            bt_sub.set_text("オン");
                        }
                    } else {
                        bt_btn.remove_css_class("active");
                        bt_img.set_icon_name(Some("bluetooth-disabled-symbolic"));
                        bt_sub.set_text(if t.bluetooth.available { "オフ" } else { "利用不可" });
                    }

                    // DND tile
                    if t.dnd {
                        dnd_btn.add_css_class("active");
                        dnd_sub.set_text("オン");
                    } else {
                        dnd_btn.remove_css_class("active");
                        dnd_sub.set_text("オフ");
                    }

                    // Night Shift tile
                    if t.night_light {
                        nl_btn.add_css_class("active");
                        nl_sub.set_text("オン");
                    } else {
                        nl_btn.remove_css_class("active");
                        nl_sub.set_text("オフ");
                    }

                    // Backlight slider inside Display section
                    if let Some(br) = t.brightness {
                        br_row.set_visible(true);
                        br_sep.set_visible(true);
                        br_syncing.set(true);
                        br_scale.set_value(br);
                        br_syncing.set(false);
                    } else {
                        br_row.set_visible(false);
                        br_sep.set_visible(false);
                    }

                    // Output volume slider
                    vol_syncing.set(true);
                    vol_scale.set_value(t.audio_out.volume);
                    vol_syncing.set(false);
                    vol_pct.set_text(&if t.audio_out.muted {
                        "消音".to_string()
                    } else {
                        format!("{}%", (t.audio_out.volume * 100.0).round() as i32)
                    });
                    vol_mute_btn.set_icon_name(if t.audio_out.muted || t.audio_out.volume <= 0.01 {
                        "audio-volume-muted-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    });

                    // Input microphone slider
                    mic_syncing.set(true);
                    mic_scale.set_value(t.audio_in.volume);
                    mic_syncing.set(false);
                    mic_pct.set_text(&if t.audio_in.muted {
                        "消音".to_string()
                    } else {
                        format!("{}%", (t.audio_in.volume * 100.0).round() as i32)
                    });
                    mic_mute_btn.set_icon_name(if t.audio_in.muted {
                        "microphone-sensitivity-muted-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    });

                    // Now Playing
                    if t.media.has_track() {
                        np_lbl.set_text(&t.media.title);
                        np_sub.set_text(if t.media.artist.is_empty() { "再生中" } else { &t.media.artist });
                    } else {
                        np_lbl.set_text("再生中のメディアなし");
                        np_sub.set_text("メディア");
                    }
                    play.set_icon_name(if t.media.playing {
                        "media-playback-pause-symbolic"
                    } else {
                        "media-playback-start-symbolic"
                    });
                }
            })
        };
        {
            let sync_map = Rc::clone(&sync_telemetry);
            window.connect_map(move |_| {
                sync_map();
            });
        }
        let weak_win = window.downgrade();
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(w) = weak_win.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !w.is_visible() {
                return glib::ControlFlow::Continue;
            }
            sync_telemetry();
            glib::ControlFlow::Continue
        });

        let cc = Self {
            window,
            backdrop,
            mon_dims,
            monitor_name: RefCell::new(None),
            light_btn,
            dark_btn,
            auto_btn,
            tiling_mode_btn,
            tiling_mode_sub,
            tiling_mode_active,
            ipc,
        };
        cc.sync_appearance_state(initial_mode, initial_auto);
        cc.sync_tiling_mode(initial_tiling_mode);
        cc
    }

    pub fn monitor_name(&self) -> Option<String> {
        self.monitor_name.borrow().clone()
    }

    pub fn clear_monitor(&self) {
        *self.monitor_name.borrow_mut() = None;
        self.window.set_monitor(None);
    }

    pub fn set_monitor(&self, monitor: &gdk::Monitor, mon_name: &str, mon_w: i32, mon_h: i32) {
        let name_changed = self.monitor_name.borrow().as_deref() != Some(mon_name);
        let mon_changed = rebind_layer_window_monitor(&self.window, monitor);
        let new_dims = (mon_w.max(1) as f64, mon_h.max(1) as f64);
        let dims_changed = self.mon_dims.get() != new_dims;
        if name_changed {
            *self.monitor_name.borrow_mut() = Some(mon_name.to_string());
        }
        if dims_changed {
            self.mon_dims.set(new_dims);
        }
        if name_changed || mon_changed || dims_changed {
            self.backdrop.queue_draw();
        }
    }

    pub fn plan_toggle(&self, mon_name: &str) -> OverlayToggleAction {
        plan_overlay_toggle(
            self.is_visible(),
            self.monitor_name.borrow().as_deref(),
            mon_name,
        )
    }

    pub fn toggle_on_monitor(
        &self,
        monitor: &gdk::Monitor,
        mon_name: &str,
        mon_w: i32,
        mon_h: i32,
    ) -> bool {
        match self.plan_toggle(mon_name) {
            OverlayToggleAction::Close => {
                self.window.set_visible(false);
                false
            }
            OverlayToggleAction::OpenOnMonitor => {
                self.set_monitor(monitor, mon_name, mon_w, mon_h);
                sysinfo::refresh_soon();
                self.window.set_visible(true);
                self.backdrop.queue_draw();
                let _ = &self.ipc;
                true
            }
            OverlayToggleAction::MoveToMonitor => {
                self.window.set_visible(false);
                self.set_monitor(monitor, mon_name, mon_w, mon_h);
                sysinfo::refresh_soon();
                self.window.set_visible(true);
                self.backdrop.queue_draw();
                let _ = &self.ipc;
                true
            }
        }
    }

    pub fn sync_appearance_state(&self, mode: AppearanceMode, auto: bool) {
        self.light_btn.remove_css_class("active");
        self.dark_btn.remove_css_class("active");
        self.auto_btn.remove_css_class("active");
        if auto {
            self.auto_btn.add_css_class("active");
        } else if mode == AppearanceMode::Dark {
            self.dark_btn.add_css_class("active");
        } else {
            self.light_btn.add_css_class("active");
        }
    }

    pub fn sync_tiling_mode(&self, enabled: bool) {
        self.tiling_mode_active.set(enabled);
        if enabled {
            self.tiling_mode_btn.add_css_class("active");
            self.tiling_mode_sub.set_text("オン");
        } else {
            self.tiling_mode_btn.remove_css_class("active");
            self.tiling_mode_sub.set_text("オフ");
        }
    }

    pub fn refresh_backdrop(&self) {
        self.backdrop.queue_draw();
    }

    pub fn toggle(&self) {
        let next = !self.window.is_visible();
        if next {
            sysinfo::refresh_soon();
        }
        self.window.set_visible(next);
        self.backdrop.queue_draw();
        let _ = &self.ipc;
    }

    pub fn hide(&self) {
        if self.window.is_visible() {
            self.window.set_visible(false);
        }
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_visible()
    }
}

pub struct NotificationCenter {
    pub window: gtk::ApplicationWindow,
    list_box: gtk::Box,
    fav_row: gtk::Box,
    cal_slot: gtk::Box,
    cal_date_key: Cell<(i32, u32, u32)>,
    history: Rc<RefCell<VecDeque<NotificationItem>>>,
    glass_cache: GlassBackdropCache,
    ipc: IpcClient,
    mon_dims: Rc<Cell<(f64, f64)>>,
    banner_mon_dims: Rc<Cell<(f64, f64)>>,
    monitor_name: Rc<RefCell<Option<String>>>,
    cal_backdrop: GpuGlassBackdrop,
    hdr_backdrop: GpuGlassBackdrop,
    quick_backdrop: GpuGlassBackdrop,
    pub banner_window: gtk::ApplicationWindow,
    banner_backdrop: GpuGlassBackdrop,
    banner_app: gtk::Label,
    banner_title: gtk::Label,
    banner_body: gtk::Label,
    banner_actions: gtk::Box,
    banner_hide_source: Rc<RefCell<Option<glib::SourceId>>>,
    banner_hovered: Rc<Cell<bool>>,
    last_favorites: RefCell<Vec<String>>,
    notif_dirty: Cell<bool>,
    calendar_store: CalendarStore,
}

impl NotificationCenter {
    pub fn new(
        app: &gtk::Application,
        glass_cache: GlassBackdropCache,
        ipc: IpcClient,
        calendar_store: CalendarStore,
        on_edit_widgets: Rc<dyn Fn(Option<String>)>,
    ) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-glass-notifications"));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_margin(Edge::Top, OVERLAY_TOP_MARGIN);
        window.set_margin(Edge::Right, OVERLAY_RIGHT_MARGIN);
        window.set_keyboard_mode(KeyboardMode::OnDemand);

        let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let banner_mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let monitor_name: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        // Transparent right-edge column: macOS 27 Notification Center places Notifications at top,
        // Widgets (Calendar, Spotlight/Quick Apps) below, and "ウィジェットを編集…" at the bottom.
        let column = gtk::Box::new(gtk::Orientation::Vertical, 10);
        column.add_css_class("ringo-nc-column");
        column.set_size_request(368, -1);

        // 1. Notifications Header Card (top of Notification Center per macOS 27).
        let dims_hdr = Rc::clone(&mon_dims);
        let hdr_backdrop = make_dynamic_glass_backdrop(glass_cache.clone(), 24.0, move |w, _h| {
            let (mw, mh) = dims_hdr.get();
            let sx = (mw - w - OVERLAY_VISIBLE_RIGHT as f64).max(0.0);
            let sy = OVERLAY_VISIBLE_TOP as f64;
            (sx, sy, mw, mh)
        });
        let hdr_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        hdr_card.add_css_class("ringo-nc-card");

        let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let lbl = gtk::Label::new(Some("通知センター"));
        lbl.add_css_class("ringo-tile-title");
        lbl.set_hexpand(true);
        lbl.set_xalign(0.0);
        let clear_btn = gtk::Button::with_label("すべて消去");
        clear_btn.add_css_class("ringo-nc-clear-btn");
        clear_btn.set_has_frame(false);
        top_bar.append(&lbl);
        top_bar.append(&clear_btn);
        hdr_card.append(&top_bar);

        let hdr_frame = gtk::Overlay::new();
        hdr_frame.add_css_class("ringo-nc-card-frame");
        hdr_frame.set_overflow(gtk::Overflow::Hidden);
        hdr_frame.set_child(Some(&hdr_backdrop));
        hdr_frame.add_overlay(&hdr_card);
        hdr_frame.set_measure_overlay(&hdr_card, true);
        column.append(&hdr_frame);

        // 2. Scrollable notification cards stack directly below the Notifications header.
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_max_content_height(340);
        scroll.set_propagate_natural_height(true);
        scroll.set_kinetic_scrolling(true);
        scroll.set_overlay_scrolling(true);
        let list_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        scroll.set_child(Some(&list_box));
        column.append(&scroll);

        // 3. Widgets Section — Calendar card below notifications (macOS 27 NC order).
        let dims_cal = Rc::clone(&mon_dims);
        let cal_backdrop = make_dynamic_glass_backdrop(glass_cache.clone(), 24.0, move |w, _h| {
            let (mw, mh) = dims_cal.get();
            let sx = (mw - w - OVERLAY_VISIBLE_RIGHT as f64).max(0.0);
            let sy = OVERLAY_VISIBLE_TOP as f64 + 70.0;
            (sx, sy, mw, mh)
        });
        let cal_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let now = Local::now();
        let cal_date_key = Cell::new((now.year(), now.month(), now.day()));
        cal_slot.append(&crate::calendar_widget::build_nc_calendar_card(&calendar_store));
        let cal_frame = gtk::Overlay::new();
        cal_frame.add_css_class("ringo-nc-card-frame");
        cal_frame.set_overflow(gtk::Overflow::Hidden);
        cal_frame.set_child(Some(&cal_backdrop));
        cal_frame.add_overlay(&cal_slot);
        cal_frame.set_measure_overlay(&cal_slot, true);
        column.append(&cal_frame);

        // 4. Quick Launch & Spotlight Widget Card.
        let dims_quick = Rc::clone(&mon_dims);
        let quick_backdrop = make_dynamic_glass_backdrop(glass_cache.clone(), 24.0, move |w, _h| {
            let (mw, mh) = dims_quick.get();
            let sx = (mw - w - OVERLAY_VISIBLE_RIGHT as f64).max(0.0);
            let sy = OVERLAY_VISIBLE_TOP as f64 + 280.0;
            (sx, sy, mw, mh)
        });
        let quick_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        quick_card.add_css_class("ringo-nc-card");

        let search_btn = gtk::Button::new();
        search_btn.add_css_class("ringo-nc-search-btn");
        search_btn.set_has_frame(false);
        let srow = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let sic = gtk::Image::from_icon_name("system-search-symbolic");
        sic.set_pixel_size(14);
        let slbl = gtk::Label::new(Some("Spotlight 検索…"));
        slbl.set_xalign(0.0);
        slbl.set_hexpand(true);
        let skey = gtk::Label::new(Some("⌘Space"));
        skey.add_css_class("ringo-nc-time");
        srow.append(&sic);
        srow.append(&slbl);
        srow.append(&skey);
        search_btn.set_child(Some(&srow));
        {
            let win_s = window.clone();
            search_btn.connect_clicked(move |_| {
                win_s.set_visible(false);
                sysinfo::spawn_detached_app("nix-spotlight", &[]);
            });
        }
        quick_card.append(&search_btn);

        let fav_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        fav_row.set_homogeneous(true);
        quick_card.append(&fav_row);

        let quick_frame = gtk::Overlay::new();
        quick_frame.add_css_class("ringo-nc-card-frame");
        quick_frame.set_overflow(gtk::Overflow::Hidden);
        quick_frame.set_child(Some(&quick_backdrop));
        quick_frame.add_overlay(&quick_card);
        quick_frame.set_measure_overlay(&quick_card, true);
        column.append(&quick_frame);

        // 5. Footer: Edit Widgets button (authentic macOS Notification Center footer).
        let edit_btn = gtk::Button::with_label("ウィジェットを編集…");
        edit_btn.add_css_class("ringo-nc-clear-btn");
        edit_btn.set_has_frame(false);
        edit_btn.set_halign(gtk::Align::Center);
        {
            let win_e = window.clone();
            let mon_e = Rc::clone(&monitor_name);
            edit_btn.connect_clicked(move |_| {
                win_e.set_visible(false);
                on_edit_widgets(mon_e.borrow().clone());
            });
        }
        column.append(&edit_btn);

        window.set_child(Some(&column));
        window.set_visible(false);

        let nc_key_ctrl = gtk::EventControllerKey::new();
        let nc_win_esc = window.clone();
        nc_key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape && nc_win_esc.is_visible() {
                nc_win_esc.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(nc_key_ctrl);

        // Transient notification banner (top-right, 8px below Menu Bar, 12px from right edge).
        let banner_window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        banner_window.init_layer_shell();
        banner_window.set_layer(Layer::Overlay);
        banner_window.set_namespace(Some("ringo-glass-notification-banner"));
        banner_window.set_anchor(Edge::Top, true);
        banner_window.set_anchor(Edge::Right, true);
        banner_window.set_exclusive_zone(-1);
        banner_window.set_margin(Edge::Top, OVERLAY_TOP_MARGIN);
        banner_window.set_margin(Edge::Right, OVERLAY_RIGHT_MARGIN);
        banner_window.set_keyboard_mode(KeyboardMode::None);

        let dims_ban = Rc::clone(&banner_mon_dims);
        let banner_backdrop = make_dynamic_glass_backdrop(glass_cache.clone(), 24.0, move |w, _h| {
            let (mw, mh) = dims_ban.get();
            let sx = (mw - w - OVERLAY_VISIBLE_RIGHT as f64).max(0.0);
            let sy = OVERLAY_VISIBLE_TOP as f64;
            (sx, sy, mw, mh)
        });
        let banner_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        banner_box.add_css_class("ringo-nc-card");
        banner_box.set_size_request(340, -1);
        let banner_app = gtk::Label::new(Some(""));
        banner_app.add_css_class("ringo-nc-app-name");
        banner_app.set_xalign(0.0);
        let banner_title = gtk::Label::new(Some(""));
        banner_title.add_css_class("ringo-tile-title");
        banner_title.set_xalign(0.0);
        let banner_body = gtk::Label::new(Some(""));
        banner_body.set_xalign(0.0);
        banner_body.set_wrap(true);
        banner_body.add_css_class("ringo-muted");
        let banner_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        banner_actions.set_margin_top(4);
        banner_box.append(&banner_app);
        banner_box.append(&banner_title);
        banner_box.append(&banner_body);
        banner_box.append(&banner_actions);

        let banner_hovered = Rc::new(Cell::new(false));
        let banner_hide_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        {
            let hov = Rc::clone(&banner_hovered);
            let bm = gtk::EventControllerMotion::new();
            bm.connect_enter(move |_, _, _| hov.set(true));
            let hov_l = Rc::clone(&banner_hovered);
            bm.connect_leave(move |_| hov_l.set(false));
            banner_box.add_controller(bm);

            let click = gtk::GestureClick::builder().button(1).build();
            let bw = banner_window.clone();
            let hs = Rc::clone(&banner_hide_source);
            click.connect_pressed(move |_, _, _, _| {
                if let Some(id) = hs.borrow_mut().take() {
                    notchnux_core::remove_source_if_present(id);
                }
                bw.set_visible(false);
            });
            banner_box.add_controller(click);
        }

        let ban_frame = gtk::Overlay::new();
        ban_frame.add_css_class("ringo-nc-card-frame");
        ban_frame.set_overflow(gtk::Overflow::Hidden);
        ban_frame.set_child(Some(&banner_backdrop));
        ban_frame.add_overlay(&banner_box);
        ban_frame.set_measure_overlay(&banner_box, true);
        let ban_outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        ban_outer.add_css_class("ringo-nc-column");
        ban_outer.append(&ban_frame);
        banner_window.set_child(Some(&ban_outer));
        banner_window.set_visible(false);

        let history = Rc::new(RefCell::new(VecDeque::new()));
        let nc = Self {
            window,
            list_box,
            fav_row,
            cal_slot,
            cal_date_key,
            history: Rc::clone(&history),
            glass_cache,
            ipc: ipc.clone(),
            mon_dims,
            banner_mon_dims,
            monitor_name,
            cal_backdrop,
            hdr_backdrop,
            quick_backdrop,
            banner_window,
            banner_backdrop,
            banner_app,
            banner_title,
            banner_body,
            banner_actions,
            banner_hide_source,
            banner_hovered,
            last_favorites: RefCell::new(Vec::new()),
            notif_dirty: Cell::new(false),
            calendar_store,
        };

        let list_clear = nc.list_box.clone();
        let ipc_clear = ipc;
        clear_btn.connect_clicked(move |_| {
            let ids: Vec<u32> = history.borrow().iter().map(|n| n.id).collect();
            history.borrow_mut().clear();
            while let Some(c) = list_clear.first_child() {
                list_clear.remove(&c);
            }
            for id in ids {
                ipc_clear.send(CompositorCommand::NotificationClosedByUser { id, reason: 2 });
            }
        });
        nc
    }

    pub fn set_favorites(&self, favorites: &[String]) {
        let top: Vec<String> = favorites.iter().take(6).cloned().collect();
        if *self.last_favorites.borrow() == top {
            return;
        }
        *self.last_favorites.borrow_mut() = top.clone();
        while let Some(c) = self.fav_row.first_child() {
            self.fav_row.remove(&c);
        }
        for desktop_id in top {
            let name = crate::app_resolver::resolve_desktop_display_name(&desktop_id);
            let img = crate::app_resolver::build_desktop_icon_image(&desktop_id, 28);
            let btn = gtk::Button::new();
            btn.add_css_class("ringo-nc-fav-btn");
            btn.set_has_frame(false);
            btn.set_child(Some(&img));
            btn.set_tooltip_text(Some(&name));
            let ipc_l = self.ipc.clone();
            let win_l = self.window.clone();
            let did = desktop_id;
            btn.connect_clicked(move |_| {
                win_l.set_visible(false);
                crate::app_launcher_widget::record_app_launch(&did);
                ipc_l.send(CompositorCommand::LaunchApp {
                    desktop_id: did.clone(),
                    discrete_gpu: false,
                    origin_rect: None,
                    origin_monitor: None,
                    match_hints: Vec::new(),
                });
            });
            self.fav_row.append(&btn);
        }
    }

    pub fn monitor_name(&self) -> Option<String> {
        self.monitor_name.borrow().clone()
    }

    pub fn clear_monitor(&self) {
        *self.monitor_name.borrow_mut() = None;
        self.window.set_monitor(None);
    }

    pub fn clear_banner_monitor(&self) {
        self.banner_window.set_visible(false);
        self.banner_window.set_monitor(None);
    }

    pub fn banner_monitor(&self) -> Option<gdk::Monitor> {
        self.banner_window.monitor()
    }

    pub fn set_monitor(&self, monitor: &gdk::Monitor, mon_name: &str, mon_w: i32, mon_h: i32) {
        let name_changed = self.monitor_name.borrow().as_deref() != Some(mon_name);
        let mon_changed = rebind_layer_window_monitor(&self.window, monitor);
        let new_dims = (mon_w.max(1) as f64, mon_h.max(1) as f64);
        let dims_changed = self.mon_dims.get() != new_dims;
        if name_changed {
            *self.monitor_name.borrow_mut() = Some(mon_name.to_string());
        }
        if dims_changed {
            self.mon_dims.set(new_dims);
        }
        if name_changed || mon_changed || dims_changed {
            self.refresh_drawer_backdrop();
        }
    }

    pub fn set_banner_monitor(&self, monitor: &gdk::Monitor, mon_w: i32, mon_h: i32) {
        let mon_changed = rebind_layer_window_monitor(&self.banner_window, monitor);
        let new_dims = (mon_w.max(1) as f64, mon_h.max(1) as f64);
        let dims_changed = self.banner_mon_dims.get() != new_dims;
        if dims_changed {
            self.banner_mon_dims.set(new_dims);
        }
        if mon_changed || dims_changed {
            self.banner_backdrop.queue_draw();
        }
    }

    pub fn refresh_drawer_backdrop(&self) {
        self.hdr_backdrop.queue_draw();
        self.cal_backdrop.queue_draw();
        self.quick_backdrop.queue_draw();
        let mut child = self.list_box.first_child();
        while let Some(widget) = child {
            if let Some(overlay) = widget.downcast_ref::<gtk::Overlay>() {
                if let Some(bg) = overlay.child() {
                    bg.queue_draw();
                }
            }
            child = widget.next_sibling();
        }
    }

    pub fn refresh_backdrop(&self) {
        self.refresh_drawer_backdrop();
        self.banner_backdrop.queue_draw();
    }

    pub fn push(&self, item: NotificationItem, allow_banner: bool) {
        let show_banner = allow_banner && !self.window.is_visible() && !sysinfo::is_dnd();
        let banner_item = item.clone();
        {
            let mut hist = self.history.borrow_mut();
            hist.retain(|existing| existing.id != item.id);
            while hist.len() >= MAX_NOTIFICATIONS {
                hist.pop_back();
            }
            hist.push_front(item);
        }
        if self.window.is_visible() {
            self.rebuild();
        } else {
            self.notif_dirty.set(true);
        }
        if show_banner {
            self.show_banner(&banner_item);
        }
    }

    fn show_banner(&self, item: &NotificationItem) {
        self.banner_app.set_text(&item.app_name);
        self.banner_app.set_visible(!item.app_name.is_empty());
        self.banner_title.set_text(&item.summary);
        self.banner_body.set_text(&item.body);
        self.banner_body.set_visible(!item.body.is_empty());

        while let Some(c) = self.banner_actions.first_child() {
            self.banner_actions.remove(&c);
        }
        for (act_key, act_label) in item.actions.iter().take(3) {
            let ab = gtk::Button::with_label(act_label);
            ab.add_css_class("ringo-nc-clear-btn");
            ab.set_has_frame(false);
            let ipc_a = self.ipc.clone();
            let nid = item.id;
            let k = act_key.clone();
            let bw = self.banner_window.clone();
            ab.connect_clicked(move |_| {
                ipc_a.send(CompositorCommand::NotificationActionInvoked {
                    id: nid,
                    action_key: k.clone(),
                });
                bw.set_visible(false);
            });
            self.banner_actions.append(&ab);
        }
        self.banner_actions.set_visible(!item.actions.is_empty());

        self.banner_window.set_visible(true);
        self.banner_backdrop.queue_draw();

        if let Some(id) = self.banner_hide_source.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        let weak_win = self.banner_window.downgrade();
        let hide_slot = Rc::clone(&self.banner_hide_source);
        let hov = Rc::clone(&self.banner_hovered);
        let timeout_ms = if item.expire_timeout_ms > 0 {
            (item.expire_timeout_ms as u64).clamp(2000, 15_000)
        } else {
            5000
        };
        let src = glib::timeout_add_local(Duration::from_millis(timeout_ms), move || {
            if hov.get() {
                return glib::ControlFlow::Continue;
            }
            *hide_slot.borrow_mut() = None;
            if let Some(w) = weak_win.upgrade() {
                w.set_visible(false);
            }
            glib::ControlFlow::Break
        });
        *self.banner_hide_source.borrow_mut() = Some(src);
    }

    fn rebuild_if_visible(&self) {
        if self.window.is_visible() {
            self.rebuild();
        } else {
            self.notif_dirty.set(true);
        }
    }

    pub fn remove(&self, id: u32) {
        self.history.borrow_mut().retain(|n| n.id != id);
        self.rebuild_if_visible();
    }

    /// Dismisses the most recent notification and hides any active banner (`Super+,`).
    pub fn dismiss_latest(&self) {
        if let Some(id) = self.banner_hide_source.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        self.banner_window.set_visible(false);
        let removed = self.history.borrow_mut().pop_front();
        if let Some(item) = removed {
            self.ipc.send(CompositorCommand::NotificationClosedByUser {
                id: item.id,
                reason: 2,
            });
            self.rebuild_if_visible();
        }
    }

    /// Dismisses all notifications and hides any active banner (`Super+Shift+,`).
    pub fn dismiss_all(&self) {
        if let Some(id) = self.banner_hide_source.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        self.banner_window.set_visible(false);
        let ids: Vec<u32> = self.history.borrow_mut().drain(..).map(|n| n.id).collect();
        for id in ids {
            self.ipc.send(CompositorCommand::NotificationClosedByUser {
                id,
                reason: 2,
            });
        }
        self.rebuild_if_visible();
    }

    #[allow(dead_code)]
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.history.borrow().len()
    }

    fn prepare_open(&self) {
        if let Some(id) = self.banner_hide_source.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        self.banner_window.set_visible(false);
        self.calendar_store.refresh_if_stale(300);
        // Refresh calendar if date crossed midnight.
        let now = Local::now();
        let key = (now.year(), now.month(), now.day());
        if self.cal_date_key.get() != key {
            self.cal_date_key.set(key);
            while let Some(c) = self.cal_slot.first_child() {
                self.cal_slot.remove(&c);
            }
            self.cal_slot
                .append(&crate::calendar_widget::build_nc_calendar_card(&self.calendar_store));
        }
        if self.notif_dirty.replace(false) {
            self.rebuild();
        }
        self.refresh_drawer_backdrop();
    }

    pub fn plan_toggle(&self, mon_name: &str) -> OverlayToggleAction {
        plan_overlay_toggle(
            self.is_visible(),
            self.monitor_name.borrow().as_deref(),
            mon_name,
        )
    }

    pub fn toggle_on_monitor(
        &self,
        monitor: &gdk::Monitor,
        mon_name: &str,
        mon_w: i32,
        mon_h: i32,
    ) -> bool {
        match self.plan_toggle(mon_name) {
            OverlayToggleAction::Close => {
                self.window.set_visible(false);
                false
            }
            OverlayToggleAction::OpenOnMonitor => {
                self.set_monitor(monitor, mon_name, mon_w, mon_h);
                self.prepare_open();
                self.window.set_visible(true);
                true
            }
            OverlayToggleAction::MoveToMonitor => {
                self.window.set_visible(false);
                self.set_monitor(monitor, mon_name, mon_w, mon_h);
                self.prepare_open();
                self.window.set_visible(true);
                true
            }
        }
    }

    pub fn toggle(&self) {
        let next = !self.window.is_visible();
        if next {
            self.prepare_open();
        }
        self.window.set_visible(next);
    }

    pub fn hide(&self) {
        if self.window.is_visible() {
            self.window.set_visible(false);
        }
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_visible()
    }

    fn rebuild(&self) {
        while let Some(c) = self.list_box.first_child() {
            self.list_box.remove(&c);
        }
        let items: Vec<NotificationItem> = self.history.borrow().iter().cloned().collect();
        for (idx, n) in items.into_iter().enumerate() {
            let dims = Rc::clone(&self.mon_dims);
            let approx_y = OVERLAY_VISIBLE_TOP as f64 + 62.0 + (idx as f64 * 86.0);
            let bg = make_dynamic_glass_backdrop(self.glass_cache.clone(), 24.0, move |w, _h| {
                let (mw, mh) = dims.get();
                let sx = (mw - w - OVERLAY_VISIBLE_RIGHT as f64).max(0.0);
                (sx, approx_y, mw, mh)
            });
            let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
            card.add_css_class("ringo-nc-card");

            // Top row: App Name + timestamp + per-item dismiss button.
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let app_lbl = gtk::Label::new(Some(if n.app_name.is_empty() {
                "通知"
            } else {
                &n.app_name
            }));
            app_lbl.add_css_class("ringo-nc-app-name");
            app_lbl.set_xalign(0.0);
            app_lbl.set_hexpand(true);

            let ts_str = Local
                .timestamp_opt(n.timestamp_unix, 0)
                .single()
                .map(|dt| format!("{:02}:{:02}", dt.hour(), dt.minute()))
                .unwrap_or_default();
            let ts_lbl = gtk::Label::new(Some(&ts_str));
            ts_lbl.add_css_class("ringo-nc-time");

            let dismiss = gtk::Button::from_icon_name("window-close-symbolic");
            dismiss.add_css_class("ringo-desktop-close-btn");
            dismiss.set_has_frame(false);
            let nid = n.id;
            let hist_c = Rc::clone(&self.history);
            let ipc_d = self.ipc.clone();
            let frame = gtk::Overlay::new();
            let frame_rm = frame.clone();
            let list_rm = self.list_box.clone();
            dismiss.connect_clicked(move |_| {
                hist_c.borrow_mut().retain(|x| x.id != nid);
                if frame_rm.parent().is_some() {
                    list_rm.remove(&frame_rm);
                }
                ipc_d.send(CompositorCommand::NotificationClosedByUser { id: nid, reason: 2 });
            });

            top.append(&app_lbl);
            top.append(&ts_lbl);
            top.append(&dismiss);
            card.append(&top);

            let title = gtk::Label::new(Some(&n.summary));
            title.add_css_class("ringo-tile-title");
            title.set_xalign(0.0);
            title.set_wrap(true);
            card.append(&title);

            if !n.body.is_empty() {
                let body = gtk::Label::new(Some(&n.body));
                body.set_xalign(0.0);
                body.set_wrap(true);
                body.add_css_class("ringo-muted");
                card.append(&body);
            }

            if !n.actions.is_empty() {
                let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                act_row.set_margin_top(4);
                for (act_key, act_label) in n.actions.iter().take(3) {
                    let ab = gtk::Button::with_label(act_label);
                    ab.add_css_class("ringo-nc-clear-btn");
                    ab.set_has_frame(false);
                    let ipc_a = self.ipc.clone();
                    let k = act_key.clone();
                    ab.connect_clicked(move |_| {
                        ipc_a.send(CompositorCommand::NotificationActionInvoked {
                            id: nid,
                            action_key: k.clone(),
                        });
                    });
                    act_row.append(&ab);
                }
                card.append(&act_row);
            }

            frame.add_css_class("ringo-nc-card-frame");
            frame.set_overflow(gtk::Overflow::Hidden);
            frame.set_child(Some(&bg));
            frame.add_overlay(&card);
            frame.set_measure_overlay(&card, true);
            self.list_box.append(&frame);
        }
    }
}

/// Computes the OSD progress bar fill fraction (`0.0..=1.0`) and over-amplification flag
/// for an incoming `OsdEvent`. Returns `(None, false)` when no level bar should be displayed.
pub fn compute_osd_bar_state(ev: &OsdEvent) -> (Option<f64>, bool) {
    let Some(lvl) = ev.level else {
        return (None, false);
    };
    let max = ev.max_level.unwrap_or(1.0).max(0.01);
    let frac = if ev.muted {
        0.0
    } else {
        (lvl / max).clamp(0.0, 1.0)
    };
    let overamplified = !ev.muted && lvl > 1.005;
    (Some(frac), overamplified)
}

pub struct OsdOverlay {
    pub window: gtk::ApplicationWindow,
    backdrop: GpuGlassBackdrop,
    mon_dims: Rc<Cell<(f64, f64)>>,
    icon: gtk::Image,
    label: gtk::Label,
    bar: gtk::ProgressBar,
    hide_source: Rc<RefCell<Option<glib::SourceId>>>,
}

impl OsdOverlay {
    pub fn new(app: &gtk::Application, glass_cache: GlassBackdropCache) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-glass-osd"));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_margin(Edge::Top, OSD_TOP_MARGIN);
        window.set_margin(Edge::Right, OVERLAY_RIGHT_MARGIN);
        window.set_keyboard_mode(KeyboardMode::None);

        let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let dims_bg = Rc::clone(&mon_dims);
        let backdrop = make_dynamic_glass_backdrop(glass_cache, 16.0, move |w, _h| {
            let (mw, mh) = dims_bg.get();
            let sx = (mw - w - OVERLAY_VISIBLE_RIGHT as f64).max(0.0);
            let sy = OSD_VISIBLE_TOP as f64;
            (sx, sy, mw, mh)
        });

        let box_root = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        box_root.add_css_class("ringo-osd");
        box_root.set_valign(gtk::Align::Center);
        let icon = gtk::Image::from_icon_name("audio-volume-medium-symbolic");
        icon.set_pixel_size(20);
        let bar = gtk::ProgressBar::new();
        bar.add_css_class("ringo-osd-bar");
        bar.set_hexpand(true);
        bar.set_valign(gtk::Align::Center);
        bar.set_size_request(140, -1);
        bar.set_visible(false);
        let label = gtk::Label::new(Some(""));
        label.add_css_class("ringo-tile-title");
        box_root.append(&icon);
        box_root.append(&bar);
        box_root.append(&label);

        let frame = gtk::Overlay::new();
        frame.add_css_class("ringo-osd-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.set_child(Some(&backdrop));
        frame.add_overlay(&box_root);
        frame.set_measure_overlay(&box_root, true);
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.add_css_class("ringo-osd-outer");
        outer.append(&frame);

        window.set_child(Some(&outer));
        window.set_visible(false);

        Self {
            window,
            backdrop,
            mon_dims,
            icon,
            label,
            bar,
            hide_source: Rc::new(RefCell::new(None)),
        }
    }

    pub fn clear_monitor(&self) {
        self.window.set_visible(false);
        self.window.set_monitor(None);
    }

    pub fn set_monitor(&self, monitor: &gdk::Monitor, mon_w: i32, mon_h: i32) {
        let mon_changed = rebind_layer_window_monitor(&self.window, monitor);
        let new_dims = (mon_w.max(1) as f64, mon_h.max(1) as f64);
        let dims_changed = self.mon_dims.get() != new_dims;
        if dims_changed {
            self.mon_dims.set(new_dims);
        }
        if mon_changed || dims_changed {
            self.backdrop.queue_draw();
        }
    }

    pub fn refresh_backdrop(&self) {
        self.backdrop.queue_draw();
    }

    pub fn show(&self, ev: &OsdEvent) {
        let icon_name = if let Some(name) = &ev.icon_name {
            name.as_str()
        } else {
            match ev.kind {
                OsdKind::Volume => {
                    if ev.muted || ev.level.is_some_and(|l| l <= 0.005) {
                        "audio-volume-muted-symbolic"
                    } else if ev.level.is_some_and(|l| l < 0.34) {
                        "audio-volume-low-symbolic"
                    } else if ev.level.is_some_and(|l| l < 0.70) {
                        "audio-volume-medium-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    }
                }
                OsdKind::Microphone => {
                    if ev.muted {
                        "microphone-sensitivity-muted-symbolic"
                    } else {
                        "audio-input-microphone-symbolic"
                    }
                }
                OsdKind::Brightness => "display-brightness-symbolic",
                OsdKind::KeyboardBrightness => "keyboard-brightness-symbolic",
                OsdKind::CapsLock => "input-keyboard-symbolic",
                OsdKind::Custom => "dialog-information-symbolic",
            }
        };
        self.icon.set_icon_name(Some(icon_name));

        let (bar_fraction, overamplified) = compute_osd_bar_state(ev);
        if let Some(frac) = bar_fraction {
            self.bar.set_fraction(frac);
            self.bar.set_visible(true);
            if overamplified {
                self.bar.add_css_class("ringo-osd-overamp");
            } else {
                self.bar.remove_css_class("ringo-osd-overamp");
            }
            self.label.add_css_class("ringo-osd-value");
            self.label.set_width_chars(4);
            self.label.set_xalign(1.0);
        } else {
            self.bar.set_visible(false);
            self.bar.remove_css_class("ringo-osd-overamp");
            self.label.remove_css_class("ringo-osd-value");
            self.label.set_width_chars(-1);
            self.label.set_xalign(0.0);
        }

        let text = if ev.muted && ev.label.is_none() {
            "消音".to_string()
        } else {
            ev.label
                .clone()
                .or_else(|| ev.level.map(|l| format!("{}%", (l * 100.0).round() as i32)))
                .unwrap_or_default()
        };
        let changed_text = self.label.text().as_str() != text;
        if changed_text {
            self.label.set_text(&text);
        }
        self.label.set_visible(!text.is_empty());
        if changed_text || !self.window.is_visible() {
            self.window.set_default_size(1, 1);
            self.window.queue_resize();
        }
        self.window.set_visible(true);
        self.backdrop.queue_draw();

        if let Some(id) = self.hide_source.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        let weak_win = self.window.downgrade();
        let slot = Rc::clone(&self.hide_source);
        let src = glib::timeout_add_local_once(Duration::from_millis(1600), move || {
            *slot.borrow_mut() = None;
            if let Some(w) = weak_win.upgrade() {
                w.set_visible(false);
            }
        });
        *self.hide_source.borrow_mut() = Some(src);
    }
}

pub struct SystemDialog {
    pub window: gtk::ApplicationWindow,
    backdrop: GpuGlassBackdrop,
    mon_dims: Rc<Cell<(f64, f64)>>,
    content: gtk::Box,
    ipc: IpcClient,
    on_escape: Rc<RefCell<Option<Box<dyn Fn()>>>>,
}

impl SystemDialog {
    pub fn new(app: &gtk::Application, glass_cache: GlassBackdropCache, ipc: IpcClient) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .css_classes(["ringo-layer"])
            .build();
        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-glass-dialog"));
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::Exclusive);

        let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
        let dims_bg = Rc::clone(&mon_dims);
        let backdrop = make_dynamic_glass_backdrop(glass_cache, 24.0, move |w, h| {
            let (mw, mh) = dims_bg.get();
            (((mw - w) * 0.5).max(0.0), ((mh - h) * 0.5).max(0.0), mw, mh)
        });

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.add_css_class("ringo-dialog");
        content.set_size_request(390, -1);

        let frame = gtk::Overlay::new();
        frame.add_css_class("ringo-cc-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.set_child(Some(&backdrop));
        frame.add_overlay(&content);
        frame.set_measure_overlay(&content, true);

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.add_css_class("ringo-cc-outer");
        outer.append(&frame);
        window.set_child(Some(&outer));
        window.set_visible(false);

        let on_escape: Rc<RefCell<Option<Box<dyn Fn()>>>> = Rc::new(RefCell::new(None));
        let key_ctrl = gtk::EventControllerKey::new();
        let win_esc = window.clone();
        let esc_cb = Rc::clone(&on_escape);
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape && win_esc.is_visible() {
                if let Some(cb) = esc_cb.borrow().as_ref() {
                    cb();
                }
                win_esc.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key_ctrl);

        Self {
            window,
            backdrop,
            mon_dims,
            content,
            ipc,
            on_escape,
        }
    }

    pub fn clear_monitor(&self) {
        self.window.set_visible(false);
        self.window.set_monitor(None);
    }

    pub fn set_monitor(&self, monitor: &gdk::Monitor, mon_w: i32, mon_h: i32) {
        let mon_changed = rebind_layer_window_monitor(&self.window, monitor);
        let new_dims = (mon_w.max(1) as f64, mon_h.max(1) as f64);
        let dims_changed = self.mon_dims.get() != new_dims;
        if dims_changed {
            self.mon_dims.set(new_dims);
        }
        if mon_changed || dims_changed {
            self.backdrop.queue_draw();
        }
    }

    pub fn refresh_backdrop(&self) {
        self.backdrop.queue_draw();
    }

    pub fn show_force_quit(&self, windows: &[WindowSnapshot]) {
        self.clear();
        *self.on_escape.borrow_mut() = None;

        let title = gtk::Label::new(Some("アプリケーションの強制終了"));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        self.content.append(&title);

        let sub = gtk::Label::new(Some("応答しないアプリケーションを選択して強制終了できます。"));
        sub.add_css_class("ringo-muted");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        self.content.append(&sub);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_max_content_height(280);
        scroll.set_propagate_natural_height(true);
        scroll.set_kinetic_scrolling(true);
        scroll.set_overlay_scrolling(true);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 6);

        let visible_windows: Vec<&WindowSnapshot> = windows
            .iter()
            .filter(|w| !crate::app_resolver::is_shell_ui_app_id(&w.app_id))
            .collect();

        if visible_windows.is_empty() {
            let empty = gtk::Label::new(Some("実行中のアプリケーションはありません"));
            empty.add_css_class("ringo-muted");
            empty.set_xalign(0.0);
            list.append(&empty);
        } else {
            for w in visible_windows {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let ic = crate::app_resolver::build_window_icon_image(w, 20);
                let lbl_text = if w.title.is_empty() {
                    crate::app_resolver::resolve_window_display_name(w)
                } else {
                    w.title.clone()
                };
                let lbl = gtk::Label::new(Some(&lbl_text));
                lbl.set_hexpand(true);
                lbl.set_xalign(0.0);
                lbl.set_ellipsize(pango::EllipsizeMode::End);

                let kill_btn = gtk::Button::with_label("強制終了");
                kill_btn.add_css_class("ringo-nc-clear-btn");
                kill_btn.set_has_frame(false);
                let ipc = self.ipc.clone();
                let id = w.id;
                let win = self.window.clone();
                kill_btn.connect_clicked(move |_| {
                    ipc.send(CompositorCommand::ForceKillWindow(id));
                    win.set_visible(false);
                });

                row.append(&ic);
                row.append(&lbl);
                row.append(&kill_btn);
                list.append(&row);
            }
        }
        scroll.set_child(Some(&list));
        self.content.append(&scroll);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("閉じる");
        cancel.set_has_frame(false);
        let win = self.window.clone();
        cancel.connect_clicked(move |_| win.set_visible(false));
        footer.append(&cancel);
        self.content.append(&footer);

        self.window.set_visible(true);
        self.window.present();
        self.backdrop.queue_draw();
    }

    pub fn show_end_session(&self, req: &EndSessionRequest) {
        self.clear();
        let text = match req.action {
            EndSessionAction::Shutdown => "システムを終了しますか？",
            EndSessionAction::Reboot => "再起動しますか？",
            EndSessionAction::Logout => "ログアウトしますか？",
            EndSessionAction::Hibernate => "休止状態にしますか？",
        };
        let title = gtk::Label::new(Some(text));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        self.content.append(&title);

        if !req.inhibitors.is_empty() {
            let inh = gtk::Label::new(Some(&format!(
                "実行中の処理: {}",
                req.inhibitors.join("、")
            )));
            inh.add_css_class("ringo-muted");
            inh.set_xalign(0.0);
            inh.set_wrap(true);
            self.content.append(&inh);
        }

        let ipc_esc = self.ipc.clone();
        let act_esc = req.action;
        *self.on_escape.borrow_mut() = Some(Box::new(move || {
            ipc_esc.send(CompositorCommand::EndSessionResponse {
                action: act_esc,
                confirmed: false,
            });
        }));

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("キャンセル");
        let confirm = gtk::Button::with_label("実行");
        confirm.add_css_class("ringo-accent-btn");

        let ipc_c = self.ipc.clone();
        let act = req.action;
        let win_c = self.window.clone();
        cancel.connect_clicked(move |_| {
            ipc_c.send(CompositorCommand::EndSessionResponse {
                action: act,
                confirmed: false,
            });
            win_c.set_visible(false);
        });
        let ipc_ok = self.ipc.clone();
        let win_ok = self.window.clone();
        confirm.connect_clicked(move |_| {
            ipc_ok.send(CompositorCommand::EndSessionResponse {
                action: act,
                confirmed: true,
            });
            win_ok.set_visible(false);
        });
        row.append(&cancel);
        row.append(&confirm);
        self.content.append(&row);
        self.window.set_visible(true);
        self.window.present();
        self.backdrop.queue_draw();
    }

    pub fn show_polkit(&self, req: &PolkitRequest) {
        self.clear();
        let title = gtk::Label::new(Some(&req.message));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        title.set_wrap(true);
        self.content.append(&title);

        if let Some(prompt) = req.prompt.as_deref().filter(|s| !s.is_empty()) {
            let pl = gtk::Label::new(Some(prompt));
            pl.add_css_class("ringo-muted");
            pl.set_xalign(0.0);
            self.content.append(&pl);
        }

        let ipc_esc = self.ipc.clone();
        let cookie_esc = req.cookie.clone();
        *self.on_escape.borrow_mut() = Some(Box::new(move || {
            ipc_esc.send(CompositorCommand::PolkitResponse {
                cookie: cookie_esc.clone(),
                password: None,
                cancelled: true,
            });
        }));

        // Honor `req.echo_on`: plain Entry when echoing, PasswordEntry otherwise.
        let ipc_ok = self.ipc.clone();
        let cookie_ok = req.cookie.clone();
        let win_ok = self.window.clone();

        let (entry_widget, get_text, bind_activate): (
            gtk::Widget,
            Rc<dyn Fn() -> String>,
            Rc<dyn Fn(Rc<dyn Fn()>)>,
        ) = if req.echo_on {
            let e = gtk::Entry::new();
            let e_get = e.clone();
            let e_act = e.clone();
            (
                e.upcast(),
                Rc::new(move || e_get.text().to_string()),
                Rc::new(move |sub| {
                    e_act.connect_activate(move |_| sub());
                }),
            )
        } else {
            let e = gtk::PasswordEntry::new();
            e.set_show_peek_icon(true);
            let e_get = e.clone();
            let e_act = e.clone();
            (
                e.upcast(),
                Rc::new(move || e_get.text().to_string()),
                Rc::new(move |sub| {
                    e_act.connect_activate(move |_| sub());
                }),
            )
        };
        self.content.append(&entry_widget);

        if let Some(err) = req.error.as_deref().filter(|s| !s.is_empty()) {
            let el = gtk::Label::new(Some(err));
            el.add_css_class("ringo-desktop-error");
            el.set_xalign(0.0);
            el.set_wrap(true);
            self.content.append(&el);
        }

        let submit: Rc<dyn Fn()> = Rc::new(move || {
            ipc_ok.send(CompositorCommand::PolkitResponse {
                cookie: cookie_ok.clone(),
                password: Some(get_text()),
                cancelled: false,
            });
            win_ok.set_visible(false);
        });
        bind_activate(Rc::clone(&submit));

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("キャンセル");
        let ok = gtk::Button::with_label("認証");
        ok.add_css_class("ringo-accent-btn");

        let ipc_c = self.ipc.clone();
        let cookie_c = req.cookie.clone();
        let win_c = self.window.clone();
        cancel.connect_clicked(move |_| {
            ipc_c.send(CompositorCommand::PolkitResponse {
                cookie: cookie_c.clone(),
                password: None,
                cancelled: true,
            });
            win_c.set_visible(false);
        });
        ok.connect_clicked(move |_| submit());
        row.append(&cancel);
        row.append(&ok);
        self.content.append(&row);

        self.window.set_visible(true);
        self.window.present();
        self.backdrop.queue_draw();

        let focus_target = entry_widget;
        glib::idle_add_local_once(move || {
            focus_target.grab_focus();
        });
    }

    pub fn show_system_menu(&self, on_force_quit: Rc<dyn Fn()>) {
        self.clear();
        *self.on_escape.borrow_mut() = None;

        let title = gtk::Label::new(Some("システムメニュー"));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        self.content.append(&title);

        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let add_item = |label: &str, shortcut: &str, action: Box<dyn Fn()>| {
            let btn = gtk::Button::new();
            btn.add_css_class("ringo-menu-item");
            btn.set_has_frame(false);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let lbl = gtk::Label::new(Some(label));
            lbl.set_xalign(0.0);
            lbl.set_hexpand(true);
            row.append(&lbl);
            if !shortcut.is_empty() {
                let sc = gtk::Label::new(Some(shortcut));
                sc.add_css_class("ringo-menu-shortcut");
                row.append(&sc);
            }
            btn.set_child(Some(&row));
            let win = self.window.clone();
            btn.connect_clicked(move |_| {
                win.set_visible(false);
                action();
            });
            list.append(&btn);
        };

        let ipc_l = self.ipc.clone();
        add_item("画面をロック", "Super+Ctrl+L", Box::new(move || {
            ipc_l.send(CompositorCommand::LockScreen);
        }));
        let ipc_s = self.ipc.clone();
        add_item("スリープ", "", Box::new(move || {
            ipc_s.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::Sleep));
        }));
        let ipc_lo = self.ipc.clone();
        add_item("ログアウト…", "", Box::new(move || {
            ipc_lo.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::Logout));
        }));
        let ipc_r = self.ipc.clone();
        add_item("再起動…", "", Box::new(move || {
            ipc_r.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::Restart));
        }));
        let ipc_p = self.ipc.clone();
        add_item("システム終了…", "", Box::new(move || {
            ipc_p.send(CompositorCommand::PowerAction(ringo_ipc::PowerAction::PowerOff));
        }));
        add_item("アプリケーションの強制終了…", "Super+Alt+Esc", Box::new(move || {
            on_force_quit();
        }));
        self.content.append(&list);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("キャンセル");
        cancel.set_has_frame(false);
        let win = self.window.clone();
        cancel.connect_clicked(move |_| win.set_visible(false));
        footer.append(&cancel);
        self.content.append(&footer);

        self.window.set_visible(true);
        self.window.present();
        self.backdrop.queue_draw();

        let focus_cancel = cancel.clone();
        glib::idle_add_local_once(move || {
            focus_cancel.grab_focus();
        });
    }

    pub fn show_keybindings(&self, tmux_only: bool) {
        self.clear();
        *self.on_escape.borrow_mut() = None;
        self.content.set_size_request(560, -1);

        let heading = if tmux_only {
            "Tmux キーボードショートカット"
        } else {
            "キーボードショートカット (Omarchy 準拠)"
        };
        let title = gtk::Label::new(Some(heading));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        self.content.append(&title);

        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("キーまたは操作で検索…"));
        self.content.append(&search);

        let dynamic_entries: Vec<(String, String, String)> = if tmux_only {
            vec![
                ("基本", "Ctrl+B c", "新しいウィンドウを作成"),
                ("基本", "Ctrl+B n / p", "次 / 前のウィンドウへ切替"),
                ("基本", "Ctrl+B 1..9", "指定番号のウィンドウへ切替"),
                ("基本", "Ctrl+B ,", "ウィンドウ名を変更"),
                ("基本", "Ctrl+B &", "ウィンドウを閉じる"),
                ("ペイン", "Ctrl+B %", "左右に分割"),
                ("ペイン", "Ctrl+B \"", "上下に分割"),
                ("ペイン", "Ctrl+B 矢印", "ペイン間を移動"),
                ("ペイン", "Ctrl+B z", "ペインのズーム切替"),
                ("ペイン", "Ctrl+B x", "ペインを閉じる"),
                ("ペイン", "Ctrl+B Space", "ペインレイアウトを切替"),
                ("セッション", "Ctrl+B d", "セッションからデタッチ"),
                ("セッション", "Ctrl+B s", "セッション一覧を表示"),
                ("コピー (vi)", "Ctrl+B [", "コピーモードに入る (q で終了)"),
                ("コピー (vi)", "v / y", "選択開始 / コピー"),
                ("コピー (vi)", "Ctrl+B ]", "貼り付け"),
            ]
            .into_iter()
            .map(|(c, k, d)| (c.to_string(), k.to_string(), d.to_string()))
            .collect()
        } else {
            let cfg = ringo_common::keybindings::KeybindingsConfig::load();
            let mut out: Vec<(String, String, String)> = Vec::new();
            for def in ringo_common::keybindings::BUILTIN_SHORTCUTS {
                let binds = cfg.effective_bindings(def.id);
                let key_disp = ringo_common::keybindings::format_bindings_display(&binds);
                let desc = match cfg.effective_command(def.id) {
                    Some(cmd) if !cmd.is_empty() => format!("{} ({cmd})", def.label),
                    _ => def.label.to_string(),
                };
                out.push((def.category.to_string(), key_disp, desc));
            }
            for c in &cfg.custom {
                let key_disp = ringo_common::keybindings::format_bindings_display(&c.bindings);
                out.push((
                    "カスタム".to_string(),
                    key_disp,
                    format!("{} ({})", c.label, c.command),
                ));
            }
            out
        };

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_max_content_height(460);
        scroll.set_propagate_natural_height(true);
        scroll.set_kinetic_scrolling(true);
        scroll.set_overlay_scrolling(true);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);

        let rows: Rc<RefCell<Vec<(String, gtk::Widget)>>> = Rc::new(RefCell::new(Vec::new()));
        let mut last_cat = String::new();
        for (cat, key, desc) in &dynamic_entries {
            if *cat != last_cat {
                let hdr = gtk::Label::new(Some(cat));
                hdr.add_css_class("ringo-nc-app-name");
                hdr.set_xalign(0.0);
                hdr.set_margin_top(6);
                list.append(&hdr);
                last_cat = cat.clone();
            }
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let k_lbl = gtk::Label::new(Some(key));
            k_lbl.add_css_class("ringo-menu-shortcut");
            k_lbl.set_xalign(0.0);
            k_lbl.set_width_chars(28);
            let d_lbl = gtk::Label::new(Some(desc));
            d_lbl.set_xalign(0.0);
            d_lbl.set_hexpand(true);
            d_lbl.set_wrap(true);
            row.append(&k_lbl);
            row.append(&d_lbl);
            list.append(&row);
            rows.borrow_mut().push((
                format!("{cat} {key} {desc}").to_lowercase(),
                row.upcast(),
            ));
        }
        scroll.set_child(Some(&list));
        self.content.append(&scroll);

        let rows_f = Rc::clone(&rows);
        search.connect_search_changed(move |entry| {
            let q = entry.text().trim().to_lowercase();
            for (haystack, widget) in rows_f.borrow().iter() {
                widget.set_visible(q.is_empty() || haystack.contains(&q));
            }
        });

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        if !tmux_only {
            let edit_btn = gtk::Button::with_label("システム設定で変更…");
            edit_btn.add_css_class("ringo-nc-clear-btn");
            edit_btn.set_has_frame(false);
            let win_e = self.window.clone();
            edit_btn.connect_clicked(move |_| {
                win_e.set_visible(false);
                sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "keyboard"]);
            });
            footer.append(&edit_btn);
        }
        let close = gtk::Button::with_label("閉じる");
        close.set_has_frame(false);
        let win = self.window.clone();
        close.connect_clicked(move |_| win.set_visible(false));
        footer.append(&close);
        self.content.append(&footer);

        self.window.set_visible(true);
        self.window.present();
        self.backdrop.queue_draw();
        let focus_target = search;
        glib::idle_add_local_once(move || {
            focus_target.grab_focus();
        });
    }

    pub fn show_clipboard_manager(&self) {
        self.clear();
        *self.on_escape.borrow_mut() = None;
        self.content.set_size_request(520, -1);

        let title = gtk::Label::new(Some("クリップボード履歴"));
        title.add_css_class("ringo-tile-title");
        title.set_xalign(0.0);
        self.content.append(&title);

        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("履歴を検索…"));
        self.content.append(&search);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_max_content_height(380);
        scroll.set_propagate_natural_height(true);
        scroll.set_kinetic_scrolling(true);
        scroll.set_overlay_scrolling(true);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let loading = gtk::Label::new(Some("読み込み中…"));
        loading.add_css_class("ringo-muted");
        loading.set_xalign(0.0);
        list.append(&loading);
        scroll.set_child(Some(&list));
        self.content.append(&scroll);

        let rows: Rc<RefCell<Vec<(String, gtk::Widget)>>> = Rc::new(RefCell::new(Vec::new()));
        let rows_f = Rc::clone(&rows);
        search.connect_search_changed(move |entry| {
            let q = entry.text().trim().to_lowercase();
            for (haystack, widget) in rows_f.borrow().iter() {
                widget.set_visible(q.is_empty() || haystack.contains(&q));
            }
        });

        let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<(u64, String, String)>, String>>();
        if let Some(rt) = sysinfo::runtime() {
            rt.spawn(async move {
                let res = async {
                    let conn = sysinfo::session_connection()
                        .await
                        .ok_or_else(|| "D-Bus session unavailable".to_string())?;
                    let reply = conn
                        .call_method(
                            Some("org.clipcat.clipcat"),
                            "/org/clipcat/clipcat/manager",
                            Some("org.clipcat.clipcat.Manager"),
                            "List",
                            &(120u64,),
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    let mut raw: Vec<(u64, String, u32, i64, String)> = reply
                        .body()
                        .deserialize()
                        .map_err(|e| e.to_string())?;
                    raw.sort_by(|a, b| b.3.cmp(&a.3));
                    let items = raw
                        .into_iter()
                        .take(30)
                        .map(|(id, mime, _kind, _ts, preview)| (id, mime, preview))
                        .collect();
                    Ok(items)
                }
                .await;
                let _ = tx.send(res);
            });
        } else {
            let _ = tx.send(Err("ランタイムが利用できません".to_string()));
        }

        let list_cb = list.clone();
        let rows_cb = Rc::clone(&rows);
        let win_cb = self.window.clone();
        let search_cb = search.clone();
        glib::timeout_add_local(Duration::from_millis(40), move || {
            match rx.try_recv() {
                Ok(res) => {
                    while let Some(c) = list_cb.first_child() {
                        list_cb.remove(&c);
                    }
                    rows_cb.borrow_mut().clear();
                    match res {
                        Ok(items) if items.is_empty() => {
                            let empty = gtk::Label::new(Some("クリップボード履歴は空です"));
                            empty.add_css_class("ringo-muted");
                            empty.set_xalign(0.0);
                            list_cb.append(&empty);
                        }
                        Ok(items) => {
                            let query = search_cb.text().trim().to_lowercase();
                            for (id, mime, preview) in items {
                                let normalized: String =
                                    preview.split_whitespace().collect::<Vec<_>>().join(" ");
                                let display = if normalized.trim().is_empty() {
                                    if mime.starts_with("image/") {
                                        format!("[画像 ({mime})]")
                                    } else {
                                        "(空のクリップ)".to_string()
                                    }
                                } else if normalized.chars().count() > 72 {
                                    let mut s: String = normalized.chars().take(71).collect();
                                    s.push('…');
                                    s
                                } else {
                                    normalized.clone()
                                };
                                let btn = gtk::Button::new();
                                btn.add_css_class("ringo-menu-item");
                                btn.set_has_frame(false);
                                let lbl = gtk::Label::new(Some(&display));
                                lbl.set_xalign(0.0);
                                lbl.set_hexpand(true);
                                lbl.set_ellipsize(pango::EllipsizeMode::End);
                                btn.set_child(Some(&lbl));
                                let win_p = win_cb.clone();
                                btn.connect_clicked(move |_| {
                                    if let Some(rt) = sysinfo::runtime() {
                                        rt.spawn(async move {
                                            if let Some(conn) = sysinfo::session_connection().await {
                                                let _ = conn
                                                    .call_method(
                                                        Some("org.clipcat.clipcat"),
                                                        "/org/clipcat/clipcat/manager",
                                                        Some("org.clipcat.clipcat.Manager"),
                                                        "Mark",
                                                        &(id, 0u32),
                                                    )
                                                    .await;
                                            }
                                        });
                                    }
                                    win_p.set_visible(false);
                                });
                                let hay = normalized.to_lowercase();
                                btn.set_visible(query.is_empty() || hay.contains(&query));
                                list_cb.append(&btn);
                                rows_cb.borrow_mut().push((hay, btn.upcast()));
                            }
                        }
                        Err(err) => {
                            let el = gtk::Label::new(Some(&format!(
                                "クリップボード履歴を取得できませんでした: {err}"
                            )));
                            el.add_css_class("ringo-muted");
                            el.set_xalign(0.0);
                            el.set_wrap(true);
                            list_cb.append(&el);
                        }
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            }
        });

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let clear_btn = gtk::Button::with_label("履歴をすべて消去");
        clear_btn.add_css_class("ringo-nc-clear-btn");
        clear_btn.set_has_frame(false);
        let win_clr = self.window.clone();
        clear_btn.connect_clicked(move |_| {
            if let Some(rt) = sysinfo::runtime() {
                rt.spawn(async move {
                    if let Some(conn) = sysinfo::session_connection().await {
                        let _ = conn
                            .call_method(
                                Some("org.clipcat.clipcat"),
                                "/org/clipcat/clipcat/manager",
                                Some("org.clipcat.clipcat.Manager"),
                                "Clear",
                                &(),
                            )
                            .await;
                        let _ = conn
                            .call_method(
                                Some("org.clipcat.clipcat"),
                                "/org/clipcat/clipcat/history",
                                Some("org.clipcat.clipcat.History"),
                                "Clear",
                                &(),
                            )
                            .await;
                    }
                });
            }
            win_clr.set_visible(false);
        });
        let close = gtk::Button::with_label("閉じる");
        close.set_has_frame(false);
        let win = self.window.clone();
        close.connect_clicked(move |_| win.set_visible(false));
        footer.append(&clear_btn);
        footer.append(&close);
        self.content.append(&footer);

        self.window.set_visible(true);
        self.window.present();
        self.backdrop.queue_draw();
        let focus_target = search;
        glib::idle_add_local_once(move || {
            focus_target.grab_focus();
        });
    }

    pub fn dismiss(&self) {
        *self.on_escape.borrow_mut() = None;
        self.window.set_visible(false);
    }

    fn clear(&self) {
        self.content.set_size_request(390, -1);
        while let Some(c) = self.content.first_child() {
            self.content.remove(&c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_history_cap_constant_is_bounded() {
        assert_eq!(MAX_NOTIFICATIONS, 100);
    }

    #[test]
    fn plan_overlay_toggle_hidden_opens_on_target_monitor() {
        assert_eq!(
            plan_overlay_toggle(false, None, "DP-2"),
            OverlayToggleAction::OpenOnMonitor
        );
        assert_eq!(
            plan_overlay_toggle(false, None, "HDMI-A-1"),
            OverlayToggleAction::OpenOnMonitor
        );
        assert_eq!(
            plan_overlay_toggle(false, Some("DP-2"), "HDMI-A-1"),
            OverlayToggleAction::OpenOnMonitor
        );
        assert_eq!(
            plan_overlay_toggle(false, Some("HDMI-A-1"), "HDMI-A-1"),
            OverlayToggleAction::OpenOnMonitor
        );
    }

    #[test]
    fn plan_overlay_toggle_visible_same_monitor_closes() {
        assert_eq!(
            plan_overlay_toggle(true, Some("DP-2"), "DP-2"),
            OverlayToggleAction::Close
        );
        assert_eq!(
            plan_overlay_toggle(true, Some("HDMI-A-1"), "HDMI-A-1"),
            OverlayToggleAction::Close
        );
    }

    #[test]
    fn plan_overlay_toggle_visible_other_or_unset_monitor_moves() {
        assert_eq!(
            plan_overlay_toggle(true, Some("DP-2"), "HDMI-A-1"),
            OverlayToggleAction::MoveToMonitor
        );
        assert_eq!(
            plan_overlay_toggle(true, Some("HDMI-A-1"), "DP-2"),
            OverlayToggleAction::MoveToMonitor
        );
        assert_eq!(
            plan_overlay_toggle(true, None, "HDMI-A-1"),
            OverlayToggleAction::MoveToMonitor
        );
    }

    #[test]
    fn compute_osd_bar_state_maps_volume_and_mute_accurately() {
        let normal = OsdEvent {
            kind: OsdKind::Volume,
            level: Some(0.45),
            max_level: Some(1.0),
            muted: false,
            icon_name: None,
            label: Some("45%".into()),
        };
        assert_eq!(compute_osd_bar_state(&normal), (Some(0.45), false));

        let muted = OsdEvent {
            muted: true,
            ..normal.clone()
        };
        assert_eq!(compute_osd_bar_state(&muted), (Some(0.0), false));

        let overamp = OsdEvent {
            level: Some(1.20),
            max_level: Some(1.5),
            muted: false,
            ..normal.clone()
        };
        let (overamp_frac, overamp_flag) = compute_osd_bar_state(&overamp);
        assert!(overamp_flag);
        assert!((overamp_frac.unwrap() - 0.8).abs() < 1e-9);

        let custom_text = OsdEvent {
            kind: OsdKind::Custom,
            level: None,
            max_level: None,
            muted: false,
            icon_name: None,
            label: Some("トップバー: 表示".into()),
        };
        assert_eq!(compute_osd_bar_state(&custom_text), (None, false));
    }
}
