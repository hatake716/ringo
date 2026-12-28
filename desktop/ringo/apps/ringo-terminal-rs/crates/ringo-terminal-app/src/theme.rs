//! Live Ringo Appearance, Accent Color, and Liquid Glass Coordinator.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use gio::prelude::*;
use ringo_common::schemas;
use ringo_term_config::config::{default_config_home, default_state_home};
use ringo_term_config::{
    build_fixed_bundle, load_active_accent_bundle, render_gtk_css, resolve_theme,
    AccentPaletteBundle, Config, TerminalPalette,
};

const SCHEMA_DIR_ENV: &str = "RINGO_DESKTOP_SCHEMA_DIR";
const LIQUID_GLASS_SCHEMA_DIR_ENV: &str = "RINGO_LIQUID_GLASS_SCHEMA_DIR";
const LIQUID_GLASS_KEY: &str = "application-tint-strength";
const BASE_STYLE_CSS: &str = include_str!("style.css");

pub struct ThemeCoordinator {
    pub config: RefCell<Config>,
    pub bundle: RefCell<AccentPaletteBundle>,
    pub dark: Cell<bool>,
    pub glass_tint: Cell<f64>,
    accent_provider: gtk::CssProvider,
    glass_provider: gtk::CssProvider,
    base_provider: gtk::CssProvider,
    listeners: RefCell<Vec<Box<dyn Fn(&TerminalPalette, &Config, f64)>>>,
    _monitors: RefCell<Vec<gio::FileMonitor>>,
    _desktop_settings: RefCell<Option<gio::Settings>>,
    _liquid_glass_settings: RefCell<Option<gio::Settings>>,
    _interface_settings: RefCell<Option<gio::Settings>>,
}

fn sanitize_tint(tint: f64) -> f64 {
    if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        0.5
    }
}

pub fn resolve_initial_glass_tint(
    desktop_val: Option<(f64, bool)>,
    lg_val: Option<(f64, bool)>,
) -> f64 {
    let raw = match (desktop_val, lg_val) {
        (Some((_, false)), Some((lv, true))) => lv,
        (Some((dv, true)), Some((_, false))) => dv,
        (_, Some((lv, _))) => lv,
        (Some((dv, _)), None) => dv,
        (None, None) => 0.5,
    };
    sanitize_tint(raw)
}

fn lookup_settings_in_dir(dir: &Path, schema_id: &str, key: &str) -> Option<gio::Settings> {
    let default = gio::SettingsSchemaSource::default();
    let source = gio::SettingsSchemaSource::from_directory(dir, default.as_ref(), false).ok()?;
    let schema = source.lookup(schema_id, true)?;
    if !schema.has_key(key) {
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

fn find_schema_settings(schema_id: &str, key: &str) -> Option<gio::Settings> {
    let default = gio::SettingsSchemaSource::default();
    let mut source = default.clone();
    let dir = std::env::var(SCHEMA_DIR_ENV).unwrap_or_default();
    if !dir.is_empty() {
        if let Ok(custom) = gio::SettingsSchemaSource::from_directory(&dir, default.as_ref(), false)
        {
            source = Some(custom);
        }
    }
    let schema = source.as_ref()?.lookup(schema_id, true)?;
    if !schema.has_key(key) {
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

fn find_liquid_glass_settings() -> Option<gio::Settings> {
    let dir = std::env::var(LIQUID_GLASS_SCHEMA_DIR_ENV).unwrap_or_default();
    if !dir.is_empty() {
        if let Some(s) = lookup_settings_in_dir(Path::new(&dir), schemas::LIQUID_GLASS, LIQUID_GLASS_KEY) {
            return Some(s);
        }
    }
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    for root in dirs {
        let schema_dir = root
            .join("gnome-shell")
            .join("extensions")
            .join(schemas::LIQUID_GLASS_UUID)
            .join("schemas");
        if schema_dir.is_dir() {
            if let Some(s) = lookup_settings_in_dir(&schema_dir, schemas::LIQUID_GLASS, LIQUID_GLASS_KEY) {
                return Some(s);
            }
        }
    }
    let default = gio::SettingsSchemaSource::default()?;
    let schema = default.lookup(schemas::LIQUID_GLASS, true)?;
    if !schema.has_key(LIQUID_GLASS_KEY) {
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

fn detect_dark_mode(_display: &gdk::Display, iface: Option<&gio::Settings>) -> bool {
    if let Some(s) = iface {
        let cs = s.string("color-scheme");
        if cs == "prefer-dark" {
            return true;
        }
        if cs == "prefer-light" {
            return false;
        }
    }
    adw::StyleManager::default().is_dark()
}

fn compute_effective_palette(
    config: &Config,
    bundle: &AccentPaletteBundle,
    dark: bool,
) -> TerminalPalette {
    let mut p = bundle.for_mode(dark).clone();

    if !config.ringo_accent_sync {
        if let Some(ref theme_spec) = config.theme {
            if let Some(t) = resolve_theme(theme_spec, dark, &default_config_home()) {
                p.background = t.background;
                p.foreground = t.foreground;
                p.cursor_color = t.cursor_color;
                p.cursor_text = t.cursor_text;
                p.selection_background = t.selection_background;
                p.selection_foreground = t.selection_foreground;
                p.palette = t.palette;
            }
        }
    }

    if let Some(c) = config.background { p.background = c; }
    if let Some(c) = config.foreground { p.foreground = c; }
    if let Some(c) = config.cursor_color { p.cursor_color = c; }
    if let Some(c) = config.cursor_text { p.cursor_text = c; }
    if let Some(c) = config.selection_background { p.selection_background = c; }
    if let Some(c) = config.selection_foreground { p.selection_foreground = c; }
    for (i, ov) in config.palette.iter().enumerate() {
        if let Some(c) = ov {
            p.palette[i] = *c;
        }
    }
    if let Some(c) = config.split_divider_color {
        p.split_divider = c;
    }
    p
}

fn chrome_alphas(tint: f64, cfg: &Config) -> (f64, f64, f64) {
    let synced = cfg.cli_background_opacity_override.is_none()
        && cfg.ringo_glass_tint_sync
        && cfg.background_opacity < 0.999;
    if synced {
        let t = sanitize_tint(tint);
        let header_a = (0.42 + 0.55 * t).clamp(0.35, 0.97);
        let sidebar_a = (0.40 + 0.56 * t).clamp(0.35, 0.96);
        let overlay_a = (0.55 + 0.41 * t).clamp(0.45, 0.96);
        (header_a, sidebar_a, overlay_a)
    } else {
        let base = cfg
            .cli_background_opacity_override
            .unwrap_or(cfg.background_opacity)
            .clamp(0.1, 1.0);
        if base >= 0.999 {
            (1.0, 1.0, 1.0)
        } else {
            (
                (base + 0.04).clamp(0.35, 0.98),
                (base + 0.02).clamp(0.35, 0.98),
                (base + 0.12).clamp(0.55, 0.98),
            )
        }
    }
}

pub fn glass_chrome_css(tint: f64, cfg: &Config, bundle: &AccentPaletteBundle) -> String {
    let (header_a, sidebar_a, overlay_a) = chrome_alphas(tint, cfg);
    let light_pal = compute_effective_palette(cfg, bundle, false);
    let dark_pal = compute_effective_palette(cfg, bundle, true);

    let l_bg = light_pal.background;
    let l_side = l_bg.mix_black(0.03);
    let d_bg = dark_pal.background;
    let d_side = d_bg.mix_white(0.03);

    let divider_light = light_pal.split_divider.hex();
    let divider_dark = dark_pal.split_divider.hex();

    format!(
        "/* Liquid Glass chrome tint */\n\
         window.ringo-terminal-window headerbar.ringo-term-header,\n\
         window.ringo-terminal-window headerbar.ringo-term-header:backdrop,\n\
         window.ringo-terminal-window .ringo-term-tabbar,\n\
         window.ringo-terminal-window .ringo-term-tabbar:backdrop {{\n\
           background-color: rgba({}, {}, {}, {header_a:.3});\n\
           background-image: none;\n\
           box-shadow: none;\n\
         }}\n\
         window.ringo-terminal-window button.ringo-term-tab-btn,\n\
         window.ringo-terminal-window button.ringo-term-tab-btn:hover,\n\
         window.ringo-terminal-window button.ringo-term-tab-btn:active {{\n\
           background-color: transparent;\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
           padding: 0 4px;\n\
           min-height: 22px;\n\
         }}\n\
         window.ringo-terminal-window button.ringo-term-tab-close {{\n\
           min-width: 20px;\n\
           min-height: 20px;\n\
           padding: 0;\n\
           border-radius: 9999px;\n\
           background-color: transparent;\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
         }}\n\
         window.ringo-terminal-window button.ringo-term-tab-close:hover {{\n\
           background-color: rgba(0, 0, 0, 0.12);\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
         }}\n\
         window.ringo-terminal-window button.ringo-term-tab-close:active {{\n\
           background-color: rgba(0, 0, 0, 0.20);\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
         }}\n\
         window.ringo-terminal-window .ringo-term-sidebar {{\n\
           background-color: rgba({}, {}, {}, {sidebar_a:.3});\n\
         }}\n\
         window.ringo-terminal-window .ringo-term-searchbar,\n\
         window.ringo-terminal-window .ringo-term-inspector {{\n\
           background-color: rgba({}, {}, {}, {overlay_a:.3});\n\
         }}\n\
         window.ringo-terminal-window paned > separator {{\n\
           background-color: {divider_light};\n\
         }}\n\
         @media (prefers-color-scheme: dark) {{\n\
           window.ringo-terminal-window headerbar.ringo-term-header,\n\
           window.ringo-terminal-window headerbar.ringo-term-header:backdrop,\n\
           window.ringo-terminal-window .ringo-term-tabbar,\n\
           window.ringo-terminal-window .ringo-term-tabbar:backdrop {{\n\
             background-color: rgba({}, {}, {}, {header_a:.3});\n\
             background-image: none;\n\
             box-shadow: none;\n\
           }}\n\
           window.ringo-terminal-window button.ringo-term-tab-close:hover {{\n\
             background-color: rgba(255, 255, 255, 0.16);\n\
           }}\n\
           window.ringo-terminal-window button.ringo-term-tab-close:active {{\n\
             background-color: rgba(255, 255, 255, 0.24);\n\
           }}\n\
           window.ringo-terminal-window .ringo-term-sidebar {{\n\
             background-color: rgba({}, {}, {}, {sidebar_a:.3});\n\
           }}\n\
           window.ringo-terminal-window .ringo-term-searchbar,\n\
           window.ringo-terminal-window .ringo-term-inspector {{\n\
             background-color: rgba({}, {}, {}, {overlay_a:.3});\n\
           }}\n\
           window.ringo-terminal-window paned > separator {{\n\
             background-color: {divider_dark};\n\
           }}\n\
         }}\n",
        l_bg.r, l_bg.g, l_bg.b,
        l_side.r, l_side.g, l_side.b,
        l_bg.r, l_bg.g, l_bg.b,
        d_bg.r, d_bg.g, d_bg.b,
        d_side.r, d_side.g, d_side.b,
        d_bg.r, d_bg.g, d_bg.b,
    )
}

pub fn sample_glass_css() -> String {
    let cfg = Config::default();
    let bundle = build_fixed_bundle("blue", "#6ea6ec", "#3584e4");
    glass_chrome_css(0.5, &cfg, &bundle)
}

impl ThemeCoordinator {
    pub fn new(display: &gdk::Display, initial_cfg: Config) -> Rc<Self> {
        let iface = find_schema_settings(schemas::INTERFACE, "color-scheme");
        let desktop = find_schema_settings(schemas::DESKTOP, "glass-tint");
        let liquid_glass = find_liquid_glass_settings();
        let fallback_accent = iface
            .as_ref()
            .filter(|s| s.settings_schema().is_some_and(|sc| sc.has_key("accent-color")))
            .map(|s| s.string("accent-color").to_string());
        let dark = detect_dark_mode(display, iface.as_ref());
        let desktop_val = desktop
            .as_ref()
            .map(|s| (s.double("glass-tint"), s.user_value("glass-tint").is_some()));
        let lg_val = liquid_glass.as_ref().map(|s| {
            (
                s.double(LIQUID_GLASS_KEY),
                s.user_value(LIQUID_GLASS_KEY).is_some(),
            )
        });
        let glass_tint = resolve_initial_glass_tint(desktop_val, lg_val);

        let bundle = load_active_accent_bundle(&default_state_home(), fallback_accent.as_deref());

        let base_provider = gtk::CssProvider::new();
        base_provider.load_from_string(BASE_STYLE_CSS);
        let accent_provider = gtk::CssProvider::new();
        let glass_provider = gtk::CssProvider::new();

        let gtk_settings = gtk::Settings::for_display(display);
        for prov in [&base_provider, &accent_provider, &glass_provider] {
            gtk_settings
                .bind_property("gtk-interface-color-scheme", prov, "prefers-color-scheme")
                .sync_create()
                .build();
        }
        gtk::style_context_add_provider_for_display(
            display,
            &accent_provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        gtk::style_context_add_provider_for_display(
            display,
            &base_provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        gtk::style_context_add_provider_for_display(
            display,
            &glass_provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
        );

        let coord = Rc::new(Self {
            config: RefCell::new(initial_cfg),
            bundle: RefCell::new(bundle),
            dark: Cell::new(dark),
            glass_tint: Cell::new(glass_tint),
            accent_provider,
            glass_provider,
            base_provider,
            listeners: RefCell::new(Vec::new()),
            _monitors: RefCell::new(Vec::new()),
            _desktop_settings: RefCell::new(desktop),
            _liquid_glass_settings: RefCell::new(liquid_glass),
            _interface_settings: RefCell::new(iface),
        });

        coord.apply_css();
        coord.install_watchers(display);
        coord
    }

    pub fn effective_palette(&self) -> TerminalPalette {
        compute_effective_palette(&self.config.borrow(), &self.bundle.borrow(), self.dark.get())
    }

    pub fn on_change<F: Fn(&TerminalPalette, &Config, f64) + 'static>(&self, cb: F) {
        self.listeners.borrow_mut().push(Box::new(cb));
    }

    fn apply_css(&self) {
        let cfg = self.config.borrow();
        let b = self.bundle.borrow();
        let accent_css = render_gtk_css(&b);
        self.accent_provider.load_from_string(&accent_css);
        let glass_css = glass_chrome_css(self.glass_tint.get(), &cfg, &b);
        self.glass_provider.load_from_string(&glass_css);
        let _ = &self.base_provider;
    }

    fn notify(&self) {
        let cfg = self.config.borrow();
        let pal = compute_effective_palette(&cfg, &self.bundle.borrow(), self.dark.get());
        let tint = self.glass_tint.get();
        for cb in self.listeners.borrow().iter() {
            cb(&pal, &cfg, tint);
        }
    }

    pub fn update_glass_tint(&self, raw: f64) {
        let clamped = sanitize_tint(raw);
        if (self.glass_tint.get() - clamped).abs() < 1e-6 {
            return;
        }
        self.glass_tint.set(clamped);
        self.apply_css();
        self.notify();
    }

    pub fn reload_accent(&self, display: &gdk::Display) {
        let fallback_accent = self
            ._interface_settings
            .borrow()
            .as_ref()
            .filter(|s| s.settings_schema().is_some_and(|sc| sc.has_key("accent-color")))
            .map(|s| s.string("accent-color").to_string());
        let dark = detect_dark_mode(display, self._interface_settings.borrow().as_ref());
        self.dark.set(dark);
        let next = load_active_accent_bundle(&default_state_home(), fallback_accent.as_deref());
        *self.bundle.borrow_mut() = next;
        self.apply_css();
        self.notify();
    }

    pub fn reload_config_and_accent(&self, display: &gdk::Display, cli_overrides: &[(String, String)]) {
        let cfg = Config::load_default(cli_overrides);
        *self.config.borrow_mut() = cfg;
        self.reload_accent(display);
    }

    fn install_watchers(self: &Rc<Self>, display: &gdk::Display) {
        // Watch GSettings interface changes (color-scheme, accent-color)
        if let Some(ref iface) = *self._interface_settings.borrow() {
            let weak = Rc::downgrade(self);
            let disp = display.clone();
            iface.connect_changed(None, move |_, key| {
                if matches!(key, "color-scheme" | "accent-color") {
                    if let Some(c) = weak.upgrade() {
                        c.reload_accent(&disp);
                    }
                }
            });
            let _ = iface.string("color-scheme");
        }

        // Watch GSettings glass-tint
        if let Some(ref desktop) = *self._desktop_settings.borrow() {
            let weak = Rc::downgrade(self);
            desktop.connect_changed(Some("glass-tint"), move |s, _| {
                if let Some(c) = weak.upgrade() {
                    c.update_glass_tint(s.double("glass-tint"));
                }
            });
            let _ = desktop.double("glass-tint");
        }

        // Watch GSettings liquid-glass application-tint-strength
        if let Some(ref lg) = *self._liquid_glass_settings.borrow() {
            let weak = Rc::downgrade(self);
            lg.connect_changed(Some(LIQUID_GLASS_KEY), move |s, _| {
                if let Some(c) = weak.upgrade() {
                    c.update_glass_tint(s.double(LIQUID_GLASS_KEY));
                }
            });
            let _ = lg.double(LIQUID_GLASS_KEY);
        }

        // Watch ~/.local/state/ringo-appearance-apply/ for accent.json & matugen-palette.json
        let state_dir = ringo_common::state::appearance_state_dir(&default_state_home());
        let cfg_home = default_config_home();
        let watch_dirs = [
            state_dir,
            cfg_home.join("gtk-4.0"),
            cfg_home.join("ringo-terminal"),
        ];

        for dir in watch_dirs {
            if !dir.exists() {
                continue;
            }
            let gdir = gio::File::for_path(&dir);
            let Ok(mon) = gdir.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) else {
                continue;
            };
            let weak = Rc::downgrade(self);
            let disp = display.clone();
            mon.connect_changed(move |_, file, other, event| {
                if !matches!(
                    event,
                    gio::FileMonitorEvent::ChangesDoneHint
                        | gio::FileMonitorEvent::Created
                        | gio::FileMonitorEvent::MovedIn
                        | gio::FileMonitorEvent::Renamed
                        | gio::FileMonitorEvent::Changed
                        | gio::FileMonitorEvent::Deleted
                ) {
                    return;
                }
                let matches_file = |f: &gio::File| {
                    matches!(
                        f.basename().and_then(|b| b.to_str().map(str::to_string)).as_deref(),
                        Some(
                            "accent.json"
                                | "matugen-palette.json"
                                | "matugen-colors.css"
                                | "config"
                                | "ringo-accent.conf"
                        )
                    )
                };
                if matches_file(file) || other.is_some_and(matches_file) {
                    if let Some(c) = weak.upgrade() {
                        c.reload_config_and_accent(&disp, &[]);
                    }
                }
            });
            self._monitors.borrow_mut().push(mon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_initial_glass_tint_prefers_user_value_and_clamps() {
        assert!((resolve_initial_glass_tint(None, None) - 0.5).abs() < 1e-6);
        assert!(
            (resolve_initial_glass_tint(Some((0.73, false)), Some((0.40, true))) - 0.40).abs()
                < 1e-6
        );
        assert!(
            (resolve_initial_glass_tint(Some((0.25, true)), Some((0.73, false))) - 0.25).abs()
                < 1e-6
        );
        assert!(
            (resolve_initial_glass_tint(Some((0.30, true)), Some((0.64, true))) - 0.64).abs()
                < 1e-6
        );
        assert!((resolve_initial_glass_tint(Some((0.42, false)), None) - 0.42).abs() < 1e-6);
        assert!((resolve_initial_glass_tint(None, Some((-0.5, true))) - 0.0).abs() < 1e-6);
        assert!((resolve_initial_glass_tint(None, Some((1.8, true))) - 1.0).abs() < 1e-6);
        assert!((resolve_initial_glass_tint(None, Some((f64::NAN, true))) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn glass_chrome_css_scales_and_respects_opaque_and_unsynced_configs() {
        let bundle = build_fixed_bundle("blue", "#6ea6ec", "#3584e4");
        let mut cfg = Config::default();

        let css_0 = glass_chrome_css(0.0, &cfg, &bundle);
        assert!(css_0.contains("0.420)"));
        assert!(css_0.contains("0.400)"));
        assert!(css_0.contains("0.550)"));

        let css_64 = glass_chrome_css(0.64, &cfg, &bundle);
        assert!(css_64.contains("0.772)"));
        assert!(css_64.contains("0.758)"));
        assert!(css_64.contains("0.812)"));

        let css_100 = glass_chrome_css(1.0, &cfg, &bundle);
        assert!(css_100.contains("0.970)"));
        assert!(css_100.contains("0.960)"));

        // Explicit opaque config overrides glass-tint.
        cfg.background_opacity = 1.0;
        let css_opaque = glass_chrome_css(0.0, &cfg, &bundle);
        assert!(css_opaque.contains("1.000)"));

        // Unsynced config uses background_opacity.
        cfg.background_opacity = 0.70;
        cfg.ringo_glass_tint_sync = false;
        let css_unsynced = glass_chrome_css(0.0, &cfg, &bundle);
        assert!(css_unsynced.contains("0.740)"));
        assert!(css_unsynced.contains("0.720)"));
        assert!(css_unsynced.contains("0.820)"));

        // CLI override beats synced glass-tint.
        cfg.ringo_glass_tint_sync = true;
        cfg.cli_background_opacity_override = Some(0.50);
        let css_cli = glass_chrome_css(1.0, &cfg, &bundle);
        assert!(css_cli.contains("0.540)"));
        assert!(css_cli.contains("0.520)"));
        assert!(css_cli.contains("0.620)"));

        if gtk::init().is_ok() {
            for css in [css_0, css_64, css_100, css_opaque, css_unsynced, css_cli] {
                let errs = Rc::new(RefCell::new(Vec::new()));
                let prov = gtk::CssProvider::new();
                let errs_cb = Rc::clone(&errs);
                prov.connect_parsing_error(move |_, section, err| {
                    errs_cb.borrow_mut().push(format!(
                        "line {}: {}",
                        section.start_location().lines() + 1,
                        err.message()
                    ));
                });
                prov.load_from_string(&css);
                assert!(
                    errs.borrow().is_empty(),
                    "CSS parse errors: {:?}",
                    errs.borrow()
                );
            }
        }
    }
}
