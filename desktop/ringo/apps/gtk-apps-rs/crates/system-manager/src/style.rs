//! Scoped macOS Tahoe stylesheet & Liquid Glass tint provider for system-manager.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;

pub const ICON_SVG: &[u8] = include_bytes!("icon.svg");
pub const STYLE_CSS: &str = include_str!("style.css");

const LIQUID_GLASS_SCHEMA: &str = "org.ringo.shell.extensions.liquid-glass";
const LIQUID_GLASS_KEY: &str = "menu-tint-strength";
const LIQUID_GLASS_UUID: &str = "liquid-glass@ringo.local";

fn pct(base: f64, span: f64, t: f64) -> f64 {
    ((base + span * t) * 10.0).round() / 10.0
}

/// Build a lightweight CSS snippet that tunes sidebar, canvas, and dialog translucency
/// via `menu-tint-strength` / `glass-tint` while preserving active theme / Matugen hues.
pub fn glass_tint_css(tint: f64) -> String {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        glass::DEFAULT_TINT
    };
    let light_sidebar = pct(62.0, 35.0, t);
    let light_sidebar_backdrop = pct(66.0, 32.0, t);
    let light_sidebar_over = pct(88.0, 10.0, t);
    let light_canvas = pct(72.0, 26.0, t);
    let light_dialog = pct(88.0, 10.0, t);

    let dark_sidebar = pct(75.0, 22.0, t);
    let dark_sidebar_backdrop = pct(79.0, 19.0, t);
    let dark_sidebar_over = pct(90.0, 8.0, t);
    let dark_canvas = pct(80.0, 18.0, t);
    let dark_dialog = pct(90.0, 8.0, t);

    format!(
        "/* Liquid Glass surface tint (t={t:.2}) */\n\
         window.system-manager,\n\
         .system-manager,\n\
         window.system-manager-dialog,\n\
         .system-manager-dialog {{\n\
           --sm-sidebar: color-mix(in srgb, var(--window-bg-color, #f2f2f6) {light_sidebar:.1}%, transparent);\n\
           --sm-sidebar-backdrop: color-mix(in srgb, var(--window-bg-color, #f2f2f6) {light_sidebar_backdrop:.1}%, transparent);\n\
           --sm-sidebar-over: color-mix(in srgb, var(--window-bg-color, #f2f2f6) {light_sidebar_over:.1}%, transparent);\n\
           --sm-canvas: color-mix(in srgb, var(--view-bg-color, #ffffff) {light_canvas:.1}%, transparent);\n\
           --sm-dialog-bg: color-mix(in srgb, var(--window-bg-color, #f5f5f7) {light_dialog:.1}%, transparent);\n\
         }}\n\
         @media (prefers-color-scheme: dark) {{\n\
           window.system-manager,\n\
           .system-manager,\n\
           window.system-manager-dialog,\n\
           .system-manager-dialog {{\n\
             --sm-sidebar: color-mix(in srgb, var(--window-bg-color, #262932) {dark_sidebar:.1}%, transparent);\n\
             --sm-sidebar-backdrop: color-mix(in srgb, var(--window-bg-color, #262932) {dark_sidebar_backdrop:.1}%, transparent);\n\
             --sm-sidebar-over: color-mix(in srgb, var(--window-bg-color, #262932) {dark_sidebar_over:.1}%, transparent);\n\
             --sm-canvas: color-mix(in srgb, var(--view-bg-color, #14161c) {dark_canvas:.1}%, transparent);\n\
             --sm-dialog-bg: color-mix(in srgb, var(--window-bg-color, #181a20) {dark_dialog:.1}%, transparent);\n\
           }}\n\
         }}\n"
    )
}

fn find_liquid_glass_settings() -> Option<gio::Settings> {
    let default = gio::SettingsSchemaSource::default();
    if let Some(schema) = default
        .as_ref()
        .and_then(|s| s.lookup(LIQUID_GLASS_SCHEMA, true))
        .filter(|s| s.has_key(LIQUID_GLASS_KEY))
    {
        return Some(gio::Settings::new_full(
            &schema,
            None::<&gio::SettingsBackend>,
            None,
        ));
    }

    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    for root in dirs {
        let schema_dir = root
            .join("gnome-shell")
            .join("extensions")
            .join(LIQUID_GLASS_UUID)
            .join("schemas");
        if !schema_dir.is_dir() {
            continue;
        }
        if let Ok(source) =
            gio::SettingsSchemaSource::from_directory(&schema_dir, default.as_ref(), false)
        {
            if let Some(schema) = source
                .lookup(LIQUID_GLASS_SCHEMA, false)
                .filter(|s| s.has_key(LIQUID_GLASS_KEY))
            {
                return Some(gio::Settings::new_full(
                    &schema,
                    None::<&gio::SettingsBackend>,
                    None,
                ));
            }
        }
    }
    None
}

struct StyleRuntime {
    _base_provider: gtk::CssProvider,
    _tint_provider: gtk::CssProvider,
    scale_provider: gtk::CssProvider,
    last_scale_css: String,
    _handles: Vec<gio::Settings>,
}

thread_local! {
    static STYLE_RUNTIMES: RefCell<HashMap<usize, StyleRuntime>> = RefCell::new(HashMap::new());
}

pub fn install_styles(display: &gtk::gdk::Display) {
    let key = display.as_ptr() as usize;
    if STYLE_RUNTIMES.with(|m| m.borrow().contains_key(&key)) {
        return;
    }

    let base_provider = gtk::CssProvider::new();
    glass::bind_color_scheme(display, &base_provider);
    base_provider.load_from_string(STYLE_CSS);
    gtk::style_context_add_provider_for_display(
        display,
        &base_provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );

    let tint_provider = gtk::CssProvider::new();
    glass::bind_color_scheme(display, &tint_provider);

    let last_css = Rc::new(RefCell::new(String::new()));
    let apply_tint = {
        let tint_provider = tint_provider.clone();
        let last_css = Rc::clone(&last_css);
        move |tint: f64| {
            let css = glass_tint_css(tint);
            let mut guard = last_css.borrow_mut();
            if *guard == css {
                return;
            }
            tint_provider.load_from_string(&css);
            *guard = css;
        }
    };

    let liquid_glass = find_liquid_glass_settings();
    let desktop = glass::find_settings("system-manager");

    let initial_tint = liquid_glass
        .as_ref()
        .map(|s| s.double(LIQUID_GLASS_KEY))
        .or_else(|| desktop.as_ref().map(|s| s.double(glass::KEY)))
        .unwrap_or(glass::DEFAULT_TINT);
    apply_tint(initial_tint);

    let mut handles = Vec::new();
    if let Some(lg) = liquid_glass {
        let apply_cb = apply_tint.clone();
        lg.connect_changed(Some(LIQUID_GLASS_KEY), move |s, _| {
            apply_cb(s.double(LIQUID_GLASS_KEY));
        });
        let _ = lg.double(LIQUID_GLASS_KEY);
        handles.push(lg);
    }
    if let Some(ds) = desktop {
        let apply_cb = apply_tint;
        ds.connect_changed(Some(glass::KEY), move |s, _| {
            apply_cb(s.double(glass::KEY));
        });
        let _ = ds.double(glass::KEY);
        handles.push(ds);
    }

    gtk::style_context_add_provider_for_display(
        display,
        &tint_provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
    );

    let scale_provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        display,
        &scale_provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 3,
    );

    STYLE_RUNTIMES.with(|m| {
        m.borrow_mut().insert(
            key,
            StyleRuntime {
                _base_provider: base_provider,
                _tint_provider: tint_provider,
                scale_provider,
                last_scale_css: String::new(),
                _handles: handles,
            },
        );
    });
}

/// Apply proportional scale CSS overrides for `display` at `STYLE_PROVIDER_PRIORITY_USER + 3`.
pub fn apply_scale(display: &gtk::gdk::Display, scale: f64) {
    let clamped = if scale.is_finite() {
        scale.clamp(crate::scale::MIN_SCALE, crate::scale::MAX_SCALE)
    } else {
        crate::scale::MAX_SCALE
    };
    let css = if (clamped - crate::scale::MAX_SCALE).abs() < 1e-6 {
        String::new()
    } else {
        crate::scale::scale_css(clamped)
    };
    let key = display.as_ptr() as usize;
    STYLE_RUNTIMES.with(|m| {
        if let Some(rt) = m.borrow_mut().get_mut(&key) {
            if rt.last_scale_css == css {
                return;
            }
            rt.scale_provider.load_from_string(&css);
            rt.last_scale_css = css;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_uses_semantic_tokens_and_dark_media() {
        assert!(!STYLE_CSS.trim().is_empty());
        assert!(STYLE_CSS.contains("--sm-sel-bg"));
        assert!(STYLE_CSS.contains("--accent-bg-color"));
        assert!(STYLE_CSS.contains("@media (prefers-color-scheme: dark)"));
        assert!(!STYLE_CSS.contains("risk-badge info-badge"));
        assert!(STYLE_CSS.contains("window.system-manager:not(.system-manager-dialog)"));
        assert!(STYLE_CSS.contains(".overlay-pane"));
        assert!(STYLE_CSS.contains("toolbarview.sm-content-view"));
        assert!(STYLE_CSS.contains("dialog.system-manager-dialog sheet"));
    }

    #[test]
    fn glass_tint_clamps_and_handles_non_finite() {
        let low = glass_tint_css(0.0);
        for pct_str in ["62.0%", "66.0%", "72.0%", "75.0%", "79.0%", "80.0%", "88.0%", "90.0%"] {
            assert!(low.contains(pct_str), "missing {pct_str} in:\n{low}");
        }
        assert!(low.contains("transparent)"));
        assert!(!low.contains("var(--view-bg-color, #ffffff))"));

        let mid = glass_tint_css(0.5);
        for pct_str in ["79.5%", "82.0%", "85.0%", "86.0%", "88.5%", "89.0%", "93.0%", "94.0%"] {
            assert!(mid.contains(pct_str), "missing {pct_str} in:\n{mid}");
        }

        let high = glass_tint_css(1.0);
        assert!(high.contains("97.0%"));
        assert!(high.contains("98.0%"));

        assert_eq!(glass_tint_css(-1.0), low);
        assert_eq!(glass_tint_css(2.5), high);
        assert_eq!(glass_tint_css(f64::NAN), glass_tint_css(glass::DEFAULT_TINT));
    }

    #[test]
    fn gtk_css_parses_cleanly_when_display_available() {
        if gtk::init().is_err() {
            return;
        }
        assert_eq!(app_common::validate_css(STYLE_CSS), Ok(()));
        for tint in [0.0, glass::DEFAULT_TINT, 1.0] {
            assert_eq!(app_common::validate_css(&glass_tint_css(tint)), Ok(()));
        }
        for scale in [0.78, 0.84, 0.90, 0.96, 1.0] {
            assert_eq!(
                app_common::validate_css(&crate::scale::scale_css(scale)),
                Ok(())
            );
        }
    }
}
