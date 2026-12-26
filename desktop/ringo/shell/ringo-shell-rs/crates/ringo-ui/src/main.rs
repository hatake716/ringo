//! `ringo-shell-ui` — Pure-Rust GTK4 + `gtk4-layer-shell` macOS Liquid Glass desktop chrome
//! for `ringo-shell`, with real-time `dconf watch` + Matugen palette synchronization.

mod appearance;
mod app_resolver;
mod desktop;
mod dock;
mod glass;
mod global_menu;
mod ipc_client;
mod notch;
mod notifications_policy;
mod overlays;
mod panel;
mod style;
mod sysinfo;
mod tray;
mod widgets;

use gtk::prelude::*;
use gtk4_layer_shell::LayerShell;
use ringo_ipc::{
    read_ringo_settings, AppearanceMode, CompositorCommand, CompositorEvent, GlassConfig,
    LiquidGlassSettings, MatugenSurfaceTokens, MonitorSnapshot, RingoSettingsSnapshot,
    WindowSnapshot,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use desktop::DesktopManager;
use dock::DockWindow;
use glass::GlassBackdropCache;
use ipc_client::IpcClient;
use notch::NotchWindow;
use notchnux_core::config::ConfigStore;
use overlays::{ControlCenter, NotificationCenter, OsdOverlay, OverlayToggleAction, SystemDialog};
use panel::PanelWindow;
use widgets::{load_widget_auto_align, load_widget_layout, load_world_zones, WidgetItem, WidgetsWindow};

fn build_notch_style_config(cfg: &ConfigStore) -> style::NotchStyleConfig {
    style::NotchStyleConfig { blur: cfg.blur() }
}

fn apply_css_provider(
    provider: &gtk::CssProvider,
    last_css: &RefCell<String>,
    settings: &RingoSettingsSnapshot,
    notch_cfg: &ConfigStore,
    luma: f64,
) {
    let notch_style = build_notch_style_config(notch_cfg);
    let css = style::build_css_with_notch(
        settings.appearance,
        &settings.liquid_glass,
        &settings.accent_hex,
        &settings.matugen,
        luma,
        settings.high_contrast,
        &notch_style,
    );
    let mut prev = last_css.borrow_mut();
    if *prev != css {
        provider.load_from_string(&css);
        *prev = css;
    }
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
    let c = collapsed.ensure_loaded(wp_uri, blur.collapsed_radius);
    let e = expanded.ensure_loaded(wp_uri, blur.expanded_radius);
    c || e
}

fn gdk_monitor_index(display: &gdk::Display, name: &str, fallback_idx: usize) -> usize {
    let list = display.monitors();
    for i in 0..list.n_items() {
        if let Some(m) = list
            .item(i)
            .and_then(|o| o.downcast::<gdk::Monitor>().ok())
        {
            if m.connector().as_deref() == Some(name) {
                return i as usize;
            }
        }
    }
    fallback_idx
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
            let Ok(mut child) = Command::new("dconf")
                .args(["watch", "/"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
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
        .and_then(|d| {
            let mons = d.monitors();
            (0..mons.n_items())
                .filter_map(|i| mons.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok()))
                .find(|gm| gm.connector().as_deref() == Some(name))
        })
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
    glass_cache: &GlassBackdropCache,
    desktop_mgr: &DesktopManager,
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
    primary_bound: &Rc<RefCell<Option<(String, i32, i32)>>>,
) {
    let geo = mon.geometry();
    let mon_w = mon_snap.map(|m| m.width).unwrap_or_else(|| geo.width().max(1280));
    let mon_h = mon_snap.map(|m| m.height).unwrap_or_else(|| geo.height().max(720));

    if !widgets_map.borrow().contains_key(name) {
        let w = WidgetsWindow::new(
            app,
            mon,
            name.to_string(),
            monitor_index,
            mon_snap,
            widget_layout,
            world_zones,
            settings.dock_fixed,
            glass_cache.clone(),
            desktop_mgr.clone(),
        );
        widgets_map.borrow_mut().insert(name.to_string(), w);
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
            is_primary,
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
    if want_notch && !notches.borrow().contains_key(name) {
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
        let desired = (name.to_string(), mon_w, mon_h);
        let need_bind = primary_bound.borrow().as_ref() != Some(&desired);
        if need_bind {
            if let Some(nc) = nc_ref.borrow().as_ref() {
                nc.set_banner_monitor(mon, mon_w, mon_h);
            }
            if let Some(osd) = osd_ref.borrow().as_ref() {
                osd.set_monitor(mon, mon_w, mon_h);
            }
            if let Some(dlg) = dlg_ref.borrow().as_ref() {
                dlg.set_monitor(mon, mon_w, mon_h);
            }
            *primary_bound.borrow_mut() = Some(desired);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--notch-prefs") {
        let code = notchnux_prefs::run_standalone_app();
        std::process::exit(i32::from(code.value()));
    }
    let mut desktop_smoke = false;
    for a in &args {
        match a.as_str() {
            "--desktop-smoke-test" => desktop_smoke = true,
            "--help" | "-h" => {
                println!(
                    "ringo-shell-ui {} — GTK4 layer-shell macOS Liquid Glass chrome for ringo-shell\n\n\
                     OPTIONS:\n\
                       --notch-prefs  Open the standalone Notch Settings window\n\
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
                    light.contains(".ringo-ctx-menu") && light.contains(".ringo-desktop-icon"),
                    "desktop context menu and icon CSS must be generated"
                );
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
            let desktop_mgr = DesktopManager::new(
                app,
                glass_cache.clone(),
                Rc::new(|_, _| {}),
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

                    let _w = WidgetsWindow::new(
                        app,
                        mon,
                        "DP-2".to_string(),
                        0,
                        None,
                        &load_widget_layout(),
                        &load_world_zones(),
                        true,
                        glass_cache.clone(),
                        desktop_mgr.clone(),
                    );
                    desktop_mgr.run_gtk_smoke_check(mon);

                    // Verify Menu Bar measures 32px tall and Left Workspace Bar measures 32px wide.
                    let noop_ipc = IpcClient::noop();
                    let (panel_ipc, panel_rx) = IpcClient::capturing();
                    let panel = PanelWindow::new(
                        app,
                        mon,
                        "DP-2".to_string(),
                        false,
                        None,
                        glass_cache.clone(),
                        panel_ipc,
                        Rc::new(|| {}),
                        Rc::new(|| {}),
                        Rc::new(|| {}),
                        Rc::new(|| {}),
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
                    panel.window.set_visible(false);
                    panel.window.destroy();

                    // Verify Notch collapsed pill fits authentic NotchNux bounds (<= 52px tall)
                    // and shrinks back cleanly after expand -> overview click collapse.
                    let smoke_cfg = Rc::new(RefCell::new(ConfigStore::new()));
                    let (notch_ipc, notch_rx) = IpcClient::capturing();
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
                    );
                    let (_nmin, nnat) = notch.window.preferred_size();
                    assert!(
                        nnat.width() >= 224 && nnat.width() <= 340,
                        "Collapsed Notch width must be pill-sized (224..=340px), got {}px",
                        nnat.width()
                    );
                    assert!(
                        nnat.height() >= 34 && nnat.height() <= 52,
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
                        "Spotlight Apps action must sit immediately to the left of the Notch tabs (Media)"
                    );
                    let (_emin, enat) = notch.window.preferred_size();
                    assert!(
                        enat.width() >= 760 && enat.height() > 100,
                        "Expanded Notch must expand to dashboard (>= 760x100), got {}x{}",
                        enat.width(),
                        enat.height()
                    );
                    notch.switch_to_tab_for_test("system");
                    let (_smin, enat_sys) = notch.window.preferred_size();
                    assert!(
                        enat_sys.width() >= 760 && enat_sys.height() >= 180,
                        "Graphical Notch Control tab must measure >= 760x180, got {}x{}",
                        enat_sys.width(),
                        enat_sys.height()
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
                        cnat.width() <= 340 && cnat.height() <= 52,
                        "Notch must shrink back to pill after collapse, got {}x{}",
                        cnat.width(),
                        cnat.height()
                    );
                    notch.window.set_visible(false);
                    notch.window.destroy();

                    // Verify standalone Notch Preferences window constructs cleanly without panics.
                    let _ = adw::init();
                    notchnux_prefs::init_prefs_i18n(None);
                    let prefs_win = adw::PreferencesWindow::builder()
                        .title("Notch Settings Smoke Test")
                        .build();
                    notchnux_prefs::fill_preferences_window(&prefs_win);
                    prefs_win.destroy();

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
                    gtk::style_context_remove_provider_for_display(&display, &smoke_provider);
                    if multi_mon_verified {
                        println!("ringo-shell-ui desktop-smoke-test OK (0 CSS errors, panel 32px, notch pill/expand/collapse, menus, dock fit & multi-monitor CC/NC verified)");
                    } else {
                        println!("ringo-shell-ui desktop-smoke-test OK (0 CSS errors, panel 32px, notch pill/expand/collapse, menus & dock fit verified)");
                    }
                }
            }
            let app_q = app.clone();
            glib::idle_add_local_once(move || app_q.quit());
            return;
        }

        sysinfo::start_poller();
        tray::ensure_watcher_started();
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
        let last_css: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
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
        let widget_layout: Rc<RefCell<Vec<WidgetItem>>> = Rc::new(RefCell::new(load_widget_layout()));
        let widget_auto_align: Rc<Cell<bool>> = Rc::new(Cell::new(load_widget_auto_align()));
        let world_zones: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(load_world_zones()));
        let last_windows: Rc<RefCell<Vec<WindowSnapshot>>> = Rc::new(RefCell::new(Vec::new()));
        let last_monitors: Rc<RefCell<Vec<MonitorSnapshot>>> = Rc::new(RefCell::new(Vec::new()));
        let last_overview: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let settings_state: Rc<RefCell<RingoSettingsSnapshot>> =
            Rc::new(RefCell::new(initial_settings.clone()));
        let luma_state: Rc<Cell<f64>> = Rc::new(Cell::new(initial_luma));

        let desktop_mgr = {
            let wl_upd = widget_layout.clone();
            let wz_upd = world_zones.clone();
            let wm_upd = widgets_map.clone();
            let lm_upd = last_monitors.clone();
            let st_upd = settings_state.clone();
            let gc_upd = glass_cache.clone();
            DesktopManager::new(
                app,
                glass_cache.clone(),
                Rc::new(move |new_layout, new_zones| {
                    *wl_upd.borrow_mut() = new_layout.clone();
                    *wz_upd.borrow_mut() = new_zones.clone();
                    let mons = lm_upd.borrow().clone();
                    let dock_fixed = st_upd.borrow().dock_fixed;
                    for (name, w) in wm_upd.borrow_mut().iter_mut() {
                        let (mw, mh) = mons
                            .iter()
                            .find(|m| &m.name == name)
                            .map(|m| (m.width, m.height))
                            .unwrap_or_else(|| w.last_dims());
                        w.populate(mw, mh, dock_fixed, &new_layout, &new_zones, gc_upd.clone());
                    }
                }),
            )
        };
        desktop_mgr.set_accent_hex(&initial_settings.accent_hex);
        let desktop_cb = desktop_mgr.clone();

        let ipc_holder: Rc<RefCell<Option<IpcClient>>> = Rc::new(RefCell::new(None));
        let ipc_cb_holder = ipc_holder.clone();
        let app_clone = app.clone();
        let panels_cb = panels.clone();
        let docks_cb = docks.clone();
        let widgets_cb = widgets_map.clone();
        let notches_cb = notches.clone();
        let notch_cfg_cb = notch_config.clone();
        let notch_bc_cb = notch_blur_collapsed.clone();
        let notch_be_cb = notch_blur_expanded.clone();
        let wlayout_cb = widget_layout.clone();
        let wzones_cb = world_zones.clone();
        let last_win_cb = last_windows.clone();
        let last_mon_cb = last_monitors.clone();
        let last_ov_cb = last_overview.clone();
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
        let primary_bound: Rc<RefCell<Option<(String, i32, i32)>>> = Rc::new(RefCell::new(None));

        let cc_cb = cc_ref.clone();
        let nc_cb = nc_ref.clone();
        let osd_cb = osd_ref.clone();
        let dlg_cb = dlg_ref.clone();
        let on_appearance_cb = on_appearance_slot.clone();
        let primary_bound_cb = primary_bound.clone();

        let notif_policy = Rc::new(notifications_policy::NotificationPolicyEngine::new());
        let last_locked = Rc::new(Cell::new(false));
        let last_locked_cb = Rc::clone(&last_locked);
        let notif_policy_cb = Rc::clone(&notif_policy);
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
                *last_win_cb.borrow_mut() = windows.clone();
                *last_mon_cb.borrow_mut() = monitors.clone();
                last_ov_cb.set(overview_active);
                luma_cb.set(wallpaper_luma);

                let appearance_changed = {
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
                    changed
                };
                if appearance_changed {
                    for n in notches_cb.borrow().values() {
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
                    for w in widgets_cb.borrow().values() {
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

                let cur_settings = settings_cb.borrow().clone();
                let cur_layout = wlayout_cb.borrow().clone();
                let cur_zones = wzones_cb.borrow().clone();
                let focused = focused_window.and_then(|id| windows.iter().find(|w| w.id == id));

                let alive_names: Vec<String> = monitors.iter().map(|m| m.name.clone()).collect();
                panels_cb.borrow_mut().retain(|k, p| {
                    if alive_names.contains(k) {
                        true
                    } else {
                        p.window.set_visible(false);
                        p.window.destroy();
                        false
                    }
                });
                docks_cb.borrow_mut().retain(|k, d| {
                    if alive_names.contains(k) {
                        true
                    } else {
                        d.window.set_visible(false);
                        d.window.destroy();
                        false
                    }
                });
                widgets_cb.borrow_mut().retain(|k, w| {
                    if alive_names.contains(k) {
                        true
                    } else {
                        desktop_cb.detach_monitor(k);
                        w.window.set_visible(false);
                        w.window.destroy();
                        false
                    }
                });
                notches_cb.borrow_mut().retain(|k, n| {
                    if alive_names.contains(k) {
                        true
                    } else {
                        n.window.set_visible(false);
                        n.window.destroy();
                        false
                    }
                });

                if let Some(cc) = cc_cb.borrow().as_ref() {
                    if cc
                        .monitor_name()
                        .is_some_and(|n| !alive_names.contains(&n))
                    {
                        cc.hide();
                        cc.clear_monitor();
                    }
                }
                if let Some(nc) = nc_cb.borrow().as_ref() {
                    if nc
                        .monitor_name()
                        .is_some_and(|n| !alive_names.contains(&n))
                    {
                        nc.hide();
                        nc.clear_monitor();
                    }
                }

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

                // Order monitors deterministically: primary first, then secondaries.
                // Monitor index uses GDK `display.monitors()` order to match `notchnux-prefs`.
                let mut ordered_mons: Vec<&MonitorSnapshot> = monitors.iter().collect();
                ordered_mons.sort_by_key(|m| if m.primary { 0 } else { 1 });

                let (hide_panel, reclaim_space, hide_date_menu, top_scroll) = {
                    let c = notch_cfg_cb.borrow();
                    (
                        c.is_feature_enabled("hidePanel"),
                        c.is_feature_enabled("reclaimSpace"),
                        c.is_feature_enabled("hideShellDateMenu"),
                        c.is_feature_enabled("topScroll"),
                    )
                };

                if let Some(display) = gdk::Display::default() {
                    let gdk_monitors = display.monitors();
                    for (fallback_idx, mon) in ordered_mons.into_iter().enumerate() {
                        let gdk_mon = (0..gdk_monitors.n_items())
                            .filter_map(|i| gdk_monitors.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok()))
                            .find(|gm| gm.connector().as_deref() == Some(mon.name.as_str()))
                            .or_else(|| gdk_monitors.item(0).and_then(|o| o.downcast::<gdk::Monitor>().ok()));
                        let mon_idx = gdk_monitor_index(&display, &mon.name, fallback_idx);
                        if let (Some(gdk_mon), Some(ipc_live)) = (gdk_mon, ipc_cb_holder.borrow().as_ref()) {
                            ensure_monitor_chrome(
                                &app_clone,
                                &gdk_mon,
                                &mon.name,
                                mon_idx,
                                mon.primary,
                                Some(mon),
                                &cur_settings,
                                &cur_layout,
                                &cur_zones,
                                &glass_cb,
                                &desktop_cb,
                                ipc_live,
                                &panels_cb,
                                &docks_cb,
                                &widgets_cb,
                                &notches_cb,
                                &notch_cfg_cb,
                                &notch_bc_cb,
                                &notch_be_cb,
                                &cc_cb,
                                &nc_cb,
                                &osd_cb,
                                &dlg_cb,
                                &last_win_cb,
                                &last_mon_cb,
                                &primary_bound_cb,
                            );
                        }
                        if let Some(p) = panels_cb.borrow().get(&mon.name) {
                            p.apply_notch_panel_config(
                                hide_panel,
                                reclaim_space,
                                hide_date_menu,
                                top_scroll,
                                Some(mon),
                                overview_active,
                            );
                            p.update_workspace_rows(row_count, active_row);
                            p.update(
                                mon,
                                focused,
                                cur_settings.appearance,
                                cur_settings.liquid_glass.top_bar_tint,
                            );
                        }
                        if let Some(d) = docks_cb.borrow_mut().get_mut(&mon.name) {
                            d.update(mon, &windows, overview_active);
                        }
                        if let Some(w) = widgets_cb.borrow_mut().get_mut(&mon.name) {
                            w.sync_monitor(
                                mon,
                                cur_settings.dock_fixed,
                                &cur_layout,
                                &cur_zones,
                                glass_cb.clone(),
                            );
                            let has_focused_on_mon = focused
                                .is_some_and(|fw| !fw.minimized && fw.monitor == mon.name);
                            w.set_subdued(
                                cur_settings.widgets_subdue_when_focused && has_focused_on_mon,
                            );
                        }
                        if let Some(n) = notches_cb.borrow().get(&mon.name) {
                            n.update(mon, overview_active);
                        }
                    }
                }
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
                app_clone.quit();
            }
            _ => {}
        });

        *ipc_holder.borrow_mut() = Some(ipc.clone());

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
            for w in widgets_app.borrow().values() {
                w.refresh_backdrop();
            }
            desktop_app.set_accent_hex(&updated.accent_hex);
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
        let ipc_tm = ipc.clone();
        let on_tiling_mode: Rc<dyn Fn(bool)> = Rc::new(move |enabled: bool| {
            settings_tm.borrow_mut().tiling.tiling_window_mode = enabled;
            if let Some(cc) = cc_tm.borrow().as_ref() {
                cc.sync_tiling_mode(enabled);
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
            let glass_fb = glass_cache.clone();
            let desktop_fb = desktop_mgr.clone();
            let ipc_fb = ipc.clone();
            glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                if !panels_fb.borrow().is_empty() {
                    return;
                }
                if let Some(display) = gdk::Display::default() {
                    let gdk_monitors = display.monitors();
                    let cur_settings = settings_fb.borrow().clone();
                    let cur_layout = layout_fb.borrow().clone();
                    let cur_zones = zones_fb.borrow().clone();
                    for i in 0..gdk_monitors.n_items() {
                        if let Some(mon) =
                            gdk_monitors.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok())
                        {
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
                                &glass_fb,
                                &desktop_fb,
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

        let app_watch = app.clone();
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
        let last_win_watch = last_windows.clone();
        let last_mon_watch = last_monitors.clone();
        let last_ov_watch = last_overview.clone();
        let cc_watch = cc_ref.clone();
        let nc_watch = nc_ref.clone();
        let osd_watch = osd_ref.clone();
        let dlg_watch = dlg_ref.clone();
        let primary_bound_watch = primary_bound.clone();
        let desktop_watch = desktop_mgr.clone();
        let ipc_watch = ipc.clone();
        let appearance_watch = appearance_coord.clone();
        let on_app_watch = on_appearance.clone();

        glib::timeout_add_local(Duration::from_millis(250), move || {
            let mut dirty = false;
            let mut dconf_event = false;
            let mut notch_event = notch_dirty.replace(false);
            while dconf_rx.try_recv().is_ok() {
                dirty = true;
                dconf_event = true;
            }
            if dconf_event {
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
                return glib::ControlFlow::Continue;
            }
            tray::reload_custom_icons();

            let old_settings = settings_watch.borrow().clone();
            let new_settings = read_ringo_settings();
            let old_layout = layout_watch.borrow().clone();
            let new_layout = load_widget_layout();
            let old_auto_align = walign_watch.get();
            let new_auto_align = load_widget_auto_align();
            let old_zones = zones_watch.borrow().clone();
            let new_zones = load_world_zones();

            let settings_changed = new_settings != old_settings;
            let auto_align_changed = new_auto_align != old_auto_align;
            let widgets_changed = new_layout != old_layout
                || new_zones != old_zones
                || new_settings.dock_fixed != old_settings.dock_fixed;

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
                return glib::ControlFlow::Continue;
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
                    return glib::ControlFlow::Continue;
                }
            }

            *settings_watch.borrow_mut() = new_settings.clone();
            *layout_watch.borrow_mut() = new_layout.clone();
            walign_watch.set(new_auto_align);
            *zones_watch.borrow_mut() = new_zones.clone();
            if auto_align_changed {
                desktop_watch.sync_widget_auto_align(new_auto_align);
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
            let ov_now = last_ov_watch.get();

            if notch_event || settings_changed {
                if let Some(display) = gdk::Display::default() {
                    let gdk_monitors = display.monitors();
                    let mut ordered_mons: Vec<MonitorSnapshot> = mons_snap.clone();
                    ordered_mons.sort_by_key(|m| if m.primary { 0 } else { 1 });
                    for (fallback_idx, mon) in ordered_mons.iter().enumerate() {
                        let gdk_mon = (0..gdk_monitors.n_items())
                            .filter_map(|i| gdk_monitors.item(i).and_then(|o| o.downcast::<gdk::Monitor>().ok()))
                            .find(|gm| gm.connector().as_deref() == Some(mon.name.as_str()))
                            .or_else(|| gdk_monitors.item(0).and_then(|o| o.downcast::<gdk::Monitor>().ok()));
                        let mon_idx = gdk_monitor_index(&display, &mon.name, fallback_idx);
                        if let Some(gdk_mon) = gdk_mon {
                            ensure_monitor_chrome(
                                &app_watch,
                                &gdk_mon,
                                &mon.name,
                                mon_idx,
                                mon.primary,
                                Some(mon),
                                &new_settings,
                                &new_layout,
                                &new_zones,
                                &glass_watch,
                                &desktop_watch,
                                &ipc_watch,
                                &panels_watch,
                                &docks_watch,
                                &widgets_watch,
                                &notches_watch,
                                &notch_cfg_watch,
                                &notch_bc_watch,
                                &notch_be_watch,
                                &cc_watch,
                                &nc_watch,
                                &osd_watch,
                                &dlg_watch,
                                &last_win_watch,
                                &last_mon_watch,
                                &primary_bound_watch,
                            );
                        }
                    }
                }
                let (hide_panel, reclaim_space, hide_date_menu, top_scroll) = {
                    let c = notch_cfg_watch.borrow();
                    (
                        c.is_feature_enabled("hidePanel"),
                        c.is_feature_enabled("reclaimSpace"),
                        c.is_feature_enabled("hideShellDateMenu"),
                        c.is_feature_enabled("topScroll"),
                    )
                };
                for (name, p) in panels_watch.borrow().iter() {
                    let m_opt = mons_snap.iter().find(|m| &m.name == name);
                    p.apply_notch_panel_config(
                        hide_panel,
                        reclaim_space,
                        hide_date_menu,
                        top_scroll,
                        m_opt,
                        ov_now,
                    );
                }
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

            // Rebuild or redraw Desktop Widgets on layout / dock_fixed / wallpaper change.
            for (name, w) in widgets_watch.borrow_mut().iter_mut() {
                if widgets_changed {
                    let (mw, mh) = mons_snap
                        .iter()
                        .find(|m| &m.name == name)
                        .map(|m| (m.width, m.height))
                        .unwrap_or_else(|| w.last_dims());
                    w.populate(
                        mw,
                        mh,
                        new_settings.dock_fixed,
                        &new_layout,
                        &new_zones,
                        glass_watch.clone(),
                    );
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
        assert!(css.contains("border-radius: 0px 0px 22px 22px;"));
        assert!(css.contains("min-width: 224px;"));
        assert!(css.contains("min-height: 34px;"));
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
        assert!(css.contains("min-width: 784px;"));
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
    fn left_workspace_bar_css_matches_menu_bar_width_and_row_pills() {
        assert_eq!(panel::LEFT_BAR_WIDTH, panel::PANEL_HEIGHT);
        assert_eq!(panel::LEFT_BAR_WIDTH, 32);
        let lg = LiquidGlassSettings::uniform(0.65);
        let mat = MatugenSurfaceTokens::default();
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = style::build_css(mode, &lg, "#0a84ff", &mat, 0.70, false);
            let joined_rule = style_extract(&css, ".ringo-panel.has-left-bar {");
            assert!(joined_rule.contains("box-shadow: none;"));
            assert!(joined_rule.contains("transparent 52px,"));
            assert!(joined_rule.contains("background-size: 100% 1px;"));
            let bar_rule = style_extract(&css, ".ringo-left-bar {");
            assert!(bar_rule.contains("box-shadow: none;"));
            assert!(bar_rule.contains("background-size: 1px 100%;"));
            assert!(bar_rule.contains("min-width: 32px;"));
            let left_joined_rule = style_extract(&css, ".ringo-left-bar.has-top-bar {");
            assert!(left_joined_rule.contains("transparent 20px,"));
            assert!(left_joined_rule.contains("background-size: 1px 100%;"));
            assert!(css.contains(".ringo-left-bar-pill {"));
            assert!(css.contains(".ringo-left-bar-pill.active {"));
        }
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
