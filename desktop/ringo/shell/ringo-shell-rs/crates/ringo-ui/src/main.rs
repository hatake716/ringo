//! `ringo-shell-ui` — Pure-Rust GTK4 + `gtk4-layer-shell` macOS Liquid Glass desktop chrome
//! for `ringo-shell`, with real-time `dconf watch` + Matugen palette synchronization.

mod ai_quota;
mod app_launcher_widget;
mod appearance;
mod app_resolver;
mod calendar_widget;
mod desktop;
mod dock;
mod glass;
mod ipc_client;
mod ipod_music_widget;
mod market;
mod memory_graph_widget;
mod notch;
mod notifications_policy;
mod overlays;
mod panel;
mod pixel_widgets;
mod screen_time;
mod screen_time_widget;
mod style;
mod sysinfo;
mod tray;
mod widgets;

use gio::prelude::*;
use gtk::prelude::*;
use gtk4_layer_shell::LayerShell;
use ringo_ipc::{
    read_ringo_settings, AppearanceMode, CompositorCommand, CompositorEvent, GlassConfig,
    LiquidGlassSettings, MatugenSurfaceTokens, MonitorSnapshot, RingoSettingsSnapshot,
    WindowSnapshot, WorkspaceSnapshot,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use desktop::DesktopManager;
use dock::DockWindow;
use glass::GlassBackdropCache;
use ipc_client::IpcClient;
use notch::{NotchControlConfig, NotchWindow};
use notchnux_core::calendar::{CalendarEvent, CalendarStore, CalendarSyncState};
use notchnux_core::config::{ConfigStore, WeatherLocation};
use overlays::{ControlCenter, NotificationCenter, OsdOverlay, OverlayToggleAction, SystemDialog};
use panel::PanelWindow;
use widgets::{
    load_stock_symbols, load_widget_layout, load_world_zones, WidgetItem, WidgetsWindow,
};

fn build_notch_style_config(cfg: &ConfigStore) -> style::NotchStyleConfig {
    style::NotchStyleConfig { blur: cfg.blur() }
}

static DCONF_WAKE_TRIGGER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DCONF_DEBOUNCE_SCHEDULED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

thread_local! {
    static DCONF_WATCH_CALLBACK: RefCell<Option<Rc<dyn Fn()>>> =
        const { RefCell::new(None) };
}

#[derive(Clone, PartialEq)]
struct CssInputKey {
    appearance: AppearanceMode,
    liquid_glass: ringo_ipc::LiquidGlassSettings,
    accent_hex: String,
    matugen: ringo_ipc::MatugenSurfaceTokens,
    luma_bucket: i32,
    high_contrast: bool,
    notch_blur: notchnux_core::config::BlurConfig,
}

fn apply_css_provider(
    provider: &gtk::CssProvider,
    last_css_key: &RefCell<Option<CssInputKey>>,
    settings: &RingoSettingsSnapshot,
    notch_cfg: &ConfigStore,
    luma: f64,
) {
    let notch_style = build_notch_style_config(notch_cfg);
    let key = CssInputKey {
        appearance: settings.appearance,
        liquid_glass: settings.liquid_glass.clone(),
        accent_hex: settings.accent_hex.clone(),
        matugen: settings.matugen.clone(),
        luma_bucket: (luma.clamp(0.0, 1.0) * 200.0).round() as i32,
        high_contrast: settings.high_contrast,
        notch_blur: notch_style.blur.clone(),
    };
    {
        let prev = last_css_key.borrow();
        if prev.as_ref() == Some(&key) {
            return;
        }
    }
    let css = style::build_css_with_notch(
        settings.appearance,
        &settings.liquid_glass,
        &settings.accent_hex,
        &settings.matugen,
        luma,
        settings.high_contrast,
        &notch_style,
    );
    provider.load_from_string(&css);
    *last_css_key.borrow_mut() = Some(key);
}

fn notch_config_mtime(cfg: &ConfigStore) -> Option<SystemTime> {
    std::fs::metadata(cfg.path()).ok()?.modified().ok()
}

fn reload_notch_blur_caches(
    collapsed: &GlassBackdropCache,
    expanded: &GlassBackdropCache,
    wp_uri: &str,
    cfg: &ConfigStore,
    high_contrast: bool,
) -> bool {
    let blur = cfg.blur();
    if !blur.enabled || high_contrast {
        return false;
    }
    let c = collapsed.ensure_loaded_gpu_only(wp_uri, blur.collapsed_radius);
    let e = expanded.ensure_loaded_gpu_only(wp_uri, blur.expanded_radius);
    c || e
}

fn collect_gdk_monitors(display: &gdk::Display) -> Vec<gdk::Monitor> {
    let list = display.monitors();
    (0..list.n_items())
        .filter_map(|i| list.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok()))
        .collect()
}

fn select_gdk_monitor_index(
    candidates: &[(bool, Option<&str>)],
    target_name: &str,
    total_ipc_monitors: usize,
) -> Option<usize> {
    if let Some(idx) = candidates
        .iter()
        .rposition(|(valid, conn)| *valid && *conn == Some(target_name))
    {
        return Some(idx);
    }
    if total_ipc_monitors == 1 {
        let valid_count = candidates.iter().filter(|(valid, _)| *valid).count();
        if valid_count == 1 {
            if let Some(idx) = candidates
                .iter()
                .position(|(valid, conn)| *valid && conn.is_none())
            {
                return Some(idx);
            }
        }
    }
    None
}

fn resolve_live_gdk_monitor(
    display: &gdk::Display,
    name: &str,
    total_ipc_monitors: usize,
) -> Option<gdk::Monitor> {
    let mons = collect_gdk_monitors(display);
    let connectors: Vec<Option<glib::GString>> = mons.iter().map(|m| m.connector()).collect();
    let candidates: Vec<(bool, Option<&str>)> = mons
        .iter()
        .zip(connectors.iter())
        .map(|(m, c)| (m.is_valid(), c.as_deref()))
        .collect();
    let idx = select_gdk_monitor_index(&candidates, name, total_ipc_monitors)?;
    mons.into_iter().nth(idx)
}

fn gdk_monitor_index(display: &gdk::Display, name: &str, fallback_idx: usize) -> usize {
    let list = display.monitors();
    let mut found = None;
    for i in 0..list.n_items() {
        if let Some(m) = list
            .item(i)
            .and_then(|o| o.downcast::<gdk::Monitor>().ok())
        {
            if m.is_valid() && m.connector().as_deref() == Some(name) {
                found = Some(i as usize);
            }
        }
    }
    found.unwrap_or(fallback_idx)
}

fn appearance_state_path(filename: &str) -> Option<PathBuf> {
    let state_home = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state_home.join(ringo_common::state::APPEARANCE_STATE_DIR).join(filename))
}

fn matugen_mtime() -> Option<SystemTime> {
    let p = appearance_state_path(ringo_common::state::MATUGEN_PALETTE_FILE)?;
    std::fs::metadata(p).ok()?.modified().ok()
}

fn accent_state_mtime() -> Option<SystemTime> {
    let p = appearance_state_path(ringo_common::state::ACCENT_FILE)?;
    std::fs::metadata(p).ok()?.modified().ok()
}

/// Spawns a single low-overhead `dconf watch /` reader thread that pings `tx` whenever
/// Liquid Glass, Appearance, Wallpaper, Dock, or Desktop Widget keys change.
fn spawn_dconf_watcher() -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel::<()>();
    let _ = std::thread::Builder::new()
        .name("ringo-dconf-watch".to_string())
        .spawn(move || {
            let parent_pid = unsafe { libc::getpid() };
            let mut cmd = Command::new("dconf");
            cmd.args(["watch", "/"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            // Ensure dconf watch never outlives ringo-shell-ui on crash or SIGTERM/SIGKILL.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::getppid() != parent_pid {
                        libc::_exit(0);
                    }
                    Ok(())
                });
            }
            let Ok(mut child) = cmd.spawn() else {
                return;
            };
            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                return;
            };
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                let relevant = line.starts_with("/org/ringo/shell/extensions/")
                    || line.starts_with("/org/gnome/desktop/interface/")
                    || line.starts_with("/org/gnome/desktop/background/")
                    || line.starts_with("/org/gnome/desktop/a11y/interface/")
                    || line.starts_with("/org/gnome/desktop/input-sources/")
                    || line.starts_with("/org/gnome/desktop/peripherals/")
                    || line.starts_with("/org/gnome/settings-daemon/plugins/power/")
                    || line.starts_with("/org/gnome/shell/favorite-apps");
                if relevant && tx.send(()).is_err() {
                    break;
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        });
    rx
}

fn find_gdk_monitor(name: &str, fallback: &gdk::Monitor) -> gdk::Monitor {
    gdk::Display::default()
        .and_then(|d| resolve_live_gdk_monitor(&d, name, 2))
        .unwrap_or_else(|| fallback.clone())
}

fn resolve_monitor_dims(
    mon: &gdk::Monitor,
    name: &str,
    last_monitors: &[MonitorSnapshot],
) -> (i32, i32) {
    if let Some(snap) = last_monitors.iter().find(|m| m.name == name) {
        return (snap.width.max(1), snap.height.max(1));
    }
    let geo = mon.geometry();
    (geo.width().max(1280), geo.height().max(720))
}

#[allow(clippy::too_many_arguments)]
fn remove_monitor_chrome(
    name: &str,
    ipc: Option<&IpcClient>,
    desktop_mgr: &DesktopManager,
    panels: &Rc<RefCell<HashMap<String, PanelWindow>>>,
    docks: &Rc<RefCell<HashMap<String, DockWindow>>>,
    widgets_map: &Rc<RefCell<HashMap<String, WidgetsWindow>>>,
    notches: &Rc<RefCell<HashMap<String, NotchWindow>>>,
) {
    let old_panel = panels.borrow_mut().remove(name);
    if let Some(p) = old_panel {
        p.window.set_visible(false);
        p.window.destroy();
    }
    let old_dock = docks.borrow_mut().remove(name);
    if let Some(d) = old_dock {
        d.window.set_visible(false);
        d.window.destroy();
    }
    let old_widget = widgets_map.borrow_mut().remove(name);
    if let Some(w) = old_widget {
        if let Some(ipc_live) = ipc {
            app_launcher_widget::clear_monitor_launcher_rects(name, ipc_live);
        }
        desktop_mgr.detach_monitor(name);
        w.window.set_visible(false);
        w.window.destroy();
    }
    let old_notch = notches.borrow_mut().remove(name);
    if let Some(n) = old_notch {
        n.window.set_visible(false);
        n.window.destroy();
    }
}

fn attach_monitor_listeners(
    mon: &gdk::Monitor,
    watched: &Rc<RefCell<Vec<glib::WeakRef<gdk::Monitor>>>>,
    schedule_reconcile: &Rc<dyn Fn()>,
) {
    {
        let mut list = watched.borrow_mut();
        list.retain(|w| w.upgrade().is_some());
        if list.iter().any(|w| w.upgrade().as_ref() == Some(mon)) {
            return;
        }
        list.push(mon.downgrade());
    }
    let cb1 = Rc::clone(schedule_reconcile);
    mon.connect_connector_notify(move |_| cb1());
    let cb2 = Rc::clone(schedule_reconcile);
    mon.connect_invalidate(move |_| cb2());
}

#[allow(clippy::too_many_arguments)]
fn ensure_monitor_chrome(
    app: &gtk::Application,
    mon: &gdk::Monitor,
    name: &str,
    monitor_index: usize,
    is_primary: bool,
    mon_snap: Option<&MonitorSnapshot>,
    settings: &RingoSettingsSnapshot,
    widget_layout: &[WidgetItem],
    world_zones: &[String],
    stock_symbols: &[String],
    glass_cache: &GlassBackdropCache,
    desktop_mgr: &DesktopManager,
    calendar_store: &CalendarStore,
    ipc: &IpcClient,
    panels: &Rc<RefCell<HashMap<String, PanelWindow>>>,
    docks: &Rc<RefCell<HashMap<String, DockWindow>>>,
    widgets_map: &Rc<RefCell<HashMap<String, WidgetsWindow>>>,
    notches: &Rc<RefCell<HashMap<String, NotchWindow>>>,
    notch_config: &Rc<RefCell<ConfigStore>>,
    notch_blur_collapsed: &GlassBackdropCache,
    notch_blur_expanded: &GlassBackdropCache,
    cc_ref: &Rc<RefCell<Option<ControlCenter>>>,
    nc_ref: &Rc<RefCell<Option<NotificationCenter>>>,
    osd_ref: &Rc<RefCell<Option<OsdOverlay>>>,
    dlg_ref: &Rc<RefCell<Option<SystemDialog>>>,
    last_windows: &Rc<RefCell<Vec<WindowSnapshot>>>,
    last_monitors: &Rc<RefCell<Vec<MonitorSnapshot>>>,
    primary_bound: &Rc<RefCell<Option<(String, glib::WeakRef<gdk::Monitor>, i32, i32)>>>,
    on_appearance_slot: &Rc<RefCell<Option<Rc<dyn Fn(AppearanceMode, bool)>>>>,
    on_tiling_mode_slot: &Rc<RefCell<Option<Rc<dyn Fn(bool)>>>>,
) {
    let geo = mon.geometry();
    let mon_w = mon_snap.map(|m| m.width).unwrap_or_else(|| geo.width().max(1280));
    let mon_h = mon_snap.map(|m| m.height).unwrap_or_else(|| geo.height().max(720));

    let stale_widget = widgets_map
        .borrow()
        .get(name)
        .is_some_and(|w| w.window.monitor().as_ref() != Some(mon));
    if stale_widget {
        let old = widgets_map.borrow_mut().remove(name);
        if let Some(w) = old {
            app_launcher_widget::clear_monitor_launcher_rects(name, ipc);
            desktop_mgr.detach_monitor(name);
            w.window.set_visible(false);
            w.window.destroy();
        }
    }
    if !widgets_map.borrow().contains_key(name) {
        let weather_loc = notch_config.borrow().weather_location();
        let w = WidgetsWindow::new(
            app,
            mon,
            name.to_string(),
            monitor_index,
            is_primary,
            mon_snap,
            widget_layout,
            world_zones,
            stock_symbols,
            &weather_loc,
            settings.dock_fixed,
            glass_cache.clone(),
            desktop_mgr.clone(),
            ipc.clone(),
            pixel_widgets::WidgetRenderStyle::from_settings(settings),
        );
        widgets_map.borrow_mut().insert(name.to_string(), w);
    }

    let stale_panel = panels
        .borrow()
        .get(name)
        .is_some_and(|p| !p.is_bound_to(mon));
    if stale_panel {
        let old = panels.borrow_mut().remove(name);
        if let Some(p) = old {
            p.window.set_visible(false);
            p.window.destroy();
        }
    }
    if !panels.borrow().contains_key(name) {
        let cc_t = cc_ref.clone();
        let nc_t_for_cc = nc_ref.clone();
        let notches_t_for_cc = notches.clone();
        let panel_mon_cc = mon.clone();
        let panel_name_cc = name.to_string();
        let last_mons_cc = last_monitors.clone();
        let nc_t = nc_ref.clone();
        let cc_t_for_nc = cc_ref.clone();
        let notches_t_for_nc = notches.clone();
        let panel_mon_nc = mon.clone();
        let panel_name_nc = name.to_string();
        let last_mons_nc = last_monitors.clone();
        let dl_t = dlg_ref.clone();
        let dl_kb = dlg_ref.clone();
        let lw_t = last_windows.clone();
        let panel = PanelWindow::new(
            app,
            mon,
            name.to_string(),
            mon_snap,
            glass_cache.clone(),
            ipc.clone(),
            Rc::new(move || {
                if let Some(cc) = cc_t.borrow().as_ref() {
                    let live_mon = find_gdk_monitor(&panel_name_cc, &panel_mon_cc);
                    let (w, h) = resolve_monitor_dims(&live_mon, &panel_name_cc, &last_mons_cc.borrow());
                    let opening = !matches!(cc.plan_toggle(&panel_name_cc), OverlayToggleAction::Close);
                    if opening {
                        if let Some(nc) = nc_t_for_cc.borrow().as_ref() {
                            nc.hide();
                        }
                        for n in notches_t_for_cc.borrow().values() {
                            n.collapse();
                        }
                    }
                    cc.toggle_on_monitor(&live_mon, &panel_name_cc, w, h);
                }
            }),
            Rc::new(move || {
                if let Some(nc) = nc_t.borrow().as_ref() {
                    let live_mon = find_gdk_monitor(&panel_name_nc, &panel_mon_nc);
                    let (w, h) = resolve_monitor_dims(&live_mon, &panel_name_nc, &last_mons_nc.borrow());
                    let opening = !matches!(nc.plan_toggle(&panel_name_nc), OverlayToggleAction::Close);
                    if opening {
                        if let Some(cc) = cc_t_for_nc.borrow().as_ref() {
                            cc.hide();
                        }
                        for n in notches_t_for_nc.borrow().values() {
                            n.collapse();
                        }
                    }
                    nc.toggle_on_monitor(&live_mon, &panel_name_nc, w, h);
                }
            }),
            Rc::new(move || {
                if let Some(d) = dl_t.borrow().as_ref() {
                    d.show_force_quit(&lw_t.borrow());
                }
            }),
            Rc::new(move || {
                if let Some(d) = dl_kb.borrow().as_ref() {
                    d.show_keybindings(false);
                }
            }),
        );
        let panel_corner_style = style::compute_panel_corner_style(
            settings.appearance,
            &settings.liquid_glass,
            &settings.matugen,
            settings.high_contrast,
        );
        panel.set_corner_style(panel_corner_style);
        {
            let c = notch_config.borrow();
            panel.apply_notch_panel_config(
                c.is_feature_enabled("hidePanel"),
                c.is_feature_enabled("reclaimSpace"),
                c.is_feature_enabled("hideShellDateMenu"),
                c.is_feature_enabled("topScroll"),
                mon_snap,
                false,
            );
        }
        panels.borrow_mut().insert(name.to_string(), panel);
    }

    let stale_dock = docks
        .borrow()
        .get(name)
        .is_some_and(|d| d.window.monitor().as_ref() != Some(mon));
    if stale_dock {
        let old = docks.borrow_mut().remove(name);
        if let Some(d) = old {
            d.window.set_visible(false);
            d.window.destroy();
        }
    }
    if !docks.borrow().contains_key(name) {
        let dock_pill_style = style::compute_dock_pill_style(
            settings.appearance,
            &settings.liquid_glass,
            &settings.accent_hex,
            settings.high_contrast,
        );
        let dock = DockWindow::new(
            app,
            mon,
            name.to_string(),
            mon_snap,
            glass_cache.clone(),
            dock_pill_style,
            settings.favorite_apps.clone(),
            settings.dock_icon_size,
            settings.dock_visible,
            settings.dock_fixed,
            settings.effective_dock_magnify(),
            settings.enable_animations,
            ipc.clone(),
        );
        docks.borrow_mut().insert(name.to_string(), dock);
    }

    let notch_display_monitor = notch_config.borrow().display_monitor();
    let want_notch = notch::should_show_on_monitor(&notch_display_monitor, monitor_index, is_primary);
    let stale_notch = notches
        .borrow()
        .get(name)
        .is_some_and(|n| n.window.monitor().as_ref() != Some(mon));
    if stale_notch {
        let old = notches.borrow_mut().remove(name);
        if let Some(n) = old {
            n.window.set_visible(false);
            n.window.destroy();
        }
    }
    if want_notch && !notches.borrow().contains_key(name) {
        let app_slot = Rc::clone(on_appearance_slot);
        let tm_slot = Rc::clone(on_tiling_mode_slot);
        let n = NotchWindow::new(
            app,
            mon,
            is_primary,
            mon_snap,
            notch_blur_collapsed.clone(),
            notch_blur_expanded.clone(),
            notch_config.clone(),
            settings.high_contrast,
            ipc.clone(),
            calendar_store.clone(),
            NotchControlConfig {
                initial_mode: settings.appearance,
                initial_auto: settings.appearance_auto,
                on_appearance: Rc::new(move |mode, auto| {
                    let cb = app_slot.borrow().clone();
                    if let Some(f) = cb {
                        f(mode, auto);
                    }
                }),
                initial_tiling_mode: settings.tiling.tiling_window_mode,
                on_tiling_mode: Rc::new(move |enabled| {
                    let cb = tm_slot.borrow().clone();
                    if let Some(f) = cb {
                        f(enabled);
                    }
                }),
            },
        );
        notches.borrow_mut().insert(name.to_string(), n);
    } else if !want_notch {
        if let Some(old) = notches.borrow_mut().remove(name) {
            old.window.set_visible(false);
            old.window.destroy();
        }
    }

    if let Some(cc) = cc_ref.borrow().as_ref() {
        if cc.monitor_name().as_deref() == Some(name) {
            cc.set_monitor(mon, name, mon_w, mon_h);
        }
    }
    if let Some(nc) = nc_ref.borrow().as_ref() {
        if nc.monitor_name().as_deref() == Some(name) {
            nc.set_monitor(mon, name, mon_w, mon_h);
        }
    }

    if is_primary {
        if let Some(cc) = cc_ref.borrow().as_ref() {
            if cc.monitor_name().is_none() {
                cc.set_monitor(mon, name, mon_w, mon_h);
            }
        }
        if let Some(nc) = nc_ref.borrow().as_ref() {
            if nc.monitor_name().is_none() {
                nc.set_monitor(mon, name, mon_w, mon_h);
            }
        }
        let same_primary = primary_bound.borrow().as_ref().is_some_and(|(bn, bm, bw, bh)| {
            bn == name && *bw == mon_w && *bh == mon_h && bm.upgrade().as_ref() == Some(mon)
        });
        if !same_primary {
            if let Some(nc) = nc_ref.borrow().as_ref() {
                nc.set_banner_monitor(mon, mon_w, mon_h);
            }
            if let Some(osd) = osd_ref.borrow().as_ref() {
                osd.set_monitor(mon, mon_w, mon_h);
            }
            if let Some(dlg) = dlg_ref.borrow().as_ref() {
                dlg.set_monitor(mon, mon_w, mon_h);
            }
            *primary_bound.borrow_mut() = Some((name.to_string(), mon.downgrade(), mon_w, mon_h));
        }
    }
}

fn assert_zero_cairo_snapshot(label: &str, draw_fn: impl FnOnce(&gtk::Snapshot)) {
    let snap = gtk::Snapshot::new();
    draw_fn(&snap);
    let node = snap
        .to_node()
        .unwrap_or_else(|| panic!("{label}: snapshot produced no GSK RenderNode"));
    let cairo_count = dock::count_cairo_nodes(&node);
    assert_eq!(
        cairo_count, 0,
        "{label}: expected ZERO GskCairoNodes, found {cairo_count}"
    );
}

fn run_gpu_widgets_gtk_smoke_check() {
    let cache = GlassBackdropCache::new_for_smoke_test();
    let mon_dims = Rc::new(Cell::new((1920.0, 1080.0)));
    let pos = Rc::new(Cell::new((64.0, 96.0)));

    // 1. GlassBackdropWidget: Liquid Glass + 16-bit Pixel Art across card variants & drag states.
    for &pixel_art in &[false, true] {
        for kind in ["clock", "weather", "calendar", "ipod"] {
            for &dragging in &[false, true] {
                let rs = Rc::new(Cell::new(pixel_widgets::WidgetRenderStyle {
                    pixel_art,
                    mode: if dragging {
                        AppearanceMode::Light
                    } else {
                        AppearanceMode::Dark
                    },
                    ..pixel_widgets::WidgetRenderStyle::default()
                }));
                let bd = glass::make_widget_glass_backdrop(
                    cache.clone(),
                    Rc::clone(&pos),
                    Rc::clone(&mon_dims),
                    24.0,
                    kind,
                    rs,
                );
                let _holder = if dragging {
                    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
                    b.add_css_class("dragging");
                    b.append(&bd);
                    Some(b)
                } else {
                    None
                };
                assert_zero_cairo_snapshot(
                    &format!("GlassBackdropWidget(pixel={pixel_art}, kind={kind}, drag={dragging})"),
                    |s| bd.snapshot_for_dims(s, 352, 168),
                );
            }
        }
    }

    // 2. GpuGlassBackdrop: fixed, dynamic, and notch bottom-rounded with brightness adjustment.
    let fixed_bd = glass::make_glass_backdrop(cache.clone(), 40.0, 60.0, 1920.0, 1080.0, 24.0);
    assert_zero_cairo_snapshot("GpuGlassBackdrop(fixed)", |s| fixed_bd.snapshot_for_dims(s, 240, 320));

    let dyn_bd = glass::make_dynamic_glass_backdrop(cache.clone(), 20.0, |w, _| {
        (1920.0 - w - 16.0, 40.0, 1920.0, 1080.0)
    });
    assert_zero_cairo_snapshot("GpuGlassBackdrop(dynamic)", |s| dyn_bd.snapshot_for_dims(s, 336, 420));

    let notch_bd = glass::make_notch_glass_backdrop(move |wf, _hf| {
        let (tex, tex_w, tex_h) = cache.gpu_texture()?;
        Some(glass::GlassBackdropPaint {
            tex,
            tex_w,
            tex_h,
            sx: (1920.0 - wf) * 0.5,
            sy: 0.0,
            mw: 1920.0,
            mh: 1080.0,
            top_radius: 0.0,
            bottom_radius: 24.0,
            brightness: 1.15,
        })
    });
    assert_zero_cairo_snapshot("GpuGlassBackdrop(notch)", |s| notch_bd.snapshot_for_dims(s, 520, 280));

    // 3. GpuWidgetGuideOverlay (glass & pixel-art).
    for &pixel_art in &[false, true] {
        let guide = widgets::GpuWidgetGuideOverlay::new_for_smoke_test(pixel_art);
        assert_zero_cairo_snapshot(&format!("GpuWidgetGuideOverlay(pixel={pixel_art})"), |s| {
            guide.snapshot_for_dims(s, 1920, 1080)
        });
    }

    // 4. GpuRubberbandOverlay.
    let rb = desktop::GpuRubberbandOverlay::new();
    rb.set_painter(|| Some((100.0, 120.0, 280.0, 180.0, [0.21, 0.52, 0.89])));
    assert_zero_cairo_snapshot("GpuRubberbandOverlay", |s| rb.snapshot_for_dims(s, 1920, 1080));

    // 5. GpuNotchEqWidget.
    let eq = notch::GpuNotchEqWidget::new(Rc::new(Cell::new(true)), Rc::new(Cell::new(0.8)));
    assert_zero_cairo_snapshot("GpuNotchEqWidget", |s| eq.snapshot_for_dims(s, 14, 12));

    // 6. GpuAnalogClockWidget (glass & pixel-art).
    let glass_clock = pixel_widgets::build_glass_analog_clock_dial();
    assert_zero_cairo_snapshot("GpuAnalogClockWidget(glass)", |s| {
        glass_clock.snapshot_for_dims(s, 94, 94)
    });
    let pixel_clock = pixel_widgets::build_pixel_analog_clock_dial(Rc::new(Cell::new(
        pixel_widgets::WidgetRenderStyle {
            pixel_art: true,
            ..pixel_widgets::WidgetRenderStyle::default()
        },
    )));
    assert_zero_cairo_snapshot("GpuAnalogClockWidget(pixel)", |s| {
        pixel_clock.snapshot_for_dims(s, 92, 92)
    });
}

fn main() {
    ringo_ipc::memory::sanitize_mimalloc_preload_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut desktop_smoke = false;
    for a in &args {
        match a.as_str() {
            "--desktop-smoke-test" => desktop_smoke = true,
            "--help" | "-h" => {
                println!(
                    "ringo-shell-ui {} — GTK4 layer-shell macOS Liquid Glass chrome for ringo-shell\n\n\
                     OPTIONS:\n\
                       --self-check   Validate CSS generation and exit 0\n\
                       --version      Print version and exit\n\
                       --help         Show this help",
                    env!("CARGO_PKG_VERSION")
                );
                return;
            }
            "--version" | "-V" => {
                println!("ringo-shell-ui {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--self-check" => {
                let mut lg = LiquidGlassSettings::uniform(0.79);
                lg.dock_tint = 0.0;
                let mat = MatugenSurfaceTokens::default();
                let light = style::build_css(AppearanceMode::Light, &lg, "#0a84ff", &mat, 0.80, false);
                let dark = style::build_css(AppearanceMode::Dark, &lg, "#0a84ff", &mat, 0.15, false);
                let hc = style::build_css(AppearanceMode::Light, &lg, "#0a84ff", &mat, 0.80, true);
                assert!(light.contains(".ringo-panel") && light.contains(".ringo-dock-shell"));
                assert!(
                    light.contains(".ringo-widget-card.pixel-art")
                        && dark.contains(".ringo-widget-card.pixel-art"),
                    "pixel-art widget CSS rules must be generated in light and dark modes"
                );
                assert!(
                    light.contains(".ringo-ctx-menu") && light.contains(".ringo-desktop-icon"),
                    "desktop context menu and icon CSS must be generated"
                );
                for css in [&light, &dark] {
                    assert!(
                        css.contains(".ringo-widget-launcher")
                            && css.contains(".ringo-launcher-tile")
                            && css.contains(".ringo-launcher-grid.reordering")
                            && css.contains(".ringo-launcher-grid.scrolling")
                            && css.contains(".ringo-launcher-tile.pressed .ringo-launcher-icon-wrap")
                            && css.contains(".ringo-launcher-tile.dragging .ringo-launcher-icon-wrap")
                            && css.contains("ringo-launcher-tap")
                            && css.contains(".ringo-widget-card.pixel-art .ringo-launcher-tile")
                            && css.contains(".ringo-widget-frame.resizing"),
                        "app-launcher CSS rules (liquid glass, pixel-art, iPhone reorder and resize state) must be generated"
                    );
                    assert!(
                        css.contains(".ringo-we-toolbar")
                            && css.contains(".ringo-we-card")
                            && css.contains(".ringo-we-gallery-card")
                            && css.contains(".ringo-we-seg-btn.active:hover"),
                        "widget editor CSS rules must be generated in light and dark modes"
                    );
                    assert!(
                        css.contains("button.ringo-cal-day-btn")
                            && css.contains("button.ringo-cal-event-row")
                            && css.contains("button.ringo-cal-small-strip")
                            && css.contains(".ringo-widget-card.pixel-art button.ringo-cal-event-row"),
                        "calendar schedule CSS rules must be generated in light and dark modes"
                    );
                    assert!(
                        css.contains(".ringo-widget-mgraph")
                            && css.contains(".ringo-mgraph-live-dot")
                            && css.contains("button.ringo-mgraph-source-chip")
                            && css.contains(".ringo-widget-card.pixel-art button.ringo-mgraph-source-chip"),
                        "memory-graph CSS rules (liquid glass and pixel-art) must be generated in light and dark modes"
                    );
                    assert!(
                        css.contains(".ringo-aiq-header")
                            && css.contains(".ringo-aiq-item")
                            && css.contains(".ringo-aiq-pct")
                            && css.contains(".ringo-widget-card.pixel-art .ringo-aiq-item"),
                        "ai-quota CSS rules (liquid glass and pixel-art) must be generated in light and dark modes"
                    );
                    assert!(
                        css.contains(".ringo-widget-screen-time")
                            && css.contains(".ringo-st-live-dot")
                            && css.contains(".ringo-widget-card.pixel-art .ringo-st-total-med"),
                        "screen-time CSS rules (liquid glass and pixel-art) must be generated in light and dark modes"
                    );
                    assert!(
                        css.contains(".ringo-widget-ipod")
                            && css.contains(".ipod-finish-silver")
                            && css.contains(".ringo-ipod-lcd")
                            && css.contains(".ringo-ipod-wheel")
                            && css.contains(".ringo-widget-card.pixel-art.ringo-widget-ipod")
                            && !css.contains(".ringo-ipod-side-btn"),
                        "ipod widget CSS rules (liquid glass and pixel-art, without side buttons) must be generated in light and dark modes"
                    );
                    assert!(
                        css.contains(".ringo-left-bar-apps-scroll")
                            && css.contains(".ringo-left-bar-apps")
                            && css.contains("button.ringo-left-bar-app-btn")
                            && css.contains("button.ringo-left-bar-app-btn.focused")
                            && css.contains("button.ringo-left-bar-app-btn.minimized"),
                        "left-bar open-app CSS rules must be generated in light and dark modes"
                    );
                }
                let unblurred = style::NotchStyleConfig {
                    blur: notchnux_core::config::BlurConfig {
                        enabled: false,
                        ..notchnux_core::config::BlurConfig::default()
                    },
                };
                let light_unblurred = style::build_css_with_notch(
                    AppearanceMode::Light,
                    &lg,
                    "#0a84ff",
                    &mat,
                    0.80,
                    false,
                    &unblurred,
                );
                assert!(
                    light.contains("rgba(18,18,22, 0.550)")
                        && light_unblurred.contains("rgba(13, 13, 16, 0.934)"),
                    "notch must stay obsidian dark and sync with Liquid Glass tint in light mode"
                );
                assert!(
                    light.contains("rgba(166, 158, 162, 0.140)"),
                    "dock_tint=0.0 must yield ultra-clear neutral frosted dock alpha"
                );
                assert!(
                    hc.contains("rgba(166, 158, 162, 1.000)"),
                    "high_contrast must enforce opaque 1.0 surfaces"
                );
                assert!(dark.contains(".ringo-notch-island"));
                println!(
                    "ringo-shell-ui self-check OK (light={} bytes, dark={} bytes)",
                    light.len(),
                    dark.len()
                );
                return;
            }
            _ => {}
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let app = gtk::Application::builder()
        .application_id(if desktop_smoke {
            "org.ringo.ShellUISmoke"
        } else {
            "org.ringo.ShellUI"
        })
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    app.connect_activate(move |app| {
        if !gtk4_layer_shell::is_supported() {
            tracing::warn!("zwlr_layer_shell_v1 not supported on current display");
        }

        if desktop_smoke {
            let mut lg = LiquidGlassSettings::uniform(0.79);
            lg.dock_tint = 0.0;
            let mat = MatugenSurfaceTokens::default();
            let css_errs = Rc::new(RefCell::new(Vec::<String>::new()));
            for (mode, luma) in [(AppearanceMode::Light, 0.8), (AppearanceMode::Dark, 0.15)] {
                let provider = gtk::CssProvider::new();
                let errs = css_errs.clone();
                provider.connect_parsing_error(move |_, section, err| {
                    errs.borrow_mut()
                        .push(format!("{:?}: {}", section.to_str(), err.message()));
                });
                provider.load_from_string(&style::build_css(mode, &lg, "#0a84ff", &mat, luma, false));
            }
            assert!(
                css_errs.borrow().is_empty(),
                "GTK4 CSS parser errors: {:?}",
                css_errs.borrow()
            );

            let glass_cache = GlassBackdropCache::new();
            let smoke_cal_store = CalendarStore::new();
            {
                use chrono::{Duration, Local, TimeZone};
                let today = Local::now().date_naive();
                let day_start = |d: chrono::NaiveDate| {
                    Local
                        .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
                        .earliest()
                        .unwrap()
                };
                let smoke_events = vec![
                    CalendarEvent {
                        id: "smoke-all-day".into(),
                        title: "全社イベント・終日".into(),
                        location: String::new(),
                        start: day_start(today),
                        end: day_start(today + Duration::days(1)),
                        all_day: true,
                        color: Some("#0b8043".into()),
                        calendar_name: "祝日".into(),
                        html_link: None,
                    },
                    CalendarEvent {
                        id: "smoke-mtg".into(),
                        title: "定例設計レビュー（とても長いタイトルの省略表示確認）".into(),
                        location: "会議室A / Google Meet".into(),
                        start: day_start(today) + Duration::hours(14),
                        end: day_start(today) + Duration::hours(15),
                        all_day: false,
                        color: Some("#4285f4".into()),
                        calendar_name: "仕事".into(),
                        html_link: None,
                    },
                    CalendarEvent {
                        id: "smoke-tomorrow".into(),
                        title: "明日の予定".into(),
                        location: "東京オフィス".into(),
                        start: day_start(today + Duration::days(1)) + Duration::hours(10),
                        end: day_start(today + Duration::days(1)) + Duration::hours(11),
                        all_day: false,
                        color: Some("#d50000".into()),
                        calendar_name: "メイン".into(),
                        html_link: None,
                    },
                ];
                smoke_cal_store.apply_snapshot(
                    CalendarSyncState::Synced { account_count: 1 },
                    smoke_events,
                );
            }
            let desktop_mgr = DesktopManager::new(
                app,
                glass_cache.clone(),
                smoke_cal_store.clone(),
                Rc::new(|_, _, _| {}),
            );
            if let Some(display) = gdk::Display::default() {
                let gdk_mons: Vec<gdk::Monitor> = {
                    let list = display.monitors();
                    (0..list.n_items())
                        .filter_map(|i| list.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok()))
                        .collect()
                };
                if let Some(mon) = gdk_mons.first() {
                    let smoke_provider = gtk::CssProvider::new();
                    smoke_provider.load_from_string(&style::build_css(
                        AppearanceMode::Dark,
                        &lg,
                        "#0a84ff",
                        &mat,
                        0.15,
                        false,
                    ));
                    gtk::style_context_add_provider_for_display(
                        &display,
                        &smoke_provider,
                        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
                    );

                    let default_weather = WeatherLocation::default();
                    let smoke_stocks = load_stock_symbols();
                    let mut w = WidgetsWindow::new(
                        app,
                        mon,
                        "DP-2".to_string(),
                        0,
                        true,
                        None,
                        &load_widget_layout(),
                        &load_world_zones(),
                        &smoke_stocks,
                        &default_weather,
                        true,
                        glass_cache.clone(),
                        desktop_mgr.clone(),
                        IpcClient::noop(),
                        pixel_widgets::WidgetRenderStyle::default(),
                    );
                    let smoke_layout = load_widget_layout();
                    let smoke_zones = load_world_zones();
                    let px_style = pixel_widgets::WidgetRenderStyle {
                        pixel_art: true,
                        ..pixel_widgets::WidgetRenderStyle::default()
                    };
                    w.populate(
                        1920,
                        1080,
                        true,
                        &smoke_layout,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        px_style,
                    );
                    let launcher_large = vec![WidgetItem {
                        id: "smoke-app-launcher".to_string(),
                        kind: "app-launcher".to_string(),
                        size: "large".to_string(),
                        monitor: 0,
                        x: 0.0,
                        y: 0.0,
                        width: None,
                        height: None,
                    }];
                    let launcher_tiny = vec![WidgetItem {
                        id: "smoke-app-launcher".to_string(),
                        kind: "app-launcher".to_string(),
                        size: "custom".to_string(),
                        monitor: 0,
                        x: 0.0,
                        y: 0.0,
                        width: Some(104.0),
                        height: Some(104.0),
                    }];
                    let launcher_vbar = vec![WidgetItem {
                        id: "smoke-app-launcher".to_string(),
                        kind: "app-launcher".to_string(),
                        size: "custom".to_string(),
                        monitor: 0,
                        x: 0.0,
                        y: 0.0,
                        width: Some(104.0),
                        height: Some(480.0),
                    }];
                    let launcher_hbar = vec![WidgetItem {
                        id: "smoke-app-launcher".to_string(),
                        kind: "app-launcher".to_string(),
                        size: "custom".to_string(),
                        monitor: 0,
                        x: 0.0,
                        y: 0.0,
                        width: Some(640.0),
                        height: Some(112.0),
                    }];
                    let launcher_full = vec![WidgetItem {
                        id: "smoke-app-launcher".to_string(),
                        kind: "app-launcher".to_string(),
                        size: "full".to_string(),
                        monitor: 0,
                        x: 0.0,
                        y: 0.0,
                        width: None,
                        height: None,
                    }];
                    w.populate(
                        1920,
                        1080,
                        true,
                        &launcher_large,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        pixel_widgets::WidgetRenderStyle::default(),
                    );
                    while glib::MainContext::default().iteration(false) {}
                    for (label, lay, target_w, target_h) in [
                        ("tiny", &launcher_tiny, 104, 104),
                        ("vbar", &launcher_vbar, 104, 480),
                        ("hbar", &launcher_hbar, 640, 112),
                    ] {
                        w.populate(
                            1920,
                            1080,
                            true,
                            lay,
                            &smoke_zones,
                            &smoke_stocks,
                            &default_weather,
                            glass_cache.clone(),
                            pixel_widgets::WidgetRenderStyle::default(),
                        );
                        while glib::MainContext::default().iteration(false) {}
                        w.flush_animations_for_test();
                        let (min_w, min_h) = w
                            .card_min_size_for_test("smoke-app-launcher")
                            .expect("smoke-app-launcher card must exist");
                        assert!(
                            min_w <= target_w + 2 && min_h <= target_h + 2,
                            "app-launcher {label} min size ({min_w}x{min_h}) exceeded target ({target_w}x{target_h})"
                        );
                    }
                    w.populate(
                        1920,
                        1080,
                        true,
                        &launcher_full,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        pixel_widgets::WidgetRenderStyle::default(),
                    );
                    w.flush_animations_for_test();
                    let launcher_small_no_anim = vec![WidgetItem {
                        id: "smoke-app-launcher".to_string(),
                        kind: "app-launcher".to_string(),
                        size: "small".to_string(),
                        monitor: 0,
                        x: 0.0,
                        y: 0.0,
                        width: None,
                        height: None,
                    }];
                    let no_anim_style = pixel_widgets::WidgetRenderStyle {
                        enable_animations: false,
                        ..pixel_widgets::WidgetRenderStyle::default()
                    };
                    w.populate(
                        1920,
                        1080,
                        true,
                        &launcher_small_no_anim,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        no_anim_style,
                    );
                    assert!(
                        !w.has_active_animations_for_test(),
                        "enable_animations=false must snap immediately without pending tick"
                    );
                    let (small_min_w, small_min_h) = w
                        .card_min_size_for_test("smoke-app-launcher")
                        .expect("smoke-app-launcher small card must exist");
                    assert!(
                        small_min_w <= 170 && small_min_h <= 170,
                        "app-launcher small min size ({small_min_w}x{small_min_h}) exceeded 170x170"
                    );
                    w.populate(
                        1920,
                        1080,
                        true,
                        &launcher_full,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        px_style,
                    );
                    while glib::MainContext::default().iteration(false) {}
                    w.populate(
                        1920,
                        1080,
                        true,
                        &smoke_layout,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        pixel_widgets::WidgetRenderStyle::default(),
                    );
                    for (sz, max_w, max_h) in [
                        ("small", 170, 170),
                        ("medium", 354, 170),
                        ("large", 354, 354),
                    ] {
                        for use_pixel in [false, true] {
                            let cal_only = vec![WidgetItem {
                                id: "smoke-calendar".to_string(),
                                kind: "calendar".to_string(),
                                size: sz.to_string(),
                                monitor: 0,
                                x: 0.0,
                                y: 0.0,
                                width: None,
                                height: None,
                            }];
                            let st = pixel_widgets::WidgetRenderStyle {
                                pixel_art: use_pixel,
                                ..pixel_widgets::WidgetRenderStyle::default()
                            };
                            w.populate(
                                1920,
                                1080,
                                true,
                                &cal_only,
                                &smoke_zones,
                                &smoke_stocks,
                                &default_weather,
                                glass_cache.clone(),
                                st,
                            );
                            while glib::MainContext::default().iteration(false) {}
                            let (cmin_w, cmin_h) = w
                                .card_min_size_for_test("smoke-calendar")
                                .expect("smoke-calendar card must exist");
                            assert!(
                                cmin_w <= max_w && cmin_h <= max_h,
                                "calendar {sz} (pixel={use_pixel}) min size ({cmin_w}x{cmin_h}) exceeded target ({max_w}x{max_h})"
                            );
                        }
                    }
                    {
                        use chrono::{Duration as ChronoDur, Local as ChronoLocal, Utc as ChronoUtc};
                        let now_utc = ChronoUtc::now();
                        let now_local = ChronoLocal::now();
                        let mut entries = HashMap::new();
                        entries.insert(
                            "antigravity-gemini".to_string(),
                            ai_quota::AgentQuotaInfo {
                                id: "antigravity-gemini".to_string(),
                                status: ai_quota::AgentQuotaStatus::Active {
                                    primary: ai_quota::QuotaBucket {
                                        label: "5時間枠".to_string(),
                                        short_tag: "5h".to_string(),
                                        remaining_pct: 94.0,
                                        reset_at: Some(now_utc + ChronoDur::minutes(127)),
                                    },
                                    secondary: Some(ai_quota::QuotaBucket {
                                        label: "週間枠".to_string(),
                                        short_tag: "週".to_string(),
                                        remaining_pct: 97.0,
                                        reset_at: Some(now_utc + ChronoDur::minutes(132)),
                                    }),
                                    plan: None,
                                    credits_note: None,
                                    detail_note: Some("Gemini Neon / Carbon".to_string()),
                                    is_estimate: false,
                                    stale: false,
                                },
                                fetched_at: now_local,
                            },
                        );
                        entries.insert(
                            "codex".to_string(),
                            ai_quota::AgentQuotaInfo {
                                id: "codex".to_string(),
                                status: ai_quota::AgentQuotaStatus::Active {
                                    primary: ai_quota::QuotaBucket {
                                        label: "5時間".to_string(),
                                        short_tag: "5h".to_string(),
                                        remaining_pct: 42.0,
                                        reset_at: Some(now_utc + ChronoDur::minutes(95)),
                                    },
                                    secondary: Some(ai_quota::QuotaBucket {
                                        label: "週間".to_string(),
                                        short_tag: "週".to_string(),
                                        remaining_pct: 80.0,
                                        reset_at: Some(now_utc + ChronoDur::hours(48)),
                                    }),
                                    plan: Some("Plus".to_string()),
                                    credits_note: None,
                                    detail_note: None,
                                    is_estimate: false,
                                    stale: false,
                                },
                                fetched_at: now_local,
                            },
                        );
                        entries.insert(
                            "claude-code".to_string(),
                            ai_quota::AgentQuotaInfo {
                                id: "claude-code".to_string(),
                                status: ai_quota::AgentQuotaStatus::NotLoggedIn {
                                    hint: "claude auth login".to_string(),
                                },
                                fetched_at: now_local,
                            },
                        );
                        entries.insert(
                            "antigravity-3p".to_string(),
                            ai_quota::AgentQuotaInfo {
                                id: "antigravity-3p".to_string(),
                                status: ai_quota::AgentQuotaStatus::Active {
                                    primary: ai_quota::QuotaBucket {
                                        label: "5時間枠".to_string(),
                                        short_tag: "5h".to_string(),
                                        remaining_pct: 100.0,
                                        reset_at: None,
                                    },
                                    secondary: Some(ai_quota::QuotaBucket {
                                        label: "週間枠".to_string(),
                                        short_tag: "週".to_string(),
                                        remaining_pct: 100.0,
                                        reset_at: None,
                                    }),
                                    plan: None,
                                    credits_note: None,
                                    detail_note: None,
                                    is_estimate: false,
                                    stale: false,
                                },
                                fetched_at: now_local,
                            },
                        );
                        entries.insert(
                            "opencode".to_string(),
                            ai_quota::AgentQuotaInfo {
                                id: "opencode".to_string(),
                                status: ai_quota::AgentQuotaStatus::Unlimited {
                                    label: "ローカル ∞".to_string(),
                                    detail: "Strata 待機中 · ローカル推論".to_string(),
                                    active: false,
                                },
                                fetched_at: now_local,
                            },
                        );
                        ai_quota::seed_snapshot_for_test(ai_quota::AiQuotaSnapshot {
                            revision: 1,
                            selected_agents: vec![
                                "antigravity-gemini".into(),
                                "codex".into(),
                                "claude-code".into(),
                                "antigravity-3p".into(),
                                "opencode".into(),
                            ],
                            entries,
                            last_updated: Some(now_local),
                            fetching: false,
                            any_error: false,
                        });
                        for (sz, max_w, max_h) in [
                            ("small", 170, 170),
                            ("medium", 354, 170),
                            ("large", 354, 354),
                        ] {
                            for use_pixel in [false, true] {
                                let aiq_only = vec![WidgetItem {
                                    id: "smoke-ai-quota".to_string(),
                                    kind: "ai-quota".to_string(),
                                    size: sz.to_string(),
                                    monitor: 0,
                                    x: 0.0,
                                    y: 0.0,
                                    width: None,
                                    height: None,
                                }];
                                let st = pixel_widgets::WidgetRenderStyle {
                                    pixel_art: use_pixel,
                                    ..pixel_widgets::WidgetRenderStyle::default()
                                };
                                w.populate(
                                    1920,
                                    1080,
                                    true,
                                    &aiq_only,
                                    &smoke_zones,
                                    &smoke_stocks,
                                    &default_weather,
                                    glass_cache.clone(),
                                    st,
                                );
                                while glib::MainContext::default().iteration(false) {}
                                let (amin_w, amin_h) = w
                                    .card_min_size_for_test("smoke-ai-quota")
                                    .expect("smoke-ai-quota card must exist");
                                assert!(
                                    amin_w <= max_w && amin_h <= max_h,
                                    "ai-quota {sz} (pixel={use_pixel}) min size ({amin_w}x{amin_h}) exceeded target ({max_w}x{max_h})"
                                );
                            }
                        }
                    }
                    smoke_cal_store.apply_snapshot(CalendarSyncState::NoGoogleAccount, Vec::new());
                    while glib::MainContext::default().iteration(false) {}

                    // Verify memory-graph widget renders cleanly at small, medium, large, custom & full
                    // in both Liquid Glass and 16-bit Pixel Art modes without inflating min size.
                    for (label, sz, custom_dims, max_w, max_h) in [
                        ("small", "small", None, 170, 170),
                        ("medium", "medium", None, 354, 170),
                        ("large", "large", None, 354, 354),
                        ("custom", "custom", Some((520.0, 320.0)), 522, 322),
                        ("full", "full", None, 1920, 1080),
                    ] {
                        for use_pixel in [false, true] {
                            let mgraph_only = vec![WidgetItem {
                                id: "smoke-memory-graph".to_string(),
                                kind: "memory-graph".to_string(),
                                size: sz.to_string(),
                                monitor: 0,
                                x: 0.0,
                                y: 0.0,
                                width: custom_dims.map(|d| d.0),
                                height: custom_dims.map(|d| d.1),
                            }];
                            let st = pixel_widgets::WidgetRenderStyle {
                                pixel_art: use_pixel,
                                ..pixel_widgets::WidgetRenderStyle::default()
                            };
                            w.populate(
                                1920,
                                1080,
                                true,
                                &mgraph_only,
                                &smoke_zones,
                                &smoke_stocks,
                                &default_weather,
                                glass_cache.clone(),
                                st,
                            );
                            while glib::MainContext::default().iteration(false) {}
                            w.flush_animations_for_test();
                            let (mmin_w, mmin_h) = w
                                .card_min_size_for_test("smoke-memory-graph")
                                .expect("smoke-memory-graph card must exist");
                            assert!(
                                mmin_w <= max_w && mmin_h <= max_h,
                                "memory-graph {label} (pixel={use_pixel}) min size ({mmin_w}x{mmin_h}) exceeded target ({max_w}x{max_h})"
                            );
                        }
                    }
                    let mgraph_small_no_anim = vec![WidgetItem {
                        id: "smoke-memory-graph".to_string(),
                        kind: "memory-graph".to_string(),
                        size: "small".to_string(),
                        monitor: 0,
                        x: 0.0,
                        y: 0.0,
                        width: None,
                        height: None,
                    }];
                    w.populate(
                        1920,
                        1080,
                        true,
                        &mgraph_small_no_anim,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        no_anim_style,
                    );
                    assert!(
                        !w.has_active_animations_for_test(),
                        "memory-graph with enable_animations=false must snap immediately without pending tick"
                    );
                    assert!(
                        w.trigger_mgraph_selection_clear_smoke_test("smoke-memory-graph"),
                        "memory-graph selection clear under update_state must not panic on RefCell"
                    );
                    {
                        let track = ipod_music_widget::IpodTrackEntry {
                            path: "ytsearch1:smoke".to_string(),
                            path_raw: "ytsearch1:smoke".to_string(),
                            title: "深夜のシティポップ".to_string(),
                            artist: "Ringo Records".to_string(),
                            album: "Night Cruise EP".to_string(),
                            duration: 215,
                            live: false,
                            art_url: String::new(),
                            raw_json: serde_json::Value::Null,
                        };
                        ipod_music_widget::set_test_snapshot_for_test(Some(
                            ipod_music_widget::IpodHubSnapshot {
                                revision: 1,
                                status: ipod_music_widget::IpodPlaybackStatus {
                                    connected: true,
                                    state: "playing".to_string(),
                                    position: 64.0,
                                    duration: 215.0,
                                    index: 0,
                                    total: 12,
                                    source_provider: "local".to_string(),
                                    source_id: "smoke-pl".to_string(),
                                    source_name: "ドライブミックス".to_string(),
                                    track: Some(track.clone()),
                                    seekable: true,
                                    ..Default::default()
                                },
                                playlists: vec![ipod_music_widget::IpodPlaylistEntry {
                                    provider: "local".to_string(),
                                    id: "smoke-pl".to_string(),
                                    name: "ドライブミックス".to_string(),
                                    source_label: "マイプレイリスト".to_string(),
                                    owner: String::new(),
                                    track_count: 12,
                                    cover_url: String::new(),
                                    is_local_import: false,
                                    auto_sync: false,
                                }],
                                queue_tracks: vec![track],
                                queue_index: 0,
                                ..Default::default()
                            },
                        ));
                        for (sz, max_w, max_h) in [
                            ("small", 170, 170),
                            ("medium", 354, 170),
                            ("large", 354, 354),
                        ] {
                            for use_pixel in [false, true] {
                                let ipod_only = vec![WidgetItem {
                                    id: "smoke-ipod".to_string(),
                                    kind: "ipod".to_string(),
                                    size: sz.to_string(),
                                    monitor: 0,
                                    x: 0.0,
                                    y: 0.0,
                                    width: None,
                                    height: None,
                                }];
                                let st = pixel_widgets::WidgetRenderStyle {
                                    pixel_art: use_pixel,
                                    ..pixel_widgets::WidgetRenderStyle::default()
                                };
                                w.populate(
                                    1920,
                                    1080,
                                    true,
                                    &ipod_only,
                                    &smoke_zones,
                                    &smoke_stocks,
                                    &default_weather,
                                    glass_cache.clone(),
                                    st,
                                );
                                while glib::MainContext::default().iteration(false) {}
                                let (imin_w, imin_h) = w
                                    .card_min_size_for_test("smoke-ipod")
                                    .expect("smoke-ipod card must exist");
                                assert!(
                                    imin_w <= max_w && imin_h <= max_h,
                                    "ipod {sz} (pixel={use_pixel}) min size ({imin_w}x{imin_h}) exceeded target ({max_w}x{max_h})"
                                );
                            }
                        }
                        ipod_music_widget::set_test_snapshot_for_test(None);
                    }
                    // Verify screen-time widget renders cleanly at small, medium, and large in both
                    // Liquid Glass and 16-bit Pixel Art modes without inflating min size.
                    {
                        use chrono::{Datelike, Local, Timelike};
                        use ringo_common::screen_time::{
                            date_key_from_ymd, ActiveSessionInfo, ScreenTimeStore,
                        };
                        let now = Local::now();
                        let today_key = date_key_from_ymd(now.year(), now.month(), now.day());
                        let hour = now.hour() as usize;
                        let now_unix = now.timestamp();
                        let mut sample_store = ScreenTimeStore::default();
                        sample_store.record_seconds(
                            &today_key,
                            hour,
                            "org.mozilla.firefox.desktop",
                            "Firefox",
                            Some("firefox"),
                            4200,
                            true,
                            now_unix,
                        );
                        sample_store.record_seconds(
                            &today_key,
                            hour.saturating_sub(1),
                            "org.ringo.Terminal.desktop",
                            "Ringo Terminal",
                            Some("utilities-terminal"),
                            2100,
                            true,
                            now_unix,
                        );
                        sample_store.record_seconds(
                            &today_key,
                            hour.saturating_sub(2),
                            "code.desktop",
                            "VS Code",
                            Some("code"),
                            1200,
                            true,
                            now_unix,
                        );
                        sample_store.active = Some(ActiveSessionInfo {
                            app_id: "org.mozilla.firefox.desktop".into(),
                            display_name: "Firefox".into(),
                            icon: Some("firefox".into()),
                            session_secs: 95,
                            updated_at_unix: now_unix,
                        });
                        screen_time::set_test_snapshot_for_smoke(sample_store);

                        for (sz, max_w, max_h) in [
                            ("small", 170, 170),
                            ("medium", 354, 170),
                            ("large", 354, 354),
                        ] {
                            for use_pixel in [false, true] {
                                let st_only = vec![WidgetItem {
                                    id: "smoke-screen-time".to_string(),
                                    kind: "screen-time".to_string(),
                                    size: sz.to_string(),
                                    monitor: 0,
                                    x: 0.0,
                                    y: 0.0,
                                    width: None,
                                    height: None,
                                }];
                                let st = pixel_widgets::WidgetRenderStyle {
                                    pixel_art: use_pixel,
                                    ..pixel_widgets::WidgetRenderStyle::default()
                                };
                                w.populate(
                                    1920,
                                    1080,
                                    true,
                                    &st_only,
                                    &smoke_zones,
                                    &smoke_stocks,
                                    &default_weather,
                                    glass_cache.clone(),
                                    st,
                                );
                                while glib::MainContext::default().iteration(false) {}
                                let (st_w, st_h) = w
                                    .card_min_size_for_test("smoke-screen-time")
                                    .expect("smoke-screen-time card must exist");
                                assert!(
                                    st_w <= max_w && st_h <= max_h,
                                    "screen-time {sz} (pixel={use_pixel}) min size ({st_w}x{st_h}) exceeded target ({max_w}x{max_h})"
                                );
                            }
                        }
                    }
                    w.populate(
                        1920,
                        1080,
                        true,
                        &smoke_layout,
                        &smoke_zones,
                        &smoke_stocks,
                        &default_weather,
                        glass_cache.clone(),
                        pixel_widgets::WidgetRenderStyle::default(),
                    );
                    while glib::MainContext::default().iteration(false) {}
                    // Regression check: triggering a full rebuild when drag_state is populated
                    // (e.g., mid-drag layout reload or monitor change) must clear drag_state &
                    // detach cards without any RefCell panic.
                    assert!(
                        w.simulate_full_rebuild_clearing_active_drag_for_test(
                            &smoke_layout,
                            &smoke_zones,
                            &smoke_stocks,
                            &default_weather,
                            glass_cache.clone(),
                        ),
                        "full rebuild clearing active drag_state must succeed without panic"
                    );
                    while glib::MainContext::default().iteration(false) {}
                    desktop_mgr.run_gtk_smoke_check(mon);

                    // Verify second display receives synchronized widgets and desktop icons identically.
                    {
                        let w2_mon = gdk_mons.get(1).unwrap_or(mon);
                        let w2 = WidgetsWindow::new(
                            app,
                            w2_mon,
                            "HDMI-SMOKE".to_string(),
                            1,
                            false,
                            None,
                            &smoke_layout,
                            &smoke_zones,
                            &smoke_stocks,
                            &default_weather,
                            true,
                            glass_cache.clone(),
                            desktop_mgr.clone(),
                            IpcClient::noop(),
                            pixel_widgets::WidgetRenderStyle::default(),
                        );
                        let ids1 = w.card_ids_for_test();
                        let ids2 = w2.card_ids_for_test();
                        assert!(!ids1.is_empty(), "smoke layout must populate widgets");
                        assert_eq!(ids1, ids2, "all displays must synchronize identical widget cards");
                        let icons1 = desktop_mgr
                            .host_icon_ids_for_test("DP-2")
                            .expect("primary host registered");
                        let icons2 = desktop_mgr
                            .host_icon_ids_for_test("HDMI-SMOKE")
                            .expect("secondary host registered");
                        assert_eq!(
                            icons1, icons2,
                            "all displays must synchronize identical desktop icons"
                        );
                        desktop_mgr.detach_monitor("HDMI-SMOKE");
                        w2.window.set_visible(false);
                        w2.window.destroy();
                    }

                    // Verify Menu Bar measures 32px tall, Left Workspace Bar measures 32px wide,
                    // and top menu bar never hosts system tray widgets even when SNI items exist.
                    let smoke_tray_items = vec![
                        tray::TrayItem {
                            service: "org.kde.StatusNotifierItem-9001-1/StatusNotifierItem".to_string(),
                            bus_name: "org.kde.StatusNotifierItem-9001-1".to_string(),
                            unique_name: ":1.9001".to_string(),
                            object_path: "/StatusNotifierItem".to_string(),
                            interface_name: "org.kde.StatusNotifierItem".to_string(),
                            id: "smoke-alpha".to_string(),
                            icon_name: "application-x-executable-symbolic".to_string(),
                            icon_theme_path: String::new(),
                            icon_pixmap: None,
                            attention_icon_name: String::new(),
                            attention_icon_pixmap: None,
                            status: "Active".to_string(),
                            title: "Smoke Alpha".to_string(),
                            tooltip_title: "Smoke Alpha".to_string(),
                            menu_path: None,
                            item_is_menu: false,
                        },
                        tray::TrayItem {
                            service: "org.kde.StatusNotifierItem-9002-1/StatusNotifierItem".to_string(),
                            bus_name: "org.kde.StatusNotifierItem-9002-1".to_string(),
                            unique_name: ":1.9002".to_string(),
                            object_path: "/StatusNotifierItem".to_string(),
                            interface_name: "org.kde.StatusNotifierItem".to_string(),
                            id: "smoke-beta".to_string(),
                            icon_name: "dialog-information-symbolic".to_string(),
                            icon_theme_path: String::new(),
                            icon_pixmap: None,
                            attention_icon_name: "dialog-warning-symbolic".to_string(),
                            attention_icon_pixmap: None,
                            status: "NeedsAttention".to_string(),
                            title: "Smoke Beta".to_string(),
                            tooltip_title: "Smoke Beta".to_string(),
                            menu_path: None,
                            item_is_menu: false,
                        },
                        tray::TrayItem {
                            service: "org.kde.StatusNotifierItem-9003-1/StatusNotifierItem".to_string(),
                            bus_name: "org.kde.StatusNotifierItem-9003-1".to_string(),
                            unique_name: ":1.9003".to_string(),
                            object_path: "/StatusNotifierItem".to_string(),
                            interface_name: "org.kde.StatusNotifierItem".to_string(),
                            id: "smoke-passive".to_string(),
                            icon_name: "dialog-information-symbolic".to_string(),
                            icon_theme_path: String::new(),
                            icon_pixmap: None,
                            attention_icon_name: String::new(),
                            attention_icon_pixmap: None,
                            status: "Passive".to_string(),
                            title: "Smoke Passive".to_string(),
                            tooltip_title: "Smoke Passive".to_string(),
                            menu_path: None,
                            item_is_menu: false,
                        },
                    ];
                    tray::set_items_for_smoke_test(smoke_tray_items);

                    let noop_ipc = IpcClient::noop();
                    let (panel_ipc, panel_rx) = IpcClient::capturing();
                    let panel = PanelWindow::new(
                        app,
                        mon,
                        "DP-2".to_string(),
                        None,
                        glass_cache.clone(),
                        panel_ipc,
                        Rc::new(|| {}),
                        Rc::new(|| {}),
                        Rc::new(|| {}),
                        Rc::new(|| {}),
                    );
                    assert!(
                        !panel.has_tray_widget_for_test(),
                        "Top menu bar must never host system tray widgets"
                    );
                    let (_pmin, pnat) = panel.window.preferred_size();
                    assert_eq!(
                        pnat.height(),
                        panel::PANEL_HEIGHT,
                        "PanelWindow natural height must stay {}px, got {}px",
                        panel::PANEL_HEIGHT,
                        pnat.height()
                    );
                    let left_w = panel.left_bar_preferred_width_for_test();
                    assert_eq!(
                        left_w,
                        panel::LEFT_BAR_WIDTH,
                        "Left workspace bar natural width must match menu bar ({}px), got {}px",
                        panel::LEFT_BAR_WIDTH,
                        left_w
                    );
                    assert!(
                        panel.panel_has_left_bar_class_for_test(),
                        "Top menu bar should start joined with .has-left-bar"
                    );
                    assert!(
                        panel.corner_fillet_visible_for_test(),
                        "Inner squircle corner fillet should be visible initially"
                    );
                    assert_eq!(
                        panel.corner_fillet_size_for_test(),
                        (panel::INNER_CORNER_RADIUS + 1, panel::INNER_CORNER_RADIUS + 1),
                        "Inner squircle corner fillet must measure 21x21"
                    );
                    panel.apply_notch_panel_config(false, false, false, false, None, true);
                    assert!(
                        panel.panel_has_left_bar_class_for_test(),
                        "Top menu bar should keep .has-left-bar during Overview"
                    );
                    assert!(
                        panel.corner_fillet_visible_for_test(),
                        "Inner squircle corner fillet should remain visible during Overview"
                    );
                    panel.apply_notch_panel_config(true, false, false, false, None, false);
                    assert!(
                        !panel.corner_fillet_visible_for_test(),
                        "Inner squircle corner fillet should hide when top bar is hidden"
                    );
                    panel.apply_notch_panel_config(false, false, false, false, None, false);
                    assert!(
                        panel.panel_has_left_bar_class_for_test(),
                        "Top menu bar should restore .has-left-bar after Overview"
                    );
                    assert!(
                        panel.corner_fillet_visible_for_test(),
                        "Inner squircle corner fillet should restore when bars are visible"
                    );
                    assert_eq!(
                        panel.left_bar_row_count_for_test(),
                        2,
                        "Startup workspace rows should render 2 row pills in the left bar"
                    );
                    assert!(panel.click_left_bar_row_for_test(1));
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::SwitchWorkspaceRow(1)),
                        "Clicking left bar row 2 pill should emit SwitchWorkspaceRow(1)"
                    );
                    panel.update_workspace_rows(3, 2);
                    assert_eq!(panel.left_bar_row_count_for_test(), 3);
                    assert_eq!(
                        panel.top_bar_space_count_for_test(),
                        1,
                        "Startup top bar should render 1 horizontal space dot"
                    );
                    assert_eq!(
                        panel.top_bar_active_space_for_test(),
                        Some(0),
                        "Startup top bar active space dot should be index 0"
                    );
                    let row2_spaces = vec![
                        panel::TopBarSpaceItem {
                            target_workspace: 2,
                            col: 0,
                            name: "Desktop 2-1".to_string(),
                            is_fullscreen: false,
                        },
                        panel::TopBarSpaceItem {
                            target_workspace: 3,
                            col: 1,
                            name: "Desktop 2-2".to_string(),
                            is_fullscreen: false,
                        },
                        panel::TopBarSpaceItem {
                            target_workspace: 4,
                            col: 2,
                            name: "Desktop 2-3".to_string(),
                            is_fullscreen: false,
                        },
                    ];
                    panel.update_workspace_cols(&row2_spaces, 1);
                    assert_eq!(panel.top_bar_space_count_for_test(), 3);
                    assert_eq!(panel.top_bar_active_space_for_test(), Some(1));
                    assert!(panel.click_top_bar_space_for_test(2));
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::SwitchWorkspace(4)),
                        "Clicking top bar dot 3 should emit SwitchWorkspace(4)"
                    );
                    let (_pmin3, pnat3) = panel.window.preferred_size();
                    assert_eq!(
                        pnat3.height(),
                        panel::PANEL_HEIGHT,
                        "PanelWindow natural height with 3 top-bar dots must stay {}px, got {}px",
                        panel::PANEL_HEIGHT,
                        pnat3.height()
                    );

                    assert_eq!(panel.left_bar_app_count_for_test(), 0);
                    assert!(!panel.left_bar_apps_visible_for_test());
                    let make_smoke_win = |id: u64,
                                          app_id: &str,
                                          title: &str,
                                          workspace: usize,
                                          focused: bool,
                                          minimized: bool| {
                        WindowSnapshot {
                            id,
                            app_id: app_id.to_string(),
                            title: title.to_string(),
                            wm_class: app_id.to_string(),
                            wm_class_instance: app_id.to_string(),
                            pid: Some(2000 + id as u32),
                            workspace,
                            monitor: "DP-2".to_string(),
                            rect: ringo_ipc::RectI32::new(40, 40, 900, 640),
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
                    };
                    let smoke_windows = vec![
                        make_smoke_win(1, "org.ringo.ShellUI", "Widgets", 0, false, false),
                        make_smoke_win(2, "org.ringo.FilesRs", "Files 1", 0, true, false),
                        make_smoke_win(3, "org.ringo.FilesRs", "Files 2", 0, false, false),
                        make_smoke_win(4, "org.ringo.Terminal", "Terminal", 1, false, false),
                        make_smoke_win(5, "org.ringo.Calculator", "Calc", 0, false, true),
                    ];
                    panel.update_open_apps(&smoke_windows, &[]);
                    assert!(panel.left_bar_apps_visible_for_test());
                    assert_eq!(panel.left_bar_app_count_for_test(), 4);
                    assert_eq!(panel.left_bar_focused_app_for_test(), Some(0));
                    assert_eq!(
                        panel.left_bar_preferred_width_for_test(),
                        panel::LEFT_BAR_WIDTH
                    );

                    assert!(panel.click_left_bar_app_for_test(0));
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::FocusWindow(2)),
                        "Clicking 1st FilesRs icon in left bar must emit FocusWindow(2)"
                    );
                    assert!(panel.click_left_bar_app_for_test(1));
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::FocusWindow(3)),
                        "Clicking 2nd FilesRs icon in left bar must emit FocusWindow(3)"
                    );
                    assert!(panel.click_left_bar_app_for_test(2));
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::FocusWindow(4)),
                        "Clicking Terminal icon in left bar must emit FocusWindow(4)"
                    );
                    assert!(panel.click_left_bar_app_for_test(3));
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::FocusWindow(5)),
                        "Clicking minimized Calculator icon must emit FocusWindow(5)"
                    );

                    panel.apply_notch_panel_config(false, false, false, false, None, true);
                    assert!(panel.click_left_bar_app_for_test(2));
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::SetOverviewMode(
                            ringo_ipc::OverviewMode::Closed
                        )),
                        "Clicking left-bar app during Overview must close Overview first"
                    );
                    assert_eq!(
                        panel_rx.try_recv().ok(),
                        Some(ringo_ipc::CompositorCommand::FocusWindow(4)),
                        "Clicking left-bar app during Overview must also emit FocusWindow(4)"
                    );
                    panel.apply_notch_panel_config(false, false, false, false, None, false);

                    let many_windows: Vec<WindowSnapshot> = (1..=30)
                        .map(|i| {
                            make_smoke_win(
                                100 + i,
                                &format!("smoke-app-{i}"),
                                &format!("Smoke App {i}"),
                                0,
                                i == 1,
                                false,
                            )
                        })
                        .collect();
                    panel.update_open_apps(&many_windows, &[]);
                    assert_eq!(panel.left_bar_app_count_for_test(), 30);
                    assert_eq!(
                        panel.left_bar_preferred_width_for_test(),
                        panel::LEFT_BAR_WIDTH
                    );
                    let lb_min_h = panel.left_bar_min_height_for_test();
                    assert!(
                        lb_min_h <= 200,
                        "30 open apps in left-bar ScrolledWindow must keep minimum height <= 200px, got {lb_min_h}px"
                    );

                    panel.update_open_apps(&[], &[]);
                    assert_eq!(panel.left_bar_app_count_for_test(), 0);
                    assert!(!panel.left_bar_apps_visible_for_test());

                    panel.window.set_visible(false);
                    panel.window.destroy();

                    // Verify Notch collapsed pill fits authentic NotchNux bounds (<= 52px tall),
                    // consolidates all active SNI tray indicators inside Control tab regardless of
                    // legacy mirrorTray/trayMirror keys, and shrinks cleanly after collapse.
                    let smoke_cfg_dir = std::env::temp_dir()
                        .join(format!("ringo-smoke-notch-{}", std::process::id()));
                    let _ = std::fs::remove_dir_all(&smoke_cfg_dir);
                    std::fs::create_dir_all(&smoke_cfg_dir).unwrap();
                    std::fs::write(
                        smoke_cfg_dir.join("config.json"),
                        r##"{"tabOrder":["media","weather","system","notifications","calendar"],"tabs":{"media":true,"weather":true},"features":{"mirrorTray":false},"trayMirror":{"sni:smoke-alpha":false}}"##,
                    )
                    .unwrap();
                    let smoke_cfg = Rc::new(RefCell::new(ConfigStore::with_dir(smoke_cfg_dir.clone())));
                    let (notch_ipc, notch_rx) = IpcClient::capturing();
                    let smoke_appearance_log: Rc<RefCell<Vec<(AppearanceMode, bool)>>> =
                        Rc::new(RefCell::new(Vec::new()));
                    let smoke_tiling_log: Rc<RefCell<Vec<bool>>> =
                        Rc::new(RefCell::new(Vec::new()));
                    let app_log_c = Rc::clone(&smoke_appearance_log);
                    let tm_log_c = Rc::clone(&smoke_tiling_log);
                    let notch = NotchWindow::new(
                        app,
                        mon,
                        true,
                        None,
                        glass_cache.clone(),
                        glass_cache.clone(),
                        smoke_cfg,
                        false,
                        notch_ipc,
                        smoke_cal_store.clone(),
                        NotchControlConfig {
                            initial_mode: AppearanceMode::Dark,
                            initial_auto: false,
                            on_appearance: Rc::new(move |mode, auto| {
                                app_log_c.borrow_mut().push((mode, auto));
                            }),
                            initial_tiling_mode: false,
                            on_tiling_mode: Rc::new(move |enabled| {
                                tm_log_c.borrow_mut().push(enabled);
                            }),
                        },
                    );
                    let pump_notch_input_region =
                        |pred: &dyn Fn((i32, i32, i32, i32)) -> bool| -> Option<(i32, i32, i32, i32)> {
                            let ctx = glib::MainContext::default();
                            for _ in 0..40 {
                                for _ in 0..16 {
                                    if !ctx.iteration(false) {
                                        break;
                                    }
                                }
                                display.sync();
                                if let Some(rect) = notch.last_input_region_for_test() {
                                    if pred(rect) {
                                        return Some(rect);
                                    }
                                }
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            notch.last_input_region_for_test()
                        };
                    let collapsed_rect = pump_notch_input_region(&|(_x, _y, w, h)| {
                        w >= 160 && w <= 260 && h >= 28 && h <= 52
                    });
                    assert!(
                        collapsed_rect.is_some_and(|(_x, _y, w, h)| {
                            w >= 160 && w <= 260 && h >= 28 && h <= 52
                        }),
                        "Collapsed Notch must receive a valid pill Wayland input region at startup, got {:?}",
                        collapsed_rect
                    );
                    let (_nmin, nnat) = notch.window.preferred_size();
                    assert!(
                        nnat.width() >= 184 && nnat.width() <= 260,
                        "Collapsed Notch width must be pill-sized (184..=260px), got {}px",
                        nnat.width()
                    );
                    assert!(
                        nnat.height() >= 30 && nnat.height() <= 52,
                        "Collapsed Notch height must be <= 52px for compositor animation & shape parity, got {}px",
                        nnat.height()
                    );
                    notch.set_expanded_for_test(true);
                    assert!(
                        notch.header_first_child_is_overview_for_test(),
                        "All-Workspaces overview action must be the leftmost item in the expanded Notch header"
                    );
                    assert!(
                        notch.header_apps_precedes_tabs_for_test(),
                        "Spotlight Apps action must sit immediately to the left of the Notch tabs"
                    );
                    assert!(
                        !notch.has_tab_for_test("media") && !notch.has_stack_page_for_test("media"),
                        "Standalone Media tab must be removed from Notch"
                    );
                    assert_eq!(
                        notch.tab_order_for_test(),
                        vec![
                            "calendar".to_string(),
                            "system".to_string(),
                            "notifications".to_string(),
                        ],
                        "Notch tabs must be ordered Calendar -> Control -> Notifications"
                    );
                    assert_eq!(
                        notch.active_tab_for_test().as_deref(),
                        Some("calendar"),
                        "Notch must default to Calendar tab on initial expand"
                    );
                    let (_emin, enat) = notch.window.preferred_size();
                    assert!(
                        enat.width() >= 760 && enat.height() > 100,
                        "Expanded Notch must expand to dashboard (>= 760x100), got {}x{}",
                        enat.width(),
                        enat.height()
                    );
                    notch.switch_to_tab_for_test("system");
                    let expanded_rect =
                        pump_notch_input_region(&|(_x, _y, w, h)| w >= 700 && h >= 100);
                    assert!(
                        expanded_rect.is_some_and(|(_x, _y, w, h)| w >= 700 && h >= 100),
                        "Expanded Notch must grow its Wayland input region to cover dashboard, got {:?}",
                        expanded_rect
                    );
                    assert!(
                        notch.has_control_center_parity_widgets_for_test(),
                        "Notch Control tab must host all Control Center parity widgets"
                    );
                    assert!(notch.rebuild_tray_indicators_for_test());
                    assert!(
                        notch.tray_indicator_visible_for_test(),
                        "Notch Control tab Tray Indicator must be visible when active SNI items exist"
                    );
                    assert_eq!(
                        notch.tray_indicator_count_for_test(),
                        2,
                        "Notch Control tab Tray Indicator must display all non-Passive SNI items (2 active, 1 Passive excluded)"
                    );
                    let (_smin, enat_sys) = notch.window.preferred_size();
                    assert!(
                        enat_sys.width() >= 760
                            && enat_sys.width() <= 960
                            && enat_sys.height() >= 240
                            && enat_sys.height() <= 620,
                        "Graphical Notch Control tab must measure 760..=960 x 240..=620, got {}x{}",
                        enat_sys.width(),
                        enat_sys.height()
                    );
                    assert!(!notch.is_tiling_mode_active_for_test());
                    notch.click_tiling_mode_for_test();
                    assert!(notch.is_tiling_mode_active_for_test());
                    assert_eq!(smoke_tiling_log.borrow().as_slice(), &[true]);
                    notch.sync_tiling_mode(false);
                    assert!(!notch.is_tiling_mode_active_for_test());

                    assert_eq!(notch.active_appearance_for_test(), (false, true, false));
                    notch.click_appearance_for_test(AppearanceMode::Light, false);
                    assert_eq!(notch.active_appearance_for_test(), (true, false, false));
                    notch.click_appearance_for_test(AppearanceMode::Dark, false);
                    assert_eq!(notch.active_appearance_for_test(), (false, true, false));
                    notch.click_appearance_for_test(AppearanceMode::Light, true);
                    assert_eq!(notch.active_appearance_for_test(), (false, false, true));
                    assert_eq!(
                        smoke_appearance_log.borrow().as_slice(),
                        &[
                            (AppearanceMode::Light, false),
                            (AppearanceMode::Dark, false),
                            (AppearanceMode::Light, true),
                        ]
                    );
                    notch.sync_appearance_state(AppearanceMode::Light, false);
                    assert_eq!(notch.active_appearance_for_test(), (true, false, false));

                    notch.click_screenshot_for_test();
                    assert!(
                        !notch.is_expanded_for_test(),
                        "Clicking Screenshot in Notch Control tab must collapse the Notch"
                    );
                    assert_eq!(
                        notch_rx.try_recv(),
                        Ok(ringo_ipc::CompositorCommand::TriggerScreenshot {
                            mode: ringo_ipc::ScreenshotMode::Full,
                        }),
                        "Clicking Screenshot in Notch Control tab must emit TriggerScreenshot(Full)"
                    );
                    notch.set_expanded_for_test(true);
                    assert_eq!(
                        notch.active_tab_for_test().as_deref(),
                        Some("calendar"),
                        "Re-expanding Notch after collapsing from Control must reset to Calendar"
                    );
                    notch.switch_to_tab_for_test("system");
                    notch.click_lock_screen_for_test();
                    assert!(
                        !notch.is_expanded_for_test(),
                        "Clicking Lock Screen in Notch Control tab must collapse the Notch"
                    );
                    assert_eq!(
                        notch_rx.try_recv(),
                        Ok(ringo_ipc::CompositorCommand::LockScreen),
                        "Clicking Lock Screen in Notch Control tab must emit LockScreen"
                    );
                    notch.set_expanded_for_test(true);
                    assert_eq!(
                        notch.active_tab_for_test().as_deref(),
                        Some("calendar"),
                        "Re-expanding Notch after collapsing from Control lock action must reset to Calendar"
                    );
                    tray::set_items_for_smoke_test(Vec::new());
                    assert!(notch.rebuild_tray_indicators_for_test());
                    assert_eq!(notch.tray_indicator_count_for_test(), 0);
                    assert!(!notch.tray_indicator_visible_for_test());
                    assert!(
                        !notch.has_tab_for_test("weather") && !notch.has_stack_page_for_test("weather"),
                        "Standalone Weather tab must be removed from Notch"
                    );
                    assert!(
                        notch.has_tab_for_test("calendar") && notch.has_stack_page_for_test("calendar"),
                        "Calendar tab must remain available in Notch"
                    );
                    assert!(
                        notch.calendar_has_weather_for_test(),
                        "Calendar tab must embed the Notch weather panel"
                    );
                    notch.switch_to_tab_for_test("calendar");
                    let (_calmin, enat_cal) = notch.window.preferred_size();
                    assert!(
                        enat_cal.width() >= 760 && enat_cal.height() >= 150,
                        "Notch Calendar+Weather tab must measure >= 760x150, got {}x{}",
                        enat_cal.width(),
                        enat_cal.height()
                    );
                    notch.switch_to_tab_for_test("notifications");
                    let (_n0min, n0nat) = notch.window.preferred_size();
                    assert_eq!(notch.notif_row_count_for_test(), 0);
                    let make_smoke_notif = |id: u32| ringo_ipc::NotificationItem {
                        id,
                        app_name: "SmokeApp".to_string(),
                        app_icon: "dialog-information-symbolic".to_string(),
                        summary: format!("Smoke Notification #{id}"),
                        body: format!("Notification body text for item {id}"),
                        actions: Vec::new(),
                        urgency: 1,
                        expire_timeout_ms: 5000,
                        timestamp_unix: 1_700_000_000 + id as i64,
                        resident: false,
                        transient: false,
                        desktop_entry: None,
                    };
                    notch.push_notification(make_smoke_notif(1), false);
                    assert_eq!(notch.notif_row_count_for_test(), 1);
                    let (_n1min, n1nat) = notch.window.preferred_size();
                    assert!(
                        n1nat.height() >= n0nat.height(),
                        "1 notification height ({}px) should be >= empty ({}px)",
                        n1nat.height(),
                        n0nat.height()
                    );
                    for id in 2..=5 {
                        notch.push_notification(make_smoke_notif(id), false);
                    }
                    assert_eq!(notch.notif_row_count_for_test(), 5);
                    let (_n5min, n5nat) = notch.window.preferred_size();
                    assert!(
                        n5nat.height() > n1nat.height() + 100,
                        "5 notifications must expand Notch beyond old 155px cap: n1={}px, n5={}px",
                        n1nat.height(),
                        n5nat.height()
                    );
                    for id in 6..=12 {
                        notch.push_notification(make_smoke_notif(id), false);
                    }
                    assert_eq!(notch.notif_row_count_for_test(), 12);
                    let (_n12min, n12nat) = notch.window.preferred_size();
                    assert!(
                        n12nat.height() >= n5nat.height(),
                        "12 notifications ({}px) must not shrink below 5 notifications ({}px)",
                        n12nat.height(),
                        n5nat.height()
                    );
                    for id in 13..=30 {
                        notch.push_notification(make_smoke_notif(id), false);
                    }
                    assert_eq!(notch.notif_row_count_for_test(), 30);
                    let (_n30min, n30nat) = notch.window.preferred_size();
                    assert!(
                        n30nat.height() >= n12nat.height(),
                        "30 notifications ({}px) must be >= 12 notifications ({}px)",
                        n30nat.height(),
                        n12nat.height()
                    );
                    let max_scroll = notch.notif_scroll_max_height_for_test();
                    assert!(
                        n30nat.height() <= max_scroll + 260,
                        "30 notifications ({}px) must stay bounded by monitor max_content_height ({}px + chrome)",
                        n30nat.height(),
                        max_scroll
                    );
                    notch.clear_notifications_for_test();
                    assert_eq!(notch.notif_row_count_for_test(), 0);
                    let (_nclrmin, nclrnat) = notch.window.preferred_size();
                    assert_eq!(
                        nclrnat.height(),
                        n0nat.height(),
                        "Clearing notifications must restore empty notifications height ({}px), got {}px",
                        n0nat.height(),
                        nclrnat.height()
                    );
                    notch.click_apps_button_for_test();
                    assert!(
                        !notch.is_expanded_for_test(),
                        "Clicking Spotlight Apps action must collapse the expanded Notch"
                    );
                    assert_eq!(
                        notch_rx.try_recv(),
                        Ok(ringo_ipc::CompositorCommand::ToggleAppGrid),
                        "Clicking Spotlight Apps action must emit ToggleAppGrid (nix-spotlight --all-apps)"
                    );
                    notch.set_expanded_for_test(true);
                    assert_eq!(
                        notch.active_tab_for_test().as_deref(),
                        Some("calendar"),
                        "Re-expanding Notch after collapsing from Notifications must reset to Calendar"
                    );
                    notch.click_overview_button_for_test();
                    assert!(
                        !notch.is_expanded_for_test(),
                        "Clicking All-Workspaces overview action must collapse the expanded Notch"
                    );
                    assert_eq!(
                        notch_rx.try_recv(),
                        Ok(ringo_ipc::CompositorCommand::SetOverviewMode(
                            ringo_ipc::OverviewMode::AllWorkspaces,
                        )),
                        "Clicking All-Workspaces overview action must emit SetOverviewMode(AllWorkspaces)"
                    );
                    let (_cmin, cnat) = notch.window.preferred_size();
                    assert!(
                        cnat.width() <= 260 && cnat.height() <= 52,
                        "Notch must shrink back to pill after collapse, got {}x{}",
                        cnat.width(),
                        cnat.height()
                    );
                    let recollapsed_rect = pump_notch_input_region(&|(_x, _y, w, h)| {
                        w >= 160 && w <= 260 && h >= 28 && h <= 52
                    });
                    assert!(
                        recollapsed_rect.is_some_and(|(_x, _y, w, h)| {
                            w >= 160 && w <= 260 && h >= 28 && h <= 52
                        }),
                        "Re-collapsed Notch must shrink its Wayland input region back to pill size, got {:?}",
                        recollapsed_rect
                    );
                    assert!(
                        notch.header_last_child_is_settings_for_test(),
                        "Notch header must keep the settings gear button on the right edge"
                    );
                    assert_eq!(
                        notch.settings_tooltip_for_test().as_deref(),
                        Some("システム設定（メニューバー）を開く")
                    );
                    notch.window.set_visible(false);
                    notch.window.destroy();
                    let _ = std::fs::remove_dir_all(&smoke_cfg_dir);

                    // Verify Control Center and Notification Center follow the clicked monitor.
                    let mon0 = mon;
                    let name0 = mon0
                        .connector()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "monitor-0".to_string());
                    let geo0 = mon0.geometry();
                    let (w0, h0) = (geo0.width().max(1280), geo0.height().max(720));

                    let cc = ControlCenter::new(
                        app,
                        glass_cache.clone(),
                        noop_ipc.clone(),
                        AppearanceMode::Dark,
                        false,
                        Rc::new(|_, _| {}),
                        false,
                        Rc::new(|_| {}),
                    );
                    let nc = NotificationCenter::new(
                        app,
                        glass_cache,
                        noop_ipc,
                        smoke_cal_store.clone(),
                        Rc::new(|_| {}),
                    );
                    cc.set_monitor(mon0, &name0, w0, h0);
                    nc.set_monitor(mon0, &name0, w0, h0);
                    nc.set_banner_monitor(mon0, w0, h0);

                    let pump = || {
                        let ctx = glib::MainContext::default();
                        for _ in 0..8 {
                            if !ctx.iteration(false) {
                                break;
                            }
                        }
                        display.sync();
                    };

                    let mut multi_mon_verified = false;
                    if let Some(mon1) = gdk_mons.get(1) {
                        let name1 = mon1
                            .connector()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "monitor-1".to_string());
                        let geo1 = mon1.geometry();
                        let (w1, h1) = (geo1.width().max(1280), geo1.height().max(720));

                        // Control Center: open on secondary, switch to primary, close, reopen on secondary.
                        assert!(cc.toggle_on_monitor(mon1, &name1, w1, h1));
                        pump();
                        assert!(cc.is_visible(), "CC should open on secondary monitor");
                        assert_eq!(cc.monitor_name().as_deref(), Some(name1.as_str()));
                        assert_eq!(cc.window.monitor().as_ref(), Some(mon1));

                        assert!(cc.toggle_on_monitor(mon0, &name0, w0, h0));
                        pump();
                        assert!(cc.is_visible(), "CC should move to primary monitor");
                        assert_eq!(cc.monitor_name().as_deref(), Some(name0.as_str()));
                        assert_eq!(cc.window.monitor().as_ref(), Some(mon0));

                        assert!(!cc.toggle_on_monitor(mon0, &name0, w0, h0));
                        pump();
                        assert!(!cc.is_visible(), "CC should close when toggled on same monitor");

                        assert!(cc.toggle_on_monitor(mon1, &name1, w1, h1));
                        pump();
                        assert!(cc.is_visible(), "CC should reopen on secondary monitor");
                        assert_eq!(cc.monitor_name().as_deref(), Some(name1.as_str()));
                        assert_eq!(cc.window.monitor().as_ref(), Some(mon1));

                        // Notification Center: same 4 transitions + banner stays pinned to primary.
                        assert!(nc.toggle_on_monitor(mon1, &name1, w1, h1));
                        pump();
                        assert!(nc.is_visible(), "NC should open on secondary monitor");
                        assert_eq!(nc.monitor_name().as_deref(), Some(name1.as_str()));
                        assert_eq!(nc.window.monitor().as_ref(), Some(mon1));
                        assert_eq!(nc.banner_monitor().as_ref(), Some(mon0));

                        assert!(nc.toggle_on_monitor(mon0, &name0, w0, h0));
                        pump();
                        assert!(nc.is_visible(), "NC should move to primary monitor");
                        assert_eq!(nc.monitor_name().as_deref(), Some(name0.as_str()));
                        assert_eq!(nc.window.monitor().as_ref(), Some(mon0));
                        assert_eq!(nc.banner_monitor().as_ref(), Some(mon0));

                        assert!(!nc.toggle_on_monitor(mon0, &name0, w0, h0));
                        pump();
                        assert!(!nc.is_visible(), "NC should close when toggled on same monitor");

                        assert!(nc.toggle_on_monitor(mon1, &name1, w1, h1));
                        pump();
                        assert!(nc.is_visible(), "NC should reopen on secondary monitor");
                        assert_eq!(nc.monitor_name().as_deref(), Some(name1.as_str()));
                        assert_eq!(nc.window.monitor().as_ref(), Some(mon1));
                        assert_eq!(nc.banner_monitor().as_ref(), Some(mon0));

                        multi_mon_verified = true;
                    }

                    cc.window.set_visible(false);
                    cc.window.destroy();
                    nc.banner_window.set_visible(false);
                    nc.banner_window.destroy();
                    nc.window.set_visible(false);
                    nc.window.destroy();
                    pump();

                    dock::run_dock_gtk_smoke_check();
                    run_gpu_widgets_gtk_smoke_check();
                    gtk::style_context_remove_provider_for_display(&display, &smoke_provider);
                    if multi_mon_verified {
                        println!(
                            "ringo-shell-ui desktop-smoke-test OK (0 CSS errors, panel {}px, notch pill/expand/collapse, menus, dock fit, 0-Cairo GPU widgets & multi-monitor CC/NC verified)",
                            panel::PANEL_HEIGHT
                        );
                    } else {
                        println!(
                            "ringo-shell-ui desktop-smoke-test OK (0 CSS errors, panel {}px, notch pill/expand/collapse, menus, dock fit & 0-Cairo GPU widgets verified)",
                            panel::PANEL_HEIGHT
                        );
                    }
                }
            }
            let app_q = app.clone();
            glib::idle_add_local_once(move || app_q.quit());
            return;
        }

        let app_hold: Rc<RefCell<Option<gio::ApplicationHoldGuard>>> =
            Rc::new(RefCell::new(Some(app.hold())));
        sysinfo::start_poller();
        screen_time::init();
        glib::timeout_add_seconds_local(1, || {
            screen_time::tick();
            glib::ControlFlow::Continue
        });
        tray::ensure_watcher_started();
        tray::ensure_custom_icons_loaded();
        let initial_settings = read_ringo_settings();
        let appearance_coord = Rc::new(appearance::AppearanceCoordinator::new(&initial_settings));
        appearance_coord.reconcile_on_startup(&initial_settings);
        let initial_luma = if initial_settings.appearance == AppearanceMode::Light {
            0.72
        } else {
            0.18
        };

        let notch_config: Rc<RefCell<ConfigStore>> = Rc::new(RefCell::new(ConfigStore::new()));
        let notch_blur_collapsed = GlassBackdropCache::new();
        let notch_blur_expanded = GlassBackdropCache::new();
        reload_notch_blur_caches(
            &notch_blur_collapsed,
            &notch_blur_expanded,
            initial_settings.active_wallpaper_uri(),
            &notch_config.borrow(),
            initial_settings.high_contrast,
        );

        let glass_cache = GlassBackdropCache::new();
        glass_cache.ensure_loaded(
            initial_settings.active_wallpaper_uri(),
            initial_settings.blur_sigma,
        );

        let css_provider = gtk::CssProvider::new();
        let last_css: Rc<RefCell<Option<CssInputKey>>> = Rc::new(RefCell::new(None));
        apply_css_provider(
            &css_provider,
            &last_css,
            &initial_settings,
            &notch_config.borrow(),
            initial_luma,
        );
        if let Some(display) = gdk::Display::default() {
            // Desktop shell chrome must outrank user app gtk.css (~/.config/gtk-4.0/gtk.css,
            // loaded at STYLE_PROVIDER_PRIORITY_USER = 800) so app button rules such as
            // `padding: 0 10px` never inflate Dock icon slots or paint hover frames.
            gtk::style_context_add_provider_for_display(
                &display,
                &css_provider,
                gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
            );
            if !initial_settings.icon_theme.is_empty() {
                gtk::Settings::for_display(&display)
                    .set_gtk_icon_theme_name(Some(&initial_settings.icon_theme));
            }
        }

        let panels: Rc<RefCell<HashMap<String, PanelWindow>>> = Rc::new(RefCell::new(HashMap::new()));
        let docks: Rc<RefCell<HashMap<String, DockWindow>>> = Rc::new(RefCell::new(HashMap::new()));
        let widgets_map: Rc<RefCell<HashMap<String, WidgetsWindow>>> = Rc::new(RefCell::new(HashMap::new()));
        let notches: Rc<RefCell<HashMap<String, NotchWindow>>> = Rc::new(RefCell::new(HashMap::new()));
        let desktop_snap = widgets::load_desktop_widgets_dconf_snapshot();
        let initial_widget_layout = if let Some(raw_layout) = desktop_snap.raw_layout {
            let normalized = widgets::normalize_synced_widget_layout(raw_layout.clone());
            if normalized != raw_layout {
                if let Err(err) = desktop::state::save_widget_layout(&normalized) {
                    tracing::warn!("failed to migrate synced widget layout: {err}");
                }
            }
            normalized
        } else {
            desktop_snap.layout
        };
        let widget_layout: Rc<RefCell<Vec<WidgetItem>>> =
            Rc::new(RefCell::new(initial_widget_layout));
        let widget_auto_align: Rc<Cell<bool>> = Rc::new(Cell::new(desktop_snap.auto_align));
        let world_zones: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(desktop_snap.world_zones));
        let stock_symbols: Rc<RefCell<Vec<String>>> =
            Rc::new(RefCell::new(desktop_snap.stock_symbols));
        let photos_dir: Rc<RefCell<PathBuf>> = Rc::new(RefCell::new(desktop_snap.photos_dir));
        ai_quota::sync_selected_agents_from_list(desktop_snap.ai_agents.as_deref());
        let last_windows: Rc<RefCell<Vec<WindowSnapshot>>> = Rc::new(RefCell::new(Vec::new()));
        let last_monitors: Rc<RefCell<Vec<MonitorSnapshot>>> = Rc::new(RefCell::new(Vec::new()));
        let last_workspaces: Rc<RefCell<Vec<WorkspaceSnapshot>>> = Rc::new(RefCell::new(Vec::new()));
        let last_active_workspace: Rc<Cell<usize>> = Rc::new(Cell::new(0));
        let last_focused_window: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));
        let last_overview: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let snapshot_received: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let settings_state: Rc<RefCell<RingoSettingsSnapshot>> =
            Rc::new(RefCell::new(initial_settings.clone()));
        let luma_state: Rc<Cell<f64>> = Rc::new(Cell::new(initial_luma));
        let calendar_store = CalendarStore::new();
        calendar_store.init();

        let desktop_mgr = {
            let populate_all: Rc<dyn Fn() -> bool> = {
                let wl = widget_layout.clone();
                let wz = world_zones.clone();
                let ss = stock_symbols.clone();
                let wm = widgets_map.clone();
                let lm = last_monitors.clone();
                let st = settings_state.clone();
                let nc = notch_config.clone();
                let gc = glass_cache.clone();
                Rc::new(move || {
                    let cur_layout = wl.borrow().clone();
                    let cur_zones = wz.borrow().clone();
                    let cur_stocks = ss.borrow().clone();
                    let mons = lm.borrow().clone();
                    let weather_loc = nc.borrow().weather_location();
                    let (dock_fixed, render_style) = {
                        let s = st.borrow();
                        (
                            s.dock_fixed,
                            pixel_widgets::WidgetRenderStyle::from_settings(&s),
                        )
                    };
                    let Ok(mut map) = wm.try_borrow_mut() else {
                        return false;
                    };
                    for (name, w) in map.iter_mut() {
                        let (mw, mh) = mons
                            .iter()
                            .find(|m| &m.name == name)
                            .map(|m| (m.width, m.height))
                            .unwrap_or_else(|| w.last_dims());
                        w.populate(
                            mw,
                            mh,
                            dock_fixed,
                            &cur_layout,
                            &cur_zones,
                            &cur_stocks,
                            &weather_loc,
                            gc.clone(),
                            render_style,
                        );
                    }
                    true
                })
            };
            let wl_upd = widget_layout.clone();
            let wz_upd = world_zones.clone();
            let ss_upd = stock_symbols.clone();
            DesktopManager::new(
                app,
                glass_cache.clone(),
                calendar_store.clone(),
                Rc::new(move |new_layout, new_zones, new_stocks| {
                    *wl_upd.borrow_mut() = new_layout;
                    *wz_upd.borrow_mut() = new_zones;
                    *ss_upd.borrow_mut() = new_stocks;
                    if !populate_all() {
                        tracing::warn!("on_widgets_updated collided with active widgets_map borrow; deferring populate");
                        let retry = Rc::clone(&populate_all);
                        glib::idle_add_local_once(move || {
                            let _ = retry();
                        });
                    }
                }),
            )
        };
        {
            let wm_ws = widgets_map.clone();
            let wl_ws = widget_layout.clone();
            let wz_ws = world_zones.clone();
            let ss_ws = stock_symbols.clone();
            let lm_ws = last_monitors.clone();
            let st_ws = settings_state.clone();
            let nc_ws = notch_config.clone();
            let gc_ws = glass_cache.clone();
            desktop_mgr.set_widget_style_handler(Rc::new(move |new_style| {
                let norm = ringo_common::widget_style::normalize(&new_style).to_string();
                let (dock_fixed, render_style) = {
                    let mut guard = st_ws.borrow_mut();
                    guard.widget_style = norm;
                    (
                        guard.dock_fixed,
                        pixel_widgets::WidgetRenderStyle::from_settings(&guard),
                    )
                };
                let layout = wl_ws.borrow().clone();
                let zones = wz_ws.borrow().clone();
                let stocks = ss_ws.borrow().clone();
                let weather_loc = nc_ws.borrow().weather_location();
                let mons = lm_ws.borrow().clone();
                for (name, w) in wm_ws.borrow_mut().iter_mut() {
                    let (mw, mh) = mons
                        .iter()
                        .find(|m| &m.name == name)
                        .map(|m| (m.width, m.height))
                        .unwrap_or_else(|| w.last_dims());
                    w.populate(
                        mw,
                        mh,
                        dock_fixed,
                        &layout,
                        &zones,
                        &stocks,
                        &weather_loc,
                        gc_ws.clone(),
                        render_style,
                    );
                }
            }));
        }
        desktop_mgr.set_accent_hex(&initial_settings.accent_hex);
        desktop_mgr.set_widget_render_style(pixel_widgets::WidgetRenderStyle::from_settings(
            &initial_settings,
        ));
        {
            let nc_wloc = notch_config.clone();
            let wm_wloc = widgets_map.clone();
            let wl_wloc = widget_layout.clone();
            let wz_wloc = world_zones.clone();
            let ss_wloc = stock_symbols.clone();
            let lm_wloc = last_monitors.clone();
            let st_wloc = settings_state.clone();
            let gc_wloc = glass_cache.clone();
            let nt_wloc = notches.clone();
            desktop_mgr.set_weather_location_handler(Rc::new(move |loc| {
                {
                    let mut cfg = nc_wloc.borrow_mut();
                    if cfg.weather_location() == loc {
                        return;
                    }
                    cfg.set_weather_location(&loc);
                }
                let (dock_fixed, high_contrast, render_style) = {
                    let st = st_wloc.borrow();
                    (
                        st.dock_fixed,
                        st.high_contrast,
                        pixel_widgets::WidgetRenderStyle::from_settings(&st),
                    )
                };
                let layout = wl_wloc.borrow().clone();
                let zones = wz_wloc.borrow().clone();
                let stocks = ss_wloc.borrow().clone();
                let mons = lm_wloc.borrow().clone();
                for (name, w) in wm_wloc.borrow_mut().iter_mut() {
                    let (mw, mh) = mons
                        .iter()
                        .find(|m| &m.name == name)
                        .map(|m| (m.width, m.height))
                        .unwrap_or_else(|| w.last_dims());
                    w.populate(
                        mw,
                        mh,
                        dock_fixed,
                        &layout,
                        &zones,
                        &stocks,
                        &loc,
                        gc_wloc.clone(),
                        render_style,
                    );
                }
                for n in nt_wloc.borrow().values() {
                    n.apply_config(high_contrast);
                }
            }));
        }
        let desktop_cb = desktop_mgr.clone();

        let ipc_holder: Rc<RefCell<Option<IpcClient>>> = Rc::new(RefCell::new(None));
        let ipc_cb_holder = ipc_holder.clone();
        let app_clone = app.clone();
        let app_hold_cb = Rc::clone(&app_hold);
        let panels_cb = panels.clone();
        let docks_cb = docks.clone();
        let widgets_cb = widgets_map.clone();
        let notches_cb = notches.clone();
        let notch_cfg_cb = notch_config.clone();
        let notch_bc_cb = notch_blur_collapsed.clone();
        let notch_be_cb = notch_blur_expanded.clone();
        let last_win_cb = last_windows.clone();
        let last_mon_cb = last_monitors.clone();
        let last_ws_cb = last_workspaces.clone();
        let last_active_ws_cb = last_active_workspace.clone();
        let last_foc_cb = last_focused_window.clone();
        let last_ov_cb = last_overview.clone();
        let snap_rx_cb = snapshot_received.clone();
        let css_cb = css_provider.clone();
        let last_css_cb = last_css.clone();
        let settings_cb = settings_state.clone();
        let luma_cb = luma_state.clone();
        let glass_cb = glass_cache.clone();

        let cc_ref: Rc<RefCell<Option<ControlCenter>>> = Rc::new(RefCell::new(None));
        let nc_ref: Rc<RefCell<Option<NotificationCenter>>> = Rc::new(RefCell::new(None));
        let osd_ref: Rc<RefCell<Option<OsdOverlay>>> = Rc::new(RefCell::new(None));
        let dlg_ref: Rc<RefCell<Option<SystemDialog>>> = Rc::new(RefCell::new(None));
        let on_appearance_slot: Rc<RefCell<Option<Rc<dyn Fn(AppearanceMode, bool)>>>> =
            Rc::new(RefCell::new(None));
        let on_tiling_mode_slot: Rc<RefCell<Option<Rc<dyn Fn(bool)>>>> =
            Rc::new(RefCell::new(None));
        let primary_bound: Rc<RefCell<Option<(String, glib::WeakRef<gdk::Monitor>, i32, i32)>>> =
            Rc::new(RefCell::new(None));

        let reconcile_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
        let reconciling = Rc::new(Cell::new(false));
        let reconcile_pending = Rc::new(Cell::new(false));
        let retry_pending = Rc::new(Cell::new(false));
        let retry_attempts = Rc::new(Cell::new(0u32));
        {
            let app_rec = app.clone();
            let ipc_rec = ipc_holder.clone();
            let panels_rec = panels.clone();
            let docks_rec = docks.clone();
            let widgets_rec = widgets_map.clone();
            let notches_rec = notches.clone();
            let notch_cfg_rec = notch_config.clone();
            let notch_bc_rec = notch_blur_collapsed.clone();
            let notch_be_rec = notch_blur_expanded.clone();
            let wlayout_rec = widget_layout.clone();
            let wzones_rec = world_zones.clone();
            let wstocks_rec = stock_symbols.clone();
            let last_win_rec = last_windows.clone();
            let last_mon_rec = last_monitors.clone();
            let last_ws_rec = last_workspaces.clone();
            let last_aws_rec = last_active_workspace.clone();
            let last_foc_rec = last_focused_window.clone();
            let last_ov_rec = last_overview.clone();
            let settings_rec = settings_state.clone();
            let glass_rec = glass_cache.clone();
            let desktop_rec = desktop_mgr.clone();
            let cal_rec = calendar_store.clone();
            let cc_rec = cc_ref.clone();
            let nc_rec = nc_ref.clone();
            let osd_rec = osd_ref.clone();
            let dlg_rec = dlg_ref.clone();
            let primary_rec = primary_bound.clone();
            let on_app_rec = on_appearance_slot.clone();
            let on_tm_rec = on_tiling_mode_slot.clone();
            let rec_slot_inner = Rc::clone(&reconcile_slot);
            let reconciling_c = Rc::clone(&reconciling);
            let rec_pending_c = Rc::clone(&reconcile_pending);
            let retry_pending_c = Rc::clone(&retry_pending);
            let retry_attempts_c = Rc::clone(&retry_attempts);

            let reconcile_fn: Rc<dyn Fn()> = Rc::new(move || {
                if reconciling_c.get() {
                    rec_pending_c.set(true);
                    return;
                }
                reconciling_c.set(true);
                loop {
                    rec_pending_c.set(false);
                    let mons_snap = last_mon_rec.borrow().clone();
                    let ipc_opt = ipc_rec.borrow().clone();

                    if mons_snap.is_empty() {
                        let mut existing_names: Vec<String> = panels_rec
                            .borrow()
                            .keys()
                            .chain(docks_rec.borrow().keys())
                            .chain(widgets_rec.borrow().keys())
                            .chain(notches_rec.borrow().keys())
                            .cloned()
                            .collect();
                        existing_names.sort();
                        existing_names.dedup();
                        for name in existing_names {
                            remove_monitor_chrome(
                                &name,
                                ipc_opt.as_ref(),
                                &desktop_rec,
                                &panels_rec,
                                &docks_rec,
                                &widgets_rec,
                                &notches_rec,
                            );
                        }
                        *primary_rec.borrow_mut() = None;
                        if let Some(cc) = cc_rec.borrow().as_ref() {
                            cc.hide();
                            cc.clear_monitor();
                        }
                        if let Some(nc) = nc_rec.borrow().as_ref() {
                            nc.hide();
                            nc.clear_monitor();
                            nc.clear_banner_monitor();
                        }
                        if let Some(osd) = osd_rec.borrow().as_ref() {
                            osd.clear_monitor();
                        }
                        if let Some(dlg) = dlg_rec.borrow().as_ref() {
                            dlg.clear_monitor();
                        }
                        retry_attempts_c.set(0);
                    } else {
                        let alive_names: Vec<String> =
                            mons_snap.iter().map(|m| m.name.clone()).collect();
                        let mut to_remove: Vec<String> = Vec::new();
                        for (k, p) in panels_rec.borrow().iter() {
                            let invalid = p.window.monitor().is_some_and(|m| !m.is_valid());
                            if !alive_names.contains(k) || invalid {
                                to_remove.push(k.clone());
                            }
                        }
                        for (k, d) in docks_rec.borrow().iter() {
                            let invalid = d.window.monitor().is_some_and(|m| !m.is_valid());
                            if !alive_names.contains(k) || invalid {
                                to_remove.push(k.clone());
                            }
                        }
                        for (k, w) in widgets_rec.borrow().iter() {
                            let invalid = w.window.monitor().is_some_and(|m| !m.is_valid());
                            if !alive_names.contains(k) || invalid {
                                to_remove.push(k.clone());
                            }
                        }
                        for (k, n) in notches_rec.borrow().iter() {
                            let invalid = n.window.monitor().is_some_and(|m| !m.is_valid());
                            if !alive_names.contains(k) || invalid {
                                to_remove.push(k.clone());
                            }
                        }
                        to_remove.sort();
                        to_remove.dedup();
                        for name in to_remove {
                            remove_monitor_chrome(
                                &name,
                                ipc_opt.as_ref(),
                                &desktop_rec,
                                &panels_rec,
                                &docks_rec,
                                &widgets_rec,
                                &notches_rec,
                            );
                        }

                        if let Some(cc) = cc_rec.borrow().as_ref() {
                            let invalid_mon = cc.window.monitor().is_some_and(|m| !m.is_valid());
                            if invalid_mon
                                || cc.monitor_name().is_some_and(|n| !alive_names.contains(&n))
                            {
                                cc.hide();
                                cc.clear_monitor();
                            }
                        }
                        if let Some(nc) = nc_rec.borrow().as_ref() {
                            let invalid_mon = nc.window.monitor().is_some_and(|m| !m.is_valid());
                            if invalid_mon
                                || nc.monitor_name().is_some_and(|n| !alive_names.contains(&n))
                            {
                                nc.hide();
                                nc.clear_monitor();
                            }
                            if nc.banner_monitor().is_some_and(|m| !m.is_valid()) {
                                nc.clear_banner_monitor();
                                *primary_rec.borrow_mut() = None;
                            }
                        }
                        let stale_primary = primary_rec.borrow().as_ref().is_some_and(
                            |(bn, bm, _, _)| {
                                !alive_names.contains(bn)
                                    || bm.upgrade().is_none_or(|m| !m.is_valid())
                            },
                        );
                        if stale_primary {
                            *primary_rec.borrow_mut() = None;
                        }

                        let cur_settings = settings_rec.borrow().clone();
                        let cur_layout = wlayout_rec.borrow().clone();
                        let cur_zones = wzones_rec.borrow().clone();
                        let cur_stocks = wstocks_rec.borrow().clone();
                        let windows = last_win_rec.borrow().clone();
                        let workspaces = last_ws_rec.borrow().clone();
                        let active_workspace = last_aws_rec.get();
                        let overview_active = last_ov_rec.get();
                        let focused = last_foc_rec
                            .get()
                            .and_then(|id| windows.iter().find(|w| w.id == id));

                        let row_count = workspaces
                            .iter()
                            .map(|w| w.row + 1)
                            .max()
                            .unwrap_or(2)
                            .max(1);
                        let active_row = workspaces
                            .iter()
                            .find(|w| w.index == active_workspace)
                            .map(|w| w.row)
                            .unwrap_or(0);

                        let mut ordered_mons: Vec<&MonitorSnapshot> = mons_snap.iter().collect();
                        ordered_mons.sort_by_key(|m| if m.primary { 0 } else { 1 });

                        let mut slot_order: Vec<&MonitorSnapshot> = mons_snap.iter().collect();
                        slot_order.sort_by(|a, b| {
                            (a.x, a.y)
                                .cmp(&(b.x, b.y))
                                .then_with(|| a.name.cmp(&b.name))
                        });

                        let (hide_panel, reclaim_space, hide_date_menu, top_scroll) = {
                            let c = notch_cfg_rec.borrow();
                            (
                                c.is_feature_enabled("hidePanel"),
                                c.is_feature_enabled("reclaimSpace"),
                                c.is_feature_enabled("hideShellDateMenu"),
                                c.is_feature_enabled("topScroll"),
                            )
                        };

                        let open_apps =
                            panel::build_left_bar_open_apps(&windows, &cur_settings.favorite_apps);

                        let mut missing_any = false;
                        if let Some(display) = gdk::Display::default() {
                            let total_mons = ordered_mons.len();
                            for (fallback_idx, mon) in ordered_mons.into_iter().enumerate() {
                                let Some(gdk_mon) =
                                    resolve_live_gdk_monitor(&display, &mon.name, total_mons)
                                else {
                                    missing_any = true;
                                    continue;
                                };
                                let mon_idx = gdk_monitor_index(&display, &mon.name, fallback_idx);
                                if let Some(ipc_live) = ipc_opt.as_ref() {
                                    ensure_monitor_chrome(
                                        &app_rec,
                                        &gdk_mon,
                                        &mon.name,
                                        mon_idx,
                                        mon.primary,
                                        Some(mon),
                                        &cur_settings,
                                        &cur_layout,
                                        &cur_zones,
                                        &cur_stocks,
                                        &glass_rec,
                                        &desktop_rec,
                                        &cal_rec,
                                        ipc_live,
                                        &panels_rec,
                                        &docks_rec,
                                        &widgets_rec,
                                        &notches_rec,
                                        &notch_cfg_rec,
                                        &notch_bc_rec,
                                        &notch_be_rec,
                                        &cc_rec,
                                        &nc_rec,
                                        &osd_rec,
                                        &dlg_rec,
                                        &last_win_rec,
                                        &last_mon_rec,
                                        &primary_rec,
                                        &on_app_rec,
                                        &on_tm_rec,
                                    );
                                }
                                if let Some(p) = panels_rec.borrow().get(&mon.name) {
                                    p.apply_notch_panel_config(
                                        hide_panel,
                                        reclaim_space,
                                        hide_date_menu,
                                        top_scroll,
                                        Some(mon),
                                        overview_active,
                                    );
                                    p.update_workspace_rows(row_count, active_row);
                                    let mon_slot = slot_order
                                        .iter()
                                        .position(|m| m.name == mon.name)
                                        .unwrap_or(0);
                                    let (top_spaces, top_active) = panel::build_top_bar_spaces(
                                        &workspaces,
                                        active_workspace,
                                        mon_slot,
                                    );
                                    p.update_workspace_cols(&top_spaces, top_active);
                                    p.update_open_apps_prepared(&open_apps, &windows);
                                    p.update(
                                        mon,
                                        cur_settings.appearance,
                                        cur_settings.liquid_glass.top_bar_tint,
                                    );
                                }
                                if let Some(d) = docks_rec.borrow_mut().get_mut(&mon.name) {
                                    d.update(mon, &windows, overview_active);
                                }
                                if let Some(w) = widgets_rec.borrow_mut().get_mut(&mon.name) {
                                    w.sync_monitor(
                                        mon,
                                        cur_settings.dock_fixed,
                                        &cur_layout,
                                        &cur_zones,
                                        &cur_stocks,
                                        glass_rec.clone(),
                                        pixel_widgets::WidgetRenderStyle::from_settings(
                                            &cur_settings,
                                        ),
                                    );
                                    let has_focused_on_mon = focused.is_some_and(|fw| {
                                        !fw.minimized
                                            && fw.monitor == mon.name
                                            && !app_resolver::is_shell_ui_app_id(&fw.app_id)
                                    });
                                    w.set_subdued(
                                        cur_settings.widgets_subdue_when_focused
                                            && has_focused_on_mon,
                                    );
                                }
                                if let Some(n) = notches_rec.borrow().get(&mon.name) {
                                    n.update(mon, overview_active);
                                }
                            }
                        } else {
                            missing_any = true;
                        }

                        if missing_any {
                            let attempt = retry_attempts_c.get();
                            if attempt < 25 && !retry_pending_c.replace(true) {
                                retry_attempts_c.set(attempt + 1);
                                if attempt >= 5 {
                                    if let Some(ipc_live) = ipc_opt.as_ref() {
                                        ipc_live.send(CompositorCommand::RequestSnapshot);
                                    }
                                }
                                let retry_flag = Rc::clone(&retry_pending_c);
                                let slot_retry = Rc::clone(&rec_slot_inner);
                                glib::timeout_add_local_once(
                                    Duration::from_millis(80),
                                    move || {
                                        retry_flag.set(false);
                                        if let Some(cb) = slot_retry.borrow().as_ref().cloned() {
                                            cb();
                                        }
                                    },
                                );
                            }
                        } else {
                            retry_attempts_c.set(0);
                        }
                    }

                    if !rec_pending_c.get() {
                        break;
                    }
                }
                reconciling_c.set(false);
            });
            *reconcile_slot.borrow_mut() = Some(reconcile_fn);
        }
        let reconcile_monitors = reconcile_slot
            .borrow()
            .as_ref()
            .expect("reconcile_monitors initialized")
            .clone();
        let gdk_reconcile_queued = Rc::new(Cell::new(false));
        let schedule_gdk_reconcile: Rc<dyn Fn()> = {
            let queued = Rc::clone(&gdk_reconcile_queued);
            let rec = Rc::clone(&reconcile_monitors);
            Rc::new(move || {
                if queued.replace(true) {
                    return;
                }
                let q = Rc::clone(&queued);
                let r = Rc::clone(&rec);
                glib::idle_add_local_once(move || {
                    q.set(false);
                    r();
                });
            })
        };
        let watched_monitors: Rc<RefCell<Vec<glib::WeakRef<gdk::Monitor>>>> =
            Rc::new(RefCell::new(Vec::new()));
        if let Some(display) = gdk::Display::default() {
            let mons_model = display.monitors();
            for i in 0..mons_model.n_items() {
                if let Some(mon) = mons_model.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok()) {
                    attach_monitor_listeners(&mon, &watched_monitors, &schedule_gdk_reconcile);
                }
            }
            let watched_c = Rc::clone(&watched_monitors);
            let sched_c = Rc::clone(&schedule_gdk_reconcile);
            mons_model.connect_items_changed(move |model, pos, _removed, added| {
                for idx in pos..(pos + added) {
                    if let Some(mon) = model.item(idx).and_then(|o| o.downcast::<gdk::Monitor>().ok()) {
                        attach_monitor_listeners(&mon, &watched_c, &sched_c);
                    }
                }
                sched_c();
            });
        }

        let cc_cb = cc_ref.clone();
        let nc_cb = nc_ref.clone();
        let osd_cb = osd_ref.clone();
        let dlg_cb = dlg_ref.clone();
        let on_appearance_cb = on_appearance_slot.clone();
        let reconcile_cb = Rc::clone(&reconcile_monitors);

        let notif_policy = Rc::new(notifications_policy::NotificationPolicyEngine::new());
        let last_locked = Rc::new(Cell::new(false));
        let last_locked_cb = Rc::clone(&last_locked);
        let notif_policy_cb = Rc::clone(&notif_policy);
        let seen_window_ids: Rc<RefCell<std::collections::HashSet<u64>>> =
            Rc::new(RefCell::new(std::collections::HashSet::new()));
        let windows_seeded: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let seen_wins_cb = Rc::clone(&seen_window_ids);
        let wins_seeded_cb = Rc::clone(&windows_seeded);
        let ipc = IpcClient::connect_async(move |event| match event {
            CompositorEvent::Snapshot {
                monitors,
                workspaces,
                active_workspace,
                windows,
                focused_window,
                overview_active,
                locked,
                wallpaper_luma,
                appearance,
                ..
            } => {
                last_locked_cb.set(locked);
                sysinfo::set_screen_locked(locked);
                let desktop_occluded = locked
                    || (!monitors.is_empty()
                        && !overview_active
                        && monitors.iter().all(|m| {
                            m.fullscreen
                                || windows.iter().any(|w| {
                                    w.monitor == m.name
                                        && !w.minimized
                                        && w.rect.width >= m.workarea.width.saturating_sub(32)
                                        && w.rect.height >= m.workarea.height.saturating_sub(32)
                                })
                        }));
                widgets::set_desktop_occluded(desktop_occluded);
                snap_rx_cb.set(true);
                *last_win_cb.borrow_mut() = windows.clone();
                desktop_cb.set_running_windows(&windows);
                *last_mon_cb.borrow_mut() = monitors.clone();
                *last_ws_cb.borrow_mut() = workspaces.clone();
                last_active_ws_cb.set(active_workspace);
                last_foc_cb.set(focused_window);
                last_ov_cb.set(overview_active);
                luma_cb.set(wallpaper_luma);
                {
                    let mut seen = seen_wins_cb.borrow_mut();
                    if !wins_seeded_cb.get() {
                        wins_seeded_cb.set(true);
                        for w in &windows {
                            seen.insert(w.id);
                        }
                    } else {
                        let favs = settings_cb.borrow().favorite_apps.clone();
                        for w in &windows {
                            if !seen.contains(&w.id)
                                && !app_resolver::is_shell_ui_app_id(&w.app_id)
                            {
                                if let Some(rec) = app_resolver::resolve_window_record(w, &favs) {
                                    app_launcher_widget::record_app_launch(&rec.desktop_id);
                                }
                            }
                        }
                        seen.clear();
                        for w in &windows {
                            seen.insert(w.id);
                        }
                    }
                }
                screen_time::on_compositor_snapshot(
                    &windows,
                    focused_window,
                    locked,
                    &settings_cb.borrow().favorite_apps,
                );

                let (appearance_changed, cur_app, cur_auto) = {
                    let mut st = settings_cb.borrow_mut();
                    let changed = st.appearance != appearance;
                    if changed {
                        st.appearance = appearance;
                        glass_cb.ensure_loaded(st.active_wallpaper_uri(), st.blur_sigma);
                        reload_notch_blur_caches(
                            &notch_bc_cb,
                            &notch_be_cb,
                            st.active_wallpaper_uri(),
                            &notch_cfg_cb.borrow(),
                            st.high_contrast,
                        );
                    }
                    apply_css_provider(
                        &css_cb,
                        &last_css_cb,
                        &st,
                        &notch_cfg_cb.borrow(),
                        wallpaper_luma,
                    );
                    (changed, st.appearance, st.appearance_auto)
                };
                if appearance_changed {
                    for n in notches_cb.borrow().values() {
                        n.sync_appearance_state(cur_app, cur_auto);
                        n.refresh_backdrop();
                    }
                    let (cur_pill_style, cur_corner_style) = {
                        let st = settings_cb.borrow();
                        (
                            style::compute_dock_pill_style(
                                st.appearance,
                                &st.liquid_glass,
                                &st.accent_hex,
                                st.high_contrast,
                            ),
                            style::compute_panel_corner_style(
                                st.appearance,
                                &st.liquid_glass,
                                &st.matugen,
                                st.high_contrast,
                            ),
                        )
                    };
                    for p in panels_cb.borrow().values() {
                        p.set_corner_style(cur_corner_style);
                        p.refresh_backdrop();
                    }
                    for d in docks_cb.borrow().values() {
                        d.set_pill_style(cur_pill_style);
                        d.refresh_backdrop();
                    }
                    let cur_widget_style = {
                        let st = settings_cb.borrow();
                        pixel_widgets::WidgetRenderStyle::from_settings(&st)
                    };
                    for w in widgets_cb.borrow_mut().values_mut() {
                        w.set_render_style(cur_widget_style);
                        w.refresh_backdrop();
                    }
                    desktop_cb.refresh_backdrop();
                    if let Some(cc) = cc_cb.borrow().as_ref() {
                        cc.refresh_backdrop();
                    }
                    if let Some(nc) = nc_cb.borrow().as_ref() {
                        nc.refresh_backdrop();
                    }
                    if let Some(osd) = osd_cb.borrow().as_ref() {
                        osd.refresh_backdrop();
                    }
                    if let Some(dlg) = dlg_cb.borrow().as_ref() {
                        dlg.refresh_backdrop();
                    }
                }

                reconcile_cb();
            }
            CompositorEvent::NotificationAdded(mut item) => {
                let decision = notif_policy_cb.evaluate_and_record(&item, last_locked_cb.get());
                if !decision.allow {
                    if let Some(ipc_live) = ipc_cb_holder.borrow().as_ref() {
                        ipc_live.send(CompositorCommand::NotificationClosedByUser {
                            id: item.id,
                            reason: 2,
                        });
                    }
                    return;
                }
                if decision.hide_details {
                    item.body.clear();
                }
                let suppress_nc_banner = notch_cfg_cb.borrow().is_feature_enabled("notifPeek")
                    && !notches_cb.borrow().is_empty()
                    && item.urgency != 0
                    && item.urgency != 3;
                for n in notches_cb.borrow().values() {
                    n.push_notification(item.clone(), decision.show_banner);
                }
                if let Some(nc) = nc_cb.borrow().as_ref() {
                    nc.push(item, decision.show_banner && !suppress_nc_banner);
                }
            }
            CompositorEvent::NotificationClosed(id) => {
                for n in notches_cb.borrow().values() {
                    n.remove_notification(id);
                }
                if let Some(nc) = nc_cb.borrow().as_ref() {
                    nc.remove(id);
                }
            }
            CompositorEvent::Osd(ev) => {
                if matches!(ev.kind, ringo_ipc::OsdKind::Volume | ringo_ipc::OsdKind::Microphone) {
                    sysinfo::apply_osd_audio_hint(ev.kind, ev.level, ev.muted);
                }
                if let Some(osd) = osd_cb.borrow().as_ref() {
                    osd.show(&ev);
                }
            }
            CompositorEvent::PolkitPrompt(req) => {
                if let Some(dlg) = dlg_cb.borrow().as_ref() {
                    dlg.show_polkit(&req);
                }
            }
            CompositorEvent::PolkitDismissed(_) | CompositorEvent::EndSessionDismissed => {
                if let Some(dlg) = dlg_cb.borrow().as_ref() {
                    dlg.dismiss();
                }
            }
            CompositorEvent::EndSessionPrompt(req) => {
                if let Some(dlg) = dlg_cb.borrow().as_ref() {
                    dlg.show_end_session(&req);
                }
            }
            CompositorEvent::ToggleControlCenter => {
                if let Some(cc) = cc_cb.borrow().as_ref() {
                    if !cc.is_visible() {
                        if let Some(nc) = nc_cb.borrow().as_ref() {
                            nc.hide();
                        }
                        for n in notches_cb.borrow().values() {
                            n.collapse();
                        }
                    }
                    cc.toggle();
                }
            }
            CompositorEvent::ToggleNotificationCenter => {
                if let Some(nc) = nc_cb.borrow().as_ref() {
                    if !nc.is_visible() {
                        if let Some(cc) = cc_cb.borrow().as_ref() {
                            cc.hide();
                        }
                        for n in notches_cb.borrow().values() {
                            n.collapse();
                        }
                    }
                    nc.toggle();
                }
            }
            CompositorEvent::DismissChromeOverlays => {
                desktop_cb.close_menu();
                if let Some(cc) = cc_cb.borrow().as_ref() {
                    cc.hide();
                }
                if let Some(nc) = nc_cb.borrow().as_ref() {
                    nc.hide();
                }
                for n in notches_cb.borrow().values() {
                    n.collapse();
                }
            }
            CompositorEvent::ShowForceQuit => {
                if let Some(dlg) = dlg_cb.borrow().as_ref() {
                    dlg.show_force_quit(&last_win_cb.borrow());
                }
            }
            CompositorEvent::ShowSystemMenu => {
                if let Some(dlg) = dlg_cb.borrow().as_ref() {
                    let dlg_fq = dlg_cb.clone();
                    let lw_fq = last_win_cb.clone();
                    dlg.show_system_menu(Rc::new(move || {
                        if let Some(d) = dlg_fq.borrow().as_ref() {
                            d.show_force_quit(&lw_fq.borrow());
                        }
                    }));
                }
            }
            CompositorEvent::ShowKeybindings { tmux_only } => {
                if let Some(dlg) = dlg_cb.borrow().as_ref() {
                    dlg.show_keybindings(tmux_only);
                }
            }
            CompositorEvent::ShowClipboardManager => {
                if let Some(dlg) = dlg_cb.borrow().as_ref() {
                    dlg.show_clipboard_manager();
                }
            }
            CompositorEvent::ToggleTopBar => {
                let mut any_hidden = false;
                for p in panels_cb.borrow().values() {
                    any_hidden = p.toggle_user_hidden();
                }
                if let Some(osd) = osd_cb.borrow().as_ref() {
                    osd.show(&ringo_ipc::OsdEvent {
                        kind: ringo_ipc::OsdKind::Custom,
                        level: None,
                        max_level: None,
                        muted: false,
                        icon_name: Some("view-fullscreen-symbolic".into()),
                        label: Some(if any_hidden {
                            "トップバー: 非表示".into()
                        } else {
                            "トップバー: 表示".into()
                        }),
                    });
                }
            }
            CompositorEvent::ToggleAppearanceMode => {
                let next_mode = match settings_cb.borrow().appearance {
                    AppearanceMode::Dark => AppearanceMode::Light,
                    AppearanceMode::Light => AppearanceMode::Dark,
                };
                if let Some(cb) = on_appearance_cb.borrow().as_ref().cloned() {
                    cb(next_mode, false);
                }
            }
            CompositorEvent::ToggleDnd => {
                let next = sysinfo::toggle_dnd();
                if let Some(osd) = osd_cb.borrow().as_ref() {
                    osd.show(&ringo_ipc::OsdEvent {
                        kind: ringo_ipc::OsdKind::Custom,
                        level: None,
                        max_level: None,
                        muted: false,
                        icon_name: Some("weather-clear-night-symbolic".into()),
                        label: Some(if next {
                            "おやすみモード: オン".into()
                        } else {
                            "おやすみモード: オフ".into()
                        }),
                    });
                }
            }
            CompositorEvent::NotificationDismissLatest => {
                if let Some(nc) = nc_cb.borrow().as_ref() {
                    nc.dismiss_latest();
                }
            }
            CompositorEvent::NotificationDismissAll => {
                if let Some(nc) = nc_cb.borrow().as_ref() {
                    nc.dismiss_all();
                }
            }
            CompositorEvent::DockEdgeHover { monitor, active } => {
                if let Some(d) = docks_cb.borrow().get(&monitor) {
                    d.set_edge_hovered(active);
                }
            }
            CompositorEvent::CircleToSearchTrigger => {
                sysinfo::spawn_detached_app("pulsar-circle-worker", &[]);
            }
            CompositorEvent::Shutdown => {
                screen_time::flush_on_shutdown();
                app_hold_cb.borrow_mut().take();
                app_clone.quit();
            }
            _ => {}
        });

        *ipc_holder.borrow_mut() = Some(ipc.clone());
        desktop_mgr.set_ipc(ipc.clone());
        {
            let ipc_focus = ipc.clone();
            let lw_focus = last_windows.clone();
            desktop_mgr.set_widget_editor_focus_handler(Rc::new(move || {
                if let Some(win) = lw_focus
                    .borrow()
                    .iter()
                    .find(|w| app_resolver::is_shell_ui_app_id(&w.app_id))
                {
                    ipc_focus.send(CompositorCommand::FocusWindow(win.id));
                }
            }));
        }

        let ipc_app = ipc.clone();
        let settings_app = settings_state.clone();
        let luma_app = luma_state.clone();
        let css_app = css_provider.clone();
        let last_css_app = last_css.clone();
        let glass_app = glass_cache.clone();
        let panels_app = panels.clone();
        let docks_app = docks.clone();
        let widgets_app = widgets_map.clone();
        let cc_app = cc_ref.clone();
        let nc_app = nc_ref.clone();
        let osd_app = osd_ref.clone();
        let desktop_app = desktop_mgr.clone();
        let appearance_app = appearance_coord.clone();
        let notch_cfg_app = notch_config.clone();
        let notch_bc_app = notch_blur_collapsed.clone();
        let notch_be_app = notch_blur_expanded.clone();
        let notches_app = notches.clone();

        let on_appearance: Rc<dyn Fn(AppearanceMode, bool)> = Rc::new(move |mode, auto| {
            let effective = if auto {
                if ringo_ipc::is_light_now() {
                    AppearanceMode::Light
                } else {
                    AppearanceMode::Dark
                }
            } else {
                mode
            };
            let updated = {
                let mut st = settings_app.borrow_mut();
                st.appearance = effective;
                st.appearance_auto = auto;
                if st.is_dynamic_accent_active() {
                    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                        .or_else(|| {
                            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state"))
                        })
                    {
                        ringo_ipc::refresh_accent_from_state_dir(&mut st, &state_home);
                    }
                }
                st.clone()
            };
            let target_luma = if effective == AppearanceMode::Light { 0.78 } else { 0.16 };
            luma_app.set(target_luma);
            glass_app.ensure_loaded(updated.active_wallpaper_uri(), updated.blur_sigma);
            reload_notch_blur_caches(
                &notch_bc_app,
                &notch_be_app,
                updated.active_wallpaper_uri(),
                &notch_cfg_app.borrow(),
                updated.high_contrast,
            );
            apply_css_provider(
                &css_app,
                &last_css_app,
                &updated,
                &notch_cfg_app.borrow(),
                target_luma,
            );
            for n in notches_app.borrow().values() {
                n.sync_appearance_state(effective, auto);
                n.refresh_backdrop();
            }

            let dock_pill_style = style::compute_dock_pill_style(
                updated.appearance,
                &updated.liquid_glass,
                &updated.accent_hex,
                updated.high_contrast,
            );
            let panel_corner_style = style::compute_panel_corner_style(
                updated.appearance,
                &updated.liquid_glass,
                &updated.matugen,
                updated.high_contrast,
            );
            for p in panels_app.borrow().values() {
                p.set_corner_style(panel_corner_style);
                p.refresh_backdrop();
            }
            for d in docks_app.borrow().values() {
                d.set_pill_style(dock_pill_style);
                d.refresh_backdrop();
            }
            let cur_widget_style = pixel_widgets::WidgetRenderStyle::from_settings(&updated);
            for w in widgets_app.borrow_mut().values_mut() {
                w.set_render_style(cur_widget_style);
                w.refresh_backdrop();
            }
            desktop_app.set_accent_hex(&updated.accent_hex);
            desktop_app.set_widget_render_style(cur_widget_style);
            desktop_app.refresh_backdrop();
            if let Some(cc) = cc_app.borrow().as_ref() {
                cc.sync_appearance_state(effective, auto);
                cc.refresh_backdrop();
            }
            if let Some(nc) = nc_app.borrow().as_ref() {
                nc.refresh_backdrop();
            }
            if let Some(osd) = osd_app.borrow().as_ref() {
                osd.refresh_backdrop();
            }

            appearance_app.set_appearance_mode(effective, auto, &updated);
            ipc_app.send(CompositorCommand::UpdateGlassConfig(GlassConfig {
                enabled: !updated.high_contrast,
                tint_strength: updated.glass_tint,
                blur_radius: updated.blur_sigma as f32,
                corner_radius: 12.0,
                appearance: effective,
                accent_hex: updated.accent_hex,
            }));
        });
        *on_appearance_slot.borrow_mut() = Some(on_appearance.clone());

        let settings_tm = settings_state.clone();
        let cc_tm = cc_ref.clone();
        let notches_tm = notches.clone();
        let ipc_tm = ipc.clone();
        let on_tiling_mode: Rc<dyn Fn(bool)> = Rc::new(move |enabled: bool| {
            settings_tm.borrow_mut().tiling.tiling_window_mode = enabled;
            if let Some(cc) = cc_tm.borrow().as_ref() {
                cc.sync_tiling_mode(enabled);
            }
            for n in notches_tm.borrow().values() {
                n.sync_tiling_mode(enabled);
            }
            let val = if enabled { "true" } else { "false" };
            let mut cmd = std::process::Command::new("dconf");
            cmd.args([
                "write",
                "/org/ringo/shell/extensions/desktop/tiling-window-mode",
                val,
            ]);
            sysinfo::spawn_and_reap(cmd);
            ipc_tm.send(CompositorCommand::SetTilingWindowMode(enabled));
        });
        *on_tiling_mode_slot.borrow_mut() = Some(on_tiling_mode.clone());

        *cc_ref.borrow_mut() = Some(ControlCenter::new(
            app,
            glass_cache.clone(),
            ipc.clone(),
            initial_settings.appearance,
            initial_settings.appearance_auto,
            on_appearance.clone(),
            initial_settings.tiling.tiling_window_mode,
            on_tiling_mode,
        ));
        let desktop_edit_nc = desktop_mgr.clone();
        let nc_inst = NotificationCenter::new(
            app,
            glass_cache.clone(),
            ipc.clone(),
            calendar_store.clone(),
            Rc::new(move |mon| desktop_edit_nc.open_widget_editor_on_monitor(mon.as_deref())),
        );
        nc_inst.set_favorites(&initial_settings.favorite_apps);
        *nc_ref.borrow_mut() = Some(nc_inst);
        *osd_ref.borrow_mut() = Some(OsdOverlay::new(app, glass_cache.clone()));
        *dlg_ref.borrow_mut() = Some(SystemDialog::new(app, glass_cache.clone(), ipc.clone()));

        // Fallback chrome bootstrap ONLY if no IPC snapshot arrived within 1500ms
        // (avoids creating duplicate "monitor-0" layer surfaces that double workarea zones).
        {
            let app_fb = app.clone();
            let panels_fb = panels.clone();
            let docks_fb = docks.clone();
            let widgets_fb = widgets_map.clone();
            let notches_fb = notches.clone();
            let notch_cfg_fb = notch_config.clone();
            let notch_bc_fb = notch_blur_collapsed.clone();
            let notch_be_fb = notch_blur_expanded.clone();
            let cc_fb = cc_ref.clone();
            let nc_fb = nc_ref.clone();
            let osd_fb = osd_ref.clone();
            let dlg_fb = dlg_ref.clone();
            let last_win_fb = last_windows.clone();
            let last_mon_fb = last_monitors.clone();
            let primary_fb = primary_bound.clone();
            let settings_fb = settings_state.clone();
            let layout_fb = widget_layout.clone();
            let zones_fb = world_zones.clone();
            let stocks_fb = stock_symbols.clone();
            let glass_fb = glass_cache.clone();
            let desktop_fb = desktop_mgr.clone();
            let cal_fb = calendar_store.clone();
            let ipc_fb = ipc.clone();
            let on_app_fb = on_appearance_slot.clone();
            let on_tm_fb = on_tiling_mode_slot.clone();
            let snap_rx_fb = snapshot_received.clone();
            glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                if snap_rx_fb.get() || !panels_fb.borrow().is_empty() {
                    return;
                }
                if let Some(display) = gdk::Display::default() {
                    let gdk_monitors = display.monitors();
                    let cur_settings = settings_fb.borrow().clone();
                    let cur_layout = layout_fb.borrow().clone();
                    let cur_zones = zones_fb.borrow().clone();
                    let cur_stocks = stocks_fb.borrow().clone();
                    for i in 0..gdk_monitors.n_items() {
                        if let Some(mon) =
                            gdk_monitors.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok())
                        {
                            if !mon.is_valid() {
                                continue;
                            }
                            let name = mon
                                .connector()
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| format!("monitor-{i}"));
                            ensure_monitor_chrome(
                                &app_fb,
                                &mon,
                                &name,
                                i as usize,
                                i == 0,
                                None,
                                &cur_settings,
                                &cur_layout,
                                &cur_zones,
                                &cur_stocks,
                                &glass_fb,
                                &desktop_fb,
                                &cal_fb,
                                &ipc_fb,
                                &panels_fb,
                                &docks_fb,
                                &widgets_fb,
                                &notches_fb,
                                &notch_cfg_fb,
                                &notch_bc_fb,
                                &notch_be_fb,
                                &cc_fb,
                                &nc_fb,
                                &osd_fb,
                                &dlg_fb,
                                &last_win_fb,
                                &last_mon_fb,
                                &primary_fb,
                                &on_app_fb,
                                &on_tm_fb,
                            );
                        }
                    }
                }
            });
        }

        // Live dconf + Matugen palette + `~/.config/notchnux/config.json` watcher (80ms coalescing).
        let dconf_rx = spawn_dconf_watcher();
        let notch_dirty = Rc::new(Cell::new(false));
        let _notch_cfg_monitor = {
            let path = notch_config.borrow().path().to_path_buf();
            let flag = Rc::clone(&notch_dirty);
            gio::File::for_path(&path)
                .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
                .ok()
                .map(|mon| {
                    mon.connect_changed(move |_, _, _, ev| {
                        if matches!(
                            ev,
                            gio::FileMonitorEvent::Changed
                                | gio::FileMonitorEvent::Created
                                | gio::FileMonitorEvent::ChangesDoneHint
                                | gio::FileMonitorEvent::MovedIn
                                | gio::FileMonitorEvent::Renamed
                        ) {
                            flag.set(true);
                        }
                    });
                    mon
                })
        };
        let last_notch_mtime = Rc::new(Cell::new(notch_config_mtime(&notch_config.borrow())));
        let last_matugen_mtime = Rc::new(Cell::new(matugen_mtime()));
        let last_accent_mtime = Rc::new(Cell::new(accent_state_mtime()));
        let dconf_quiet_deadline: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
        let poll_ticks = Rc::new(Cell::new(0u32));

        let settings_watch = settings_state.clone();
        let luma_watch = luma_state.clone();
        let css_watch = css_provider.clone();
        let last_css_watch = last_css.clone();
        let glass_watch = glass_cache.clone();
        let panels_watch = panels.clone();
        let docks_watch = docks.clone();
        let widgets_watch = widgets_map.clone();
        let notches_watch = notches.clone();
        let notch_cfg_watch = notch_config.clone();
        let notch_bc_watch = notch_blur_collapsed.clone();
        let notch_be_watch = notch_blur_expanded.clone();
        let layout_watch = widget_layout.clone();
        let walign_watch = widget_auto_align.clone();
        let zones_watch = world_zones.clone();
        let stocks_watch = stock_symbols.clone();
        let photos_dir_watch = photos_dir.clone();
        let last_win_watch = last_windows.clone();
        let last_mon_watch = last_monitors.clone();
        let last_ov_watch = last_overview.clone();
        let cc_watch = cc_ref.clone();
        let nc_watch = nc_ref.clone();
        let osd_watch = osd_ref.clone();
        let desktop_watch = desktop_mgr.clone();
        let ipc_watch = ipc.clone();
        let appearance_watch = appearance_coord.clone();
        let on_app_watch = on_appearance.clone();
        let reconcile_watch = Rc::clone(&reconcile_monitors);

        // Closed-loop resource pressure governor (3s cadence): adapts polling rates & trims caches.
        {
            let mut governor = ringo_ipc::PressureGovernor::new();
            let desktop_pg = desktop_mgr.clone();
            glib::timeout_add_seconds_local(3, move || {
                let prev = governor.level();
                if let Some(next) = governor.update(0.0) {
                    sysinfo::set_pressure_level(next);
                    if next > prev
                        && matches!(
                            next,
                            ringo_ipc::PressureLevel::Elevated
                                | ringo_ipc::PressureLevel::Critical
                        )
                    {
                        app_resolver::trim_for_pressure(next);
                        glass::purge_base_wallpaper_cache();
                        desktop_pg.trim_thumb_cache(next);
                        glass::trim_process_heap();
                    }
                }
                glib::ControlFlow::Continue
            });
        }

        // Background bridge wakes the main context immediately (~80ms debounce) when `dconf watch` emits a change.
        let _dconf_bridge = std::thread::Builder::new()
            .name("ringo-dconf-bridge".to_string())
            .spawn(move || {
                while dconf_rx.recv().is_ok() {
                    while dconf_rx.try_recv().is_ok() {}
                    DCONF_WAKE_TRIGGER.store(true, std::sync::atomic::Ordering::Release);
                    if !DCONF_DEBOUNCE_SCHEDULED
                        .swap(true, std::sync::atomic::Ordering::AcqRel)
                    {
                        glib::MainContext::default().invoke(|| {
                            glib::timeout_add_local_once(Duration::from_millis(80), || {
                                DCONF_DEBOUNCE_SCHEDULED
                                    .store(false, std::sync::atomic::Ordering::Release);
                                let cb = DCONF_WATCH_CALLBACK
                                    .with(|c| c.borrow().as_ref().cloned());
                                if let Some(cb) = cb {
                                    cb();
                                }
                            });
                        });
                    }
                }
            });

        // Shared watch pass invoked immediately (80ms debounced) on dconf changes,
        // and on a low-frequency 2s fallback for file mtime checks (matugen/accent/notchnux).
        let run_watch_pass: Rc<dyn Fn()> = Rc::new(move || {
            let mut dirty = false;
            let dconf_event = DCONF_WAKE_TRIGGER.swap(false, std::sync::atomic::Ordering::AcqRel);
            let mut notch_event = notch_dirty.replace(false);
            if dconf_event {
                dirty = true;
                dconf_quiet_deadline.set(Some(Instant::now() + Duration::from_millis(50)));
            }
            let mut appearance_applied = false;
            while appearance_watch.done_rx().try_recv().is_ok() {
                dirty = true;
                appearance_applied = true;
                last_matugen_mtime.set(matugen_mtime());
                last_accent_mtime.set(accent_state_mtime());
            }
            let tick = poll_ticks.get().wrapping_add(1);
            poll_ticks.set(tick);
            {
                let nmt = notch_config_mtime(&notch_cfg_watch.borrow());
                if nmt != last_notch_mtime.get() {
                    last_notch_mtime.set(nmt);
                    notch_event = true;
                }
            }
            let old_weather_loc = notch_cfg_watch.borrow().weather_location();
            if notch_event {
                last_notch_mtime.set(notch_config_mtime(&notch_cfg_watch.borrow()));
                notch_cfg_watch.borrow_mut().reload();
                dirty = true;
            }
            if tick % 4 == 0 {
                let mt = matugen_mtime();
                let at = accent_state_mtime();
                if mt != last_matugen_mtime.get() || at != last_accent_mtime.get() {
                    last_matugen_mtime.set(mt);
                    last_accent_mtime.set(at);
                    dirty = true;
                }
            }
            if !dirty {
                if let Some(deadline) = dconf_quiet_deadline.get() {
                    if Instant::now() >= deadline {
                        dconf_quiet_deadline.set(None);
                        let cur = settings_watch.borrow().clone();
                        appearance_watch.sync(&cur, false);
                    }
                }
                return;
            }
            tray::reload_custom_icons();

            let old_settings = settings_watch.borrow().clone();
            let new_settings = read_ringo_settings();
            let desktop_snap = widgets::load_desktop_widgets_dconf_snapshot();
            let old_layout = layout_watch.borrow().clone();
            let new_layout = desktop_snap.layout;
            let old_auto_align = walign_watch.get();
            let new_auto_align = desktop_snap.auto_align;
            let old_zones = zones_watch.borrow().clone();
            let new_zones = desktop_snap.world_zones;
            let old_stocks = stocks_watch.borrow().clone();
            let new_stocks = desktop_snap.stock_symbols;
            let stocks_changed = new_stocks != old_stocks;
            let new_photos_dir = desktop_snap.photos_dir;
            let photos_dir_changed = new_photos_dir != *photos_dir_watch.borrow();
            if dconf_event {
                ai_quota::sync_selected_agents_from_list(desktop_snap.ai_agents.as_deref());
            }

            let settings_changed = new_settings != old_settings;
            let auto_align_changed = new_auto_align != old_auto_align;
            let old_wstyle = pixel_widgets::WidgetRenderStyle::from_settings(&old_settings);
            let new_wstyle = pixel_widgets::WidgetRenderStyle::from_settings(&new_settings);
            let new_weather_loc = notch_cfg_watch.borrow().weather_location();
            let weather_loc_changed = new_weather_loc != old_weather_loc;
            let widgets_changed = new_layout != old_layout
                || new_zones != old_zones
                || stocks_changed
                || weather_loc_changed
                || photos_dir_changed
                || new_settings.dock_fixed != old_settings.dock_fixed
                || new_wstyle.pixel_art != old_wstyle.pixel_art
                || new_settings.icon_theme != old_settings.icon_theme
                || appearance_applied;

            if let Some(deadline) = dconf_quiet_deadline.get() {
                if Instant::now() >= deadline {
                    dconf_quiet_deadline.set(None);
                    appearance_watch.sync(&new_settings, false);
                }
            }

            if !settings_changed
                && !widgets_changed
                && !auto_align_changed
                && !notch_event
                && !appearance_applied
            {
                return;
            }

            if !old_settings.appearance_auto && new_settings.appearance_auto {
                let desired = if ringo_ipc::is_light_now() {
                    AppearanceMode::Light
                } else {
                    AppearanceMode::Dark
                };
                if desired != new_settings.appearance {
                    dconf_quiet_deadline.set(None);
                    on_app_watch(desired, true);
                    return;
                }
            }

            *settings_watch.borrow_mut() = new_settings.clone();
            *layout_watch.borrow_mut() = new_layout.clone();
            walign_watch.set(new_auto_align);
            *zones_watch.borrow_mut() = new_zones.clone();
            *stocks_watch.borrow_mut() = new_stocks.clone();
            *photos_dir_watch.borrow_mut() = new_photos_dir.clone();
            if auto_align_changed {
                desktop_watch.sync_widget_auto_align(new_auto_align);
            }
            if new_wstyle != old_wstyle {
                desktop_watch.set_widget_render_style(new_wstyle);
            }
            if new_settings.widget_style != old_settings.widget_style {
                desktop_watch.sync_widget_style(&new_settings.widget_style);
            }
            if stocks_changed
                || weather_loc_changed
                || photos_dir_changed
                || new_zones != old_zones
            {
                desktop_watch.refresh_widget_editor_if_visible();
            }

            let wp_changed = glass_watch
                .ensure_loaded(new_settings.active_wallpaper_uri(), new_settings.blur_sigma);
            reload_notch_blur_caches(
                &notch_bc_watch,
                &notch_be_watch,
                new_settings.active_wallpaper_uri(),
                &notch_cfg_watch.borrow(),
                new_settings.high_contrast,
            );

            apply_css_provider(
                &css_watch,
                &last_css_watch,
                &new_settings,
                &notch_cfg_watch.borrow(),
                luma_watch.get(),
            );

            // Reconcile Notch windows (target monitor), feature flags, and panel config.
            let mons_snap = last_mon_watch.borrow().clone();
            let wins_snap = last_win_watch.borrow().clone();

            if notch_event || settings_changed {
                reconcile_watch();
                for n in notches_watch.borrow().values() {
                    n.apply_config(new_settings.high_contrast);
                }
            }

            let panel_corner_style = style::compute_panel_corner_style(
                new_settings.appearance,
                &new_settings.liquid_glass,
                &new_settings.matugen,
                new_settings.high_contrast,
            );
            for p in panels_watch.borrow().values() {
                p.set_corner_style(panel_corner_style);
                p.refresh_backdrop();
            }
            if let Some(cc) = cc_watch.borrow().as_ref() {
                cc.sync_appearance_state(new_settings.appearance, new_settings.appearance_auto);
                cc.sync_tiling_mode(new_settings.tiling.tiling_window_mode);
                cc.refresh_backdrop();
            }
            for n in notches_watch.borrow().values() {
                n.sync_appearance_state(new_settings.appearance, new_settings.appearance_auto);
                n.sync_tiling_mode(new_settings.tiling.tiling_window_mode);
                n.refresh_backdrop();
            }
            if let Some(nc) = nc_watch.borrow().as_ref() {
                nc.set_favorites(&new_settings.favorite_apps);
                nc.refresh_backdrop();
            }
            if let Some(osd) = osd_watch.borrow().as_ref() {
                osd.refresh_backdrop();
            }
            if new_settings.accent_hex != old_settings.accent_hex {
                desktop_watch.set_accent_hex(&new_settings.accent_hex);
            }
            if new_settings.icon_theme != old_settings.icon_theme || appearance_applied {
                app_resolver::invalidate_icon_texture_cache();
                if !new_settings.icon_theme.is_empty() {
                    if let Some(display) = gdk::Display::default() {
                        let settings = gtk::Settings::for_display(&display);
                        if appearance_applied && new_settings.icon_theme == old_settings.icon_theme {
                            settings.set_gtk_icon_theme_name(Some("hicolor"));
                        }
                        settings.set_gtk_icon_theme_name(Some(&new_settings.icon_theme));
                    }
                }
                desktop_watch.reload_and_render();
                let open_apps =
                    panel::build_left_bar_open_apps(&wins_snap, &new_settings.favorite_apps);
                for p in panels_watch.borrow().values() {
                    p.update_open_apps_prepared(&open_apps, &wins_snap);
                }
            }
            desktop_watch.refresh_backdrop();

            // Sync Dock visibility / fixed / favorites / icon size / magnification live.
            let dock_pill_style = style::compute_dock_pill_style(
                new_settings.appearance,
                &new_settings.liquid_glass,
                &new_settings.accent_hex,
                new_settings.high_contrast,
            );
            for (name, d) in docks_watch.borrow_mut().iter_mut() {
                d.apply_settings(
                    new_settings.favorite_apps.clone(),
                    new_settings.dock_icon_size,
                    new_settings.dock_visible,
                    new_settings.dock_fixed,
                    new_settings.effective_dock_magnify(),
                    new_settings.enable_animations,
                    dock_pill_style,
                );
                if let Some(m) = mons_snap.iter().find(|m| &m.name == name) {
                    d.update(m, &wins_snap, last_ov_watch.get());
                } else {
                    d.sync_visibility_without_monitor(last_ov_watch.get());
                }
            }

            // Rebuild or redraw Desktop Widgets on layout / dock_fixed / wallpaper / widget-style change.
            for (name, w) in widgets_watch.borrow_mut().iter_mut() {
                if widgets_changed {
                    let (mw, mh) = mons_snap
                        .iter()
                        .find(|m| &m.name == name)
                        .map(|m| (m.width, m.height))
                        .unwrap_or_else(|| w.last_dims());
                    w.populate_with_cached(
                        mw,
                        mh,
                        new_settings.dock_fixed,
                        &new_layout,
                        &new_zones,
                        &new_stocks,
                        &new_weather_loc,
                        glass_watch.clone(),
                        new_wstyle,
                        Some(&new_photos_dir),
                        Some(&new_settings.favorite_apps),
                    );
                } else if new_wstyle != old_wstyle {
                    w.set_render_style(new_wstyle);
                    if wp_changed {
                        w.refresh_backdrop();
                    }
                } else if wp_changed {
                    w.refresh_backdrop();
                }
            }

            // Notify compositor if appearance, wallpaper, blur, tint, accent, animations, high-contrast, or tiling changed.
            if wp_changed
                || new_settings.appearance != old_settings.appearance
                || (new_settings.glass_tint - old_settings.glass_tint).abs() > 1e-4
                || new_settings.accent_hex != old_settings.accent_hex
                || new_settings.matugen != old_settings.matugen
                || new_settings.blur_sigma != old_settings.blur_sigma
                || new_settings.enable_animations != old_settings.enable_animations
                || new_settings.high_contrast != old_settings.high_contrast
                || new_settings.tiling != old_settings.tiling
                || new_settings.xkb_layout != old_settings.xkb_layout
                || new_settings.xkb_model != old_settings.xkb_model
                || new_settings.touchpad != old_settings.touchpad
                || new_settings.mouse != old_settings.mouse
                || new_settings.power_button_action != old_settings.power_button_action
            {
                ipc_watch.send(CompositorCommand::UpdateGlassConfig(GlassConfig {
                    enabled: !new_settings.high_contrast,
                    tint_strength: new_settings.glass_tint,
                    blur_radius: new_settings.blur_sigma as f32,
                    corner_radius: 12.0,
                    appearance: new_settings.appearance,
                    accent_hex: new_settings.accent_hex,
                }));
            }

        });
        DCONF_WATCH_CALLBACK.with(|c| {
            *c.borrow_mut() = Some(Rc::clone(&run_watch_pass));
        });
        glib::timeout_add_local(Duration::from_millis(2000), move || {
            run_watch_pass();
            glib::ControlFlow::Continue
        });

        // Auto Light/Dark scheduler (checks every 60s when appearance-auto is enabled).
        let state_sched = settings_state;
        let on_app_sched = on_appearance;
        glib::timeout_add_seconds_local(60, move || {
            let st = state_sched.borrow().clone();
            if st.appearance_auto {
                let desired = if ringo_ipc::is_light_now() {
                    AppearanceMode::Light
                } else {
                    AppearanceMode::Dark
                };
                if desired != st.appearance {
                    on_app_sched(desired, true);
                }
            }
            glass::purge_base_wallpaper_cache();
            app_resolver::trim_idle_caches();
            glib::ControlFlow::Continue
        });
    });

    app.run_with_args(&Vec::<String>::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_preserves_dark_notch_in_light_mode() {
        let lg = LiquidGlassSettings::uniform(0.55);
        let mat = MatugenSurfaceTokens::default();
        let light = style::build_css(AppearanceMode::Light, &lg, "#ff5500", &mat, 0.85, false);
        assert!(light.contains("rgba(18,18,22, 0.550)"));
        let unblurred = style::NotchStyleConfig {
            blur: notchnux_core::config::BlurConfig {
                enabled: false,
                ..notchnux_core::config::BlurConfig::default()
            },
        };
        let light_unblurred =
            style::build_css_with_notch(AppearanceMode::Light, &lg, "#ff5500", &mat, 0.85, false, &unblurred);
        assert!(light_unblurred.contains("rgba(13, 13, 16, 0.881)"));
        assert!(light.contains("#ff5500"));
        assert!(light.contains("rgba(0, 0, 0, 0.85)"));
        assert!(light.contains("#e5e5ea"));
        assert!(light.contains("#1c1c1e"));
        let dark = style::build_css(AppearanceMode::Dark, &lg, "#0a84ff", &mat, 0.12, false);
        assert!(dark.contains(".ringo-dock-shell"));
        assert!(dark.contains("rgba(255, 255, 255, 0.95)"));
    }

    #[test]
    fn css_syncs_per_surface_liquid_glass_transparency() {
        let mut lg = LiquidGlassSettings::uniform(0.79);
        lg.dock_tint = 0.0;
        let mat = MatugenSurfaceTokens::default();
        let css_clear_dock = style::build_css(AppearanceMode::Light, &lg, "#0a84ff", &mat, 0.70, false);
        // dock_tint=0.0 -> neutral frosted [166,158,162] at 0.140 ultra-clear alpha
        assert!(css_clear_dock.contains("background-color: rgba(166, 158, 162, 0.140);"));
        // top_bar_tint=0.79 -> bar_alpha = 0.02 + 0.60 * 0.79^2 = 0.394
        assert!(css_clear_dock.contains("background-color: rgba(246, 246, 248, 0.394);"));

        lg.dock_tint = 1.0;
        let css_solid_dock = style::build_css(AppearanceMode::Light, &lg, "#0a84ff", &mat, 0.70, false);
        // dock_tint=1.0 -> 0.900 frosted glass
        assert!(css_solid_dock.contains("background-color: rgba(246, 246, 248, 0.900);"));

        // High contrast overrides glass alpha to opaque 1.000.
        let css_hc = style::build_css(AppearanceMode::Light, &lg, "#0a84ff", &mat, 0.70, true);
        assert!(css_hc.contains("background-color: rgba(246, 246, 248, 1.000);"));
    }

    #[test]
    fn css_applies_matugen_surface_tokens_when_active() {
        let lg = LiquidGlassSettings::uniform(0.79);
        let mat = MatugenSurfaceTokens {
            active: true,
            primary: Some("#904a47".into()),
            on_primary: Some("#ffffff".into()),
            surface: Some("#fff8f7".into()),
            surface_container: Some("#fceae8".into()),
            dark_primary: Some("#ffb3ae".into()),
            dark_on_primary: Some("#571e1d".into()),
        };
        let css = style::build_css(AppearanceMode::Light, &lg, "#904a47", &mat, 0.70, false);
        assert!(css.contains("#904a47"));
        assert!(css.contains("#ffb3ae"), "notch must use Matugen dark primary token");
    }

    #[test]
    fn css_includes_macos_dock_bounce_without_hardcoded_hover_magnification() {
        let lg = LiquidGlassSettings::uniform(0.55);
        let mat = MatugenSurfaceTokens::default();
        let css = style::build_css(AppearanceMode::Light, &lg, "#0a84ff", &mat, 0.70, false);
        assert!(css.contains("@keyframes ringo-dock-bounce"));
        assert!(css.contains(".ringo-dock-item.ringo-dock-bouncing"));
        assert!(css.contains(".ringo-dock-dot.ringo-dock-focused"));
        assert!(
            !css.contains("scale(1.24)"),
            "CSS must not hardcode hover magnification; scale is driven dynamically by dock-magnification-scale"
        );
    }

    #[test]
    fn css_resets_ringo_layer_background_and_radius_for_backdrop() {
        let lg = LiquidGlassSettings::uniform(0.55);
        let mat = MatugenSurfaceTokens::default();
        let css = style::build_css(AppearanceMode::Dark, &lg, "#0a84ff", &mat, 0.15, false);
        assert!(css.contains("window.ringo-layer.background:backdrop"));
        assert!(css.contains("border-radius: 0;"));
        assert!(css.contains("border-radius: 0px 0px 16px 16px;"));
        assert!(css.contains("min-width: 168px;"));
        assert!(css.contains("min-height: 31px;"));
    }

    #[test]
    fn notch_monitor_selection_respects_config() {
        assert!(notch::should_show_on_monitor("all", 0, true));
        assert!(notch::should_show_on_monitor("all", 1, false));
        assert!(notch::should_show_on_monitor("primary", 0, true));
        assert!(!notch::should_show_on_monitor("primary", 1, false));
        assert!(notch::should_show_on_monitor("1", 1, false));
        assert!(!notch::should_show_on_monitor("1", 0, true));
    }

    #[test]
    fn notch_pill_clock_formats_japanese_date_and_time() {
        use chrono::TimeZone;
        let dt = chrono::Local.with_ymd_and_hms(2026, 12, 21, 8, 5, 0).unwrap();
        assert_eq!(notch::format_pill_clock(dt, true), "21日(月)  ·  午前8:05");
        assert_eq!(notch::format_pill_clock(dt, false), "午前8:05");
        let pm = chrono::Local.with_ymd_and_hms(2026, 12, 21, 15, 42, 0).unwrap();
        assert_eq!(notch::format_pill_clock(pm, true), "21日(月)  ·  午後3:42");
    }

    #[test]
    fn notch_style_config_syncs_appearance_accent_and_blur_presets() {
        let lg = LiquidGlassSettings::uniform(0.55);
        let mat = MatugenSurfaceTokens {
            active: true,
            primary: Some("#904a47".into()),
            on_primary: Some("#ffffff".into()),
            surface: Some("#fff8f7".into()),
            surface_container: Some("#fceae8".into()),
            dark_primary: Some("#ffb3ae".into()),
            dark_on_primary: Some("#571e1d".into()),
        };

        // Legacy config with followSystemAccent=false and custom accent must be ignored.
        let legacy_dir = std::env::temp_dir().join(format!(
            "ringo-ui-notch-accent-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&legacy_dir);
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(
            legacy_dir.join("config.json"),
            r##"{"followSystemAccent": false, "accent": "#f87171", "blur": {"enabled": false}}"##,
        )
        .unwrap();
        let legacy_cfg = ConfigStore::with_dir(legacy_dir.clone());
        let _ = std::fs::remove_dir_all(&legacy_dir);

        let synced = build_notch_style_config(&legacy_cfg);
        let css_synced = style::build_css_with_notch(
            AppearanceMode::Light,
            &lg,
            "#904a47",
            &mat,
            0.70,
            false,
            &synced,
        );
        assert!(css_synced.contains("#ffb3ae"));
        assert!(!css_synced.contains("#f87171"));
        assert!(css_synced.contains("rgba(13, 13, 16, 0.881)"));
        assert!(
            css_synced.contains(".ringo-notch-badge {\n    background-color: #ffb3ae;\n    color: #571e1d;"),
            "notch badge should use Matugen dark_on_primary"
        );

        let follow = style::NotchStyleConfig {
            blur: notchnux_core::config::BlurConfig {
                enabled: false,
                ..notchnux_core::config::BlurConfig::default()
            },
        };
        let css_dark_fixed = style::build_css_with_notch(
            AppearanceMode::Dark,
            &lg,
            "#9141ac",
            &MatugenSurfaceTokens::default(),
            0.20,
            false,
            &follow,
        );
        assert!(
            css_dark_fixed.contains(".ringo-notch-badge {\n    background-color: #9141ac;\n    color: #ffffff;"),
            "dark fixed accent notch badge should use white foreground"
        );

        // All 4 blur presets apply their distinct tint/alpha cleanly.
        for preset in notchnux_core::config::BLUR_PRESETS {
            let cfg = style::NotchStyleConfig {
                blur: notchnux_core::config::BlurConfig {
                    enabled: true,
                    preset: preset.id.to_string(),
                    collapsed_radius: preset.collapsed_radius,
                    expanded_radius: preset.expanded_radius,
                },
            };
            let css_blur = style::build_css_with_notch(
                AppearanceMode::Dark,
                &lg,
                "#0a84ff",
                &mat,
                0.20,
                false,
                &cfg,
            );
            let expected = format!("rgba({}, {:.3})", preset.tint, preset.alpha);
            assert!(
                css_blur.contains(&expected),
                "preset {} expected {expected}",
                preset.id
            );
        }
    }

    #[test]
    fn notch_settings_action_opens_system_settings_menubar() {
        assert_eq!(
            notch::notch_settings_command(),
            ("nixos-system-settings", &["--panel", "menubar"][..])
        );
    }

    #[test]
    fn notch_overview_action_targets_all_workspaces_and_styles_button() {
        assert_eq!(
            notch::overview_action_meta(),
            (
                "全体ビュー",
                "view-grid-symbolic",
                "仮想デスクトップ全体ビューを開く (Super)",
            )
        );
        assert_eq!(
            notch::overview_action_command(),
            ringo_ipc::CompositorCommand::SetOverviewMode(ringo_ipc::OverviewMode::AllWorkspaces)
        );
        assert_eq!(
            notch::apps_action_meta(),
            (
                "アプリ",
                "view-app-grid-symbolic",
                "Spotlight のアプリ欄を開く",
            )
        );
        assert_eq!(
            notch::apps_action_command(),
            ringo_ipc::CompositorCommand::ToggleAppGrid
        );

        let lg = LiquidGlassSettings::uniform(0.55);
        let mat = MatugenSurfaceTokens::default();
        let css = style::build_css(AppearanceMode::Dark, &lg, "#0a84ff", &mat, 0.15, false);
        assert!(css.contains(".ringo-notch-overview-btn"));
        assert!(css.contains(".ringo-notch-apps-btn"));
        assert!(css.contains("min-width: 740px;"));
    }

    #[test]
    fn notch_tray_popover_has_high_contrast_dark_surface_in_both_modes() {
        let lg = LiquidGlassSettings::uniform(0.0);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.85, false);
            let generic_pop = style_extract(&css, "popover.ringo-menu-popover > contents,");
            assert!(
                generic_pop.contains("background-image: none;"),
                "generic menu popover must clear GTK4 light sheen gradient"
            );
            let notch_pop = style_extract(
                &css,
                ".ringo-notch-island popover.ringo-menu-popover > contents,",
            );
            assert!(notch_pop.contains("background-color: rgba(20, 21, 28, 0.96);"));
            assert!(notch_pop.contains("background-image: none;"));
            assert!(notch_pop.contains("color: rgba(248, 248, 252, 0.96);"));
            let notch_item = style_extract(
                &css,
                ".ringo-notch-island popover.ringo-menu-popover button.ringo-menu-item,",
            );
            assert!(notch_item.contains("color: rgba(248, 248, 252, 0.96);"));
            let notch_muted = style_extract(
                &css,
                ".ringo-notch-island popover.ringo-menu-popover .ringo-muted,",
            );
            assert!(notch_muted.contains("color: rgba(255, 255, 255, 0.68);"));
        }
    }

    #[test]
    fn notch_control_metric_helpers_and_thresholds() {
        let mut hist = std::collections::VecDeque::new();
        for i in 0..30 {
            notch::push_metric_sample(&mut hist, i as f64 / 10.0);
        }
        assert_eq!(hist.len(), 24);
        assert_eq!(hist.back(), Some(&1.0));
        notch::push_metric_sample(&mut hist, f64::NAN);
        assert_eq!(hist.back(), Some(&0.0));

        let accent = (0.48, 0.64, 1.0);
        assert_eq!(notch::metric_gauge_rgb(0.45, accent), accent);
        assert_eq!(notch::metric_gauge_rgb(0.75, accent), (1.0, 0.624, 0.039));
        assert_eq!(notch::metric_gauge_rgb(0.92, accent), (1.0, 0.36, 0.36));

        let (f1, c1, d1) = notch::format_gpu_gauge(Some(64.0), Some(58.0));
        assert!((f1 - 0.64).abs() < 1e-6);
        assert_eq!(c1, "64%");
        assert_eq!(d1, "58°C");
        assert_eq!(
            notch::format_gpu_gauge(Some(50.0), None),
            (0.5, "50%".to_string(), "アクティブ".to_string())
        );
        let (f3, c3, d3) = notch::format_gpu_gauge(None, Some(62.5));
        assert!((f3 - 0.5).abs() < 1e-6);
        assert_eq!(c3, "62°C");
        assert_eq!(d3, "GPU 温度");
        assert_eq!(
            notch::format_gpu_gauge(None, None),
            (0.0, "--".to_string(), "待機中".to_string())
        );

        assert_eq!(notch::format_cpu_status(12.0), "安定稼働");
        assert_eq!(notch::format_cpu_status(48.0), "処理中");
        assert_eq!(notch::format_cpu_status(88.0), "高負荷");

        assert_eq!(notch::volume_icon_name(0.80, true), "audio-volume-muted-symbolic");
        assert_eq!(notch::volume_icon_name(0.00, false), "audio-volume-muted-symbolic");
        assert_eq!(notch::volume_icon_name(0.20, false), "audio-volume-low-symbolic");
        assert_eq!(notch::volume_icon_name(0.50, false), "audio-volume-medium-symbolic");
        assert_eq!(notch::volume_icon_name(0.90, false), "audio-volume-high-symbolic");
        assert_eq!(notch::mic_icon_name(false), "audio-input-microphone-symbolic");
        assert_eq!(notch::mic_icon_name(true), "microphone-sensitivity-muted-symbolic");
    }

    #[test]
    fn notch_control_parity_css_preserves_obsidian_dark_in_both_modes() {
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.70, false);
            assert!(css.contains(".ringo-notch-ctrl-split {"));
            assert!(css.contains(".ringo-notch-cc-card {"));
            let app_choice = style_extract(&css, ".ringo-notch-island button.ringo-notch-app-choice {");
            assert!(app_choice.contains("rgba(244, 244, 248, 0.88)"));
            let app_active = style_extract(
                &css,
                ".ringo-notch-island button.ringo-notch-app-choice.active,",
            );
            assert!(app_active.contains("border: 1px solid #0a84ff;"));
            let np_btn = style_extract(&css, ".ringo-notch-island button.ringo-notch-np-btn {");
            assert!(np_btn.contains("rgba(255, 255, 255, 0.92)"));
        }
    }

    #[test]
    fn notch_control_graphical_css_preserves_dark_theme_in_light_mode() {
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.70, false);
            assert!(css.contains(".ringo-notch-metric-card {"));
            assert!(css.contains(".ringo-notch-ctrl-tile {"));
            assert!(css.contains(".ringo-notch-ctrl-circle {"));
            assert!(css.contains("scale.ringo-notch-slider trough {"));
            assert!(css.contains("scale.ringo-notch-slider highlight {"));
            let metric_title = style_extract(&css, ".ringo-notch-metric-title {");
            assert!(metric_title.contains("rgba(244, 244, 248, 0.92)"));
            let slider_hl = style_extract(&css, "scale.ringo-notch-slider highlight {");
            assert!(slider_hl.contains("background-color: #0a84ff;"));
        }
    }

    #[test]
    fn notch_calendar_weather_css_preserves_dark_theme_in_both_modes() {
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.70, false);
            assert!(css.contains(".ringo-notch-cal-weather {"));
            let temp = style_extract(&css, ".ringo-notch-weather-temp {");
            assert!(temp.contains("color: #ffffff;"));
            let meta = style_extract(&css, ".ringo-notch-weather-meta {");
            assert!(meta.contains("color: rgba(255, 255, 255, 0.72);"));
            let refresh = style_extract(&css, ".ringo-notch-island button.ringo-notch-weather-refresh {");
            assert!(refresh.contains("color: rgba(255, 255, 255, 0.68);"));
        }
    }

    #[test]
    fn notch_notification_scroll_max_height_scales_with_monitor() {
        assert_eq!(notch::notification_scroll_max_height(720.0), 420);
        assert_eq!(notch::notification_scroll_max_height(900.0), 585);
        assert_eq!(notch::notification_scroll_max_height(1080.0), 702);
        assert_eq!(notch::notification_scroll_max_height(1440.0), 780);
        assert_eq!(notch::notification_scroll_max_height(2160.0), 780);
        assert_eq!(notch::notification_scroll_max_height(480.0), 200);
        assert_eq!(notch::notification_scroll_max_height(0.0), 420);
        assert_eq!(notch::notification_scroll_max_height(f64::NAN), 420);
    }

    #[test]
    fn notch_initial_tab_is_fixed_to_calendar() {
        assert_eq!(
            notch::resolve_initial_tab(&[
                "calendar".to_string(),
                "system".to_string(),
                "notifications".to_string(),
            ]),
            "calendar"
        );
        assert_eq!(
            notch::resolve_initial_tab(&[
                "system".to_string(),
                "notifications".to_string(),
                "calendar".to_string(),
            ]),
            "calendar"
        );
        assert_eq!(
            notch::resolve_initial_tab(&[
                "notifications".to_string(),
                "system".to_string(),
                "calendar".to_string(),
            ]),
            "calendar"
        );
        assert_eq!(
            notch::resolve_initial_tab(&["system".to_string(), "notifications".to_string()]),
            "system"
        );
        assert_eq!(notch::resolve_initial_tab(&[]), "calendar");
    }

    #[test]
    fn notch_config_migrates_legacy_default_tab_order() {
        let base = std::env::temp_dir().join(format!(
            "ringo-ui-notch-tab-migration-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);

        let d5 = base.join("legacy5");
        std::fs::create_dir_all(&d5).unwrap();
        std::fs::write(
            d5.join("config.json"),
            r##"{"tabOrder": ["media", "weather", "system", "notifications", "calendar"]}"##,
        )
        .unwrap();
        let cfg5 = ConfigStore::with_dir(d5);
        assert_eq!(
            cfg5.tab_order(),
            vec![
                "calendar".to_string(),
                "system".to_string(),
                "notifications".to_string(),
            ]
        );

        let d3 = base.join("legacy3");
        std::fs::create_dir_all(&d3).unwrap();
        std::fs::write(
            d3.join("config.json"),
            r##"{"tabOrder": ["system", "notifications", "calendar"]}"##,
        )
        .unwrap();
        let cfg3 = ConfigStore::with_dir(d3);
        assert_eq!(
            cfg3.tab_order(),
            vec![
                "calendar".to_string(),
                "system".to_string(),
                "notifications".to_string(),
            ]
        );

        let d_custom = base.join("custom");
        std::fs::create_dir_all(&d_custom).unwrap();
        std::fs::write(
            d_custom.join("config.json"),
            r##"{"tabOrder": ["notifications", "calendar", "system"]}"##,
        )
        .unwrap();
        let mut cfg_custom = ConfigStore::with_dir(d_custom.clone());
        assert_eq!(
            cfg_custom.tab_order(),
            vec![
                "notifications".to_string(),
                "calendar".to_string(),
                "system".to_string(),
            ]
        );

        let explicit = vec![
            "system".to_string(),
            "notifications".to_string(),
            "calendar".to_string(),
        ];
        cfg_custom.set_tab_order(&explicit);
        let reloaded = ConfigStore::with_dir(d_custom);
        assert_eq!(reloaded.tab_order(), explicit);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn left_workspace_bar_css_matches_menu_bar_width_and_row_pills() {
        assert_eq!(panel::LEFT_BAR_WIDTH, panel::PANEL_HEIGHT);
        assert_eq!(panel::LEFT_BAR_WIDTH, 28);
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.70, false);
            let joined_rule = style_extract(&css, ".ringo-panel.has-left-bar {");
            assert!(joined_rule.contains("box-shadow: none;"));
            assert!(joined_rule.contains("transparent 48px,"));
            assert!(joined_rule.contains("background-size: 100% 1px;"));
            let bar_rule = style_extract(&css, ".ringo-left-bar {");
            assert!(bar_rule.contains("box-shadow: none;"));
            assert!(bar_rule.contains("background-size: 1px 100%;"));
            assert!(bar_rule.contains("min-width: 28px;"));
            let left_joined_rule = style_extract(&css, ".ringo-left-bar.has-top-bar {");
            assert!(left_joined_rule.contains("transparent 20px,"));
            assert!(left_joined_rule.contains("background-size: 1px 100%;"));
            let left_pill = style_extract(&css, ".ringo-left-bar-pill {");
            assert!(left_pill.contains("min-width: 5px;"));
            assert!(left_pill.contains("min-height: 10px;"));
            let left_pill_active = style_extract(
                &css,
                "button.ringo-left-bar-row-btn.active .ringo-left-bar-pill,",
            );
            assert!(left_pill_active.contains("min-width: 6px;"));
            assert!(left_pill_active.contains("min-height: 18px;"));
        }
    }

    #[test]
    fn top_bar_workspace_dots_css_matches_left_bar_and_removes_app_title() {
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.70, false);
            assert!(css.contains(".ringo-top-bar-spaces {"));
            let top_pill = style_extract(&css, ".ringo-top-bar-pill {");
            assert!(top_pill.contains("min-width: 10px;"));
            assert!(top_pill.contains("min-height: 5px;"));
            let top_pill_active = style_extract(
                &css,
                ".ringo-panel button.ringo-top-bar-space-btn.active .ringo-top-bar-pill,",
            );
            assert!(top_pill_active.contains("min-width: 18px;"));
            assert!(top_pill_active.contains("min-height: 6px;"));
            let btn_rule = style_extract(
                &css,
                ".ringo-panel button.ringo-top-bar-space-btn,",
            );
            assert!(btn_rule.contains("background-color: transparent;"));
            assert!(btn_rule.contains("padding: 0 2px;"));
            assert!(btn_rule.contains("margin: 3px 0;"));
            assert!(
                !css.contains(".ringo-app-title"),
                "Top menu bar CSS must no longer emit .ringo-app-title"
            );
        }
    }

    #[test]
    fn notch_input_region_validation_rejects_prelayout_and_accepts_allocated_bounds() {
        // Pre-allocation GTK4 CSS border+padding fallback `(0, 0, 26, 1)` must be rejected.
        assert_eq!(
            notch::compute_valid_input_rect(0, 0, 0, 0, 194, 32, (0.0, 0.0, 26.0, 1.0)),
            None
        );
        assert_eq!(
            notch::compute_valid_input_rect(200, 200, 194, 32, 194, 32, (0.0, 0.0, 26.0, 1.0)),
            None
        );
        // Normal collapsed pill bounds inside 214x42 surface.
        assert_eq!(
            notch::compute_valid_input_rect(214, 42, 194, 32, 194, 32, (10.0, 0.0, 194.0, 32.0)),
            Some((10, 0, 194, 32))
        );
        // Pre-configure frame right after expanding while window is still pill-sized.
        assert_eq!(
            notch::compute_valid_input_rect(214, 42, 194, 32, 740, 240, (10.0, 0.0, 194.0, 32.0)),
            None
        );
        // Expanded dashboard bounds inside 792x320 surface.
        assert_eq!(
            notch::compute_valid_input_rect(792, 320, 760, 300, 740, 280, (16.0, 0.0, 760.0, 300.0)),
            Some((16, 0, 760, 300))
        );
        // Narrow-monitor clamped expanded dashboard.
        assert_eq!(
            notch::compute_valid_input_rect(640, 480, 608, 300, 740, 280, (16.0, 0.0, 608.0, 300.0)),
            Some((16, 0, 608, 300))
        );
        // Fractional / negative coordinates and overhang get clamped to surface edges.
        assert_eq!(
            notch::compute_valid_input_rect(214, 42, 194, 32, 194, 32, (-1.5, -0.5, 200.0, 34.0)),
            Some((0, 0, 199, 34))
        );
        // Non-finite floats must be rejected.
        assert_eq!(
            notch::compute_valid_input_rect(214, 42, 194, 32, 194, 32, (f32::NAN, 0.0, 194.0, 32.0)),
            None
        );
        assert_eq!(
            notch::compute_valid_input_rect(214, 42, 194, 32, 194, 32, (10.0, 0.0, f32::INFINITY, 32.0)),
            None
        );
    }

    #[test]
    fn widget_dragging_css_rules_present() {
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.50, false);
            assert!(css.contains(".ringo-widget-frame.dragging {"));
            assert!(css.contains(".ringo-widget-card.dragging,"));
        }
    }

    #[test]
    fn pixel_art_widget_css_is_scoped_and_preserves_notch() {
        let lg = LiquidGlassSettings::uniform(0.73);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#9141ac", &mat, 0.60, false);
            let frame = style_extract(&css, ".ringo-widget-frame.pixel-art {");
            assert!(frame.contains("border-radius: 0;"));
            assert!(frame.contains("box-shadow: none;"));
            let card = style_extract(&css, ".ringo-widget-card.pixel-art {");
            assert!(card.contains("background-color: transparent;"));
            assert!(card.contains("border-radius: 0;"));
            assert!(css.contains(".ringo-widget-card.pixel-art.ringo-widget-calendar {"));
            assert!(css.contains(".ringo-widget-card.pixel-art.ringo-widget-weather {"));
            let notch_day = style_extract(&css, ".ringo-notch-card .ringo-widget-day {");
            assert!(notch_day.contains("color: rgba(255, 255, 255, 0.90);"));
            assert!(!notch_day.contains("border-radius: 0;"));
            let default_day = style_extract(&css, "\n.ringo-widget-day {");
            assert!(default_day.contains("border-radius: 999px;"));
        }
    }

    #[test]
    fn gdk_monitor_selection_never_misbinds_to_other_connector_during_hotplug_race() {
        // (a) Hotplug race where DP-2 is requested while only HDMI-A-1 exists in GDK -> None
        let only_other = [(true, Some("HDMI-A-1"))];
        assert_eq!(select_gdk_monitor_index(&only_other, "DP-2", 2), None);
        assert_eq!(select_gdk_monitor_index(&only_other, "DP-2", 1), None);

        // (b) Invalidated + valid same-name connector -> picks latest valid index
        let stale_and_live = [
            (false, Some("DP-2")),
            (true, Some("HDMI-A-1")),
            (true, Some("DP-2")),
        ];
        assert_eq!(select_gdk_monitor_index(&stale_and_live, "DP-2", 2), Some(2));
        // If only an invalidated DP-2 exists alongside valid HDMI-A-1, still returns None
        let only_stale = [(false, Some("DP-2")), (true, Some("HDMI-A-1"))];
        assert_eq!(select_gdk_monitor_index(&only_stale, "DP-2", 2), None);

        // (c) Single untagged (None) valid monitor with total_ipc_monitors == 1 -> Some(0)
        let single_untagged = [(true, None)];
        assert_eq!(select_gdk_monitor_index(&single_untagged, "DP-2", 1), Some(0));

        // (d) Multi-monitor (total_ipc_monitors == 2) with untagged None -> None
        assert_eq!(select_gdk_monitor_index(&single_untagged, "DP-2", 2), None);
        let multi_untagged = [(true, None), (true, Some("HDMI-A-1"))];
        assert_eq!(select_gdk_monitor_index(&multi_untagged, "DP-2", 2), None);
    }

    #[test]
    fn left_bar_open_apps_css_rules_and_dimensions_fit_28px_bar() {
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.70, false);
            assert!(css.contains(".ringo-left-bar-apps-scroll"));
            assert!(css.contains(".ringo-left-bar-apps {"));
            let btn_rule = style_extract(&css, "button.ringo-left-bar-app-btn {");
            assert!(btn_rule.contains("min-width: 22px;"));
            assert!(btn_rule.contains("min-height: 22px;"));
            assert!(btn_rule.contains("padding: 2px;"));
            assert!(btn_rule.contains("border-radius: 6px;"));
            let focused_rule = style_extract(&css, "button.ringo-left-bar-app-btn.focused,");
            assert!(focused_rule.contains("box-shadow: inset 2px 0 0 #0a84ff;"));
            let min_rule = style_extract(&css, "button.ringo-left-bar-app-btn.minimized {");
            assert!(min_rule.contains("opacity: 0.55;"));
            assert!(22 + 2 * 2 <= panel::LEFT_BAR_WIDTH);
        }
    }
}

#[cfg(test)]
fn style_extract<'a>(css: &'a str, header: &str) -> &'a str {
    let start = css.find(header).unwrap_or_else(|| panic!("missing {header}"));
    let end = css[start..]
        .find('}')
        .map(|i| start + i + 1)
        .unwrap_or(css.len());
    &css[start..end]
}
