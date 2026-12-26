//! Live Ringo Appearance, Accent Color, and Liquid Glass Coordinator.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gio::prelude::*;
use ringo_common::schemas;
use ringo_term_config::config::{default_config_home, default_state_home};
use ringo_term_config::{
    load_active_accent_bundle, render_gtk_css, resolve_theme, AccentPaletteBundle, Config,
    TerminalPalette,
};

const SCHEMA_DIR_ENV: &str = "RINGO_DESKTOP_SCHEMA_DIR";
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
    _interface_settings: RefCell<Option<gio::Settings>>,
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

fn glass_chrome_css(tint: f64, divider_light: &str, divider_dark: &str) -> String {
    let t = if tint.is_finite() { tint.clamp(0.0, 1.0) } else { 0.5 };
    let light_a = (0.62 + 0.35 * t).clamp(0.55, 0.97);
    let dark_a = (0.72 + 0.25 * t).clamp(0.65, 0.97);
    let sidebar_light_a = (0.68 + 0.28 * t).clamp(0.60, 0.96);
    let sidebar_dark_a = (0.70 + 0.26 * t).clamp(0.62, 0.96);
    format!(
        "/* Liquid Glass chrome tint */\n\
         .ringo-term-header,\n\
         .ringo-term-tabbar {{\n\
           background-color: rgba(246, 246, 248, {light_a:.3});\n\
         }}\n\
         button.ringo-term-tab-btn,\n\
         button.ringo-term-tab-btn:hover,\n\
         button.ringo-term-tab-btn:active {{\n\
           background-color: transparent;\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
           padding: 0 4px;\n\
           min-height: 22px;\n\
         }}\n\
         button.ringo-term-tab-close {{\n\
           min-width: 20px;\n\
           min-height: 20px;\n\
           padding: 0;\n\
           border-radius: 9999px;\n\
           background-color: transparent;\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
         }}\n\
         button.ringo-term-tab-close:hover {{\n\
           background-color: rgba(0, 0, 0, 0.12);\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
         }}\n\
         button.ringo-term-tab-close:active {{\n\
           background-color: rgba(0, 0, 0, 0.20);\n\
           background-image: none;\n\
           border-color: transparent;\n\
           box-shadow: none;\n\
         }}\n\
         .ringo-term-sidebar {{\n\
           background-color: rgba(242, 242, 246, {sidebar_light_a:.3});\n\
         }}\n\
         paned > separator {{\n\
           background-color: {divider_light};\n\
         }}\n\
         @media (prefers-color-scheme: dark) {{\n\
           .ringo-term-header,\n\
           .ringo-term-tabbar {{\n\
             background-color: rgba(30, 32, 42, {dark_a:.3});\n\
           }}\n\
           button.ringo-term-tab-close:hover {{\n\
             background-color: rgba(255, 255, 255, 0.16);\n\
           }}\n\
           button.ringo-term-tab-close:active {{\n\
             background-color: rgba(255, 255, 255, 0.24);\n\
           }}\n\
           .ringo-term-sidebar {{\n\
             background-color: rgba(26, 28, 38, {sidebar_dark_a:.3});\n\
           }}\n\
           paned > separator {{\n\
             background-color: {divider_dark};\n\
           }}\n\
         }}\n"
    )
}

pub fn sample_glass_css() -> String {
    glass_chrome_css(0.5, "#336699", "#6699cc")
}

impl ThemeCoordinator {
    pub fn new(display: &gdk::Display, initial_cfg: Config) -> Rc<Self> {
        let iface = find_schema_settings(schemas::INTERFACE, "color-scheme");
        let desktop = find_schema_settings(schemas::DESKTOP, "glass-tint");
        let fallback_accent = iface
            .as_ref()
            .filter(|s| s.settings_schema().is_some_and(|sc| sc.has_key("accent-color")))
            .map(|s| s.string("accent-color").to_string());
        let dark = detect_dark_mode(display, iface.as_ref());
        let glass_tint = desktop
            .as_ref()
            .map(|s| s.double("glass-tint"))
            .unwrap_or(0.5);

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
            &base_provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        gtk::style_context_add_provider_for_display(
            display,
            &accent_provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        gtk::style_context_add_provider_for_display(
            display,
            &glass_provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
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
        let b = self.bundle.borrow();
        let accent_css = render_gtk_css(&b);
        self.accent_provider.load_from_string(&accent_css);
        let glass_css = glass_chrome_css(
            self.glass_tint.get(),
            &b.light.split_divider.hex(),
            &b.dark.split_divider.hex(),
        );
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
                    c.glass_tint.set(s.double("glass-tint"));
                    c.apply_css();
                    c.notify();
                }
            });
            let _ = desktop.double("glass-tint");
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
