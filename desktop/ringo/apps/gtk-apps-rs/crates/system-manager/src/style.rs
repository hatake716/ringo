//! Scoped macOS Tahoe stylesheet & Liquid Glass tint provider for system-manager.

use adw::prelude::*;
use common_glass as glass;

pub const ICON_SVG: &[u8] = include_bytes!("icon.svg");
pub const STYLE_CSS: &str = include_str!("style.css");

/// Build a lightweight CSS snippet that tunes sidebar translucency via `glass-tint`
/// while preserving active theme / Matugen hues.
pub fn glass_tint_css(tint: f64) -> String {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        glass::DEFAULT_TINT
    };
    let light_pct = ((70.0 + 30.0 * t) * 10.0).round() / 10.0;
    let dark_pct = ((74.0 + 26.0 * t) * 10.0).round() / 10.0;
    format!(
        "/* Liquid Glass sidebar tint */\n\
         window.system-manager,\n\
         .system-manager {{\n\
           --sm-sidebar: color-mix(in srgb, var(--sidebar-bg-color, rgba(242, 242, 246, 0.92)) {light_pct:.1}%, var(--view-bg-color, #ffffff));\n\
         }}\n\
         @media (prefers-color-scheme: dark) {{\n\
           window.system-manager,\n\
           .system-manager {{\n\
             --sm-sidebar: color-mix(in srgb, var(--sidebar-bg-color, rgba(38, 41, 50, 0.88)) {dark_pct:.1}%, var(--view-bg-color, #14161c));\n\
           }}\n\
         }}\n"
    )
}

pub fn install_styles(display: &gtk::gdk::Display) {
    let base_provider = gtk::CssProvider::new();
    glass::bind_color_scheme(display, &base_provider);
    base_provider.load_from_string(STYLE_CSS);
    gtk::style_context_add_provider_for_display(
        display,
        &base_provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );

    let settings = glass::find_settings("system-manager");
    let has_tint = settings
        .as_ref()
        .is_some_and(|s| s.settings_schema().is_some_and(|sc| sc.has_key(glass::KEY)));

    let tint_provider = gtk::CssProvider::new();
    glass::bind_color_scheme(display, &tint_provider);
    let load_tint = {
        let tint_provider = tint_provider.clone();
        let settings = settings.clone();
        move || {
            let tint = if has_tint {
                settings
                    .as_ref()
                    .map(|s| s.double(glass::KEY))
                    .unwrap_or(glass::DEFAULT_TINT)
            } else {
                glass::DEFAULT_TINT
            };
            tint_provider.load_from_string(&glass_tint_css(tint));
        }
    };
    load_tint();

    if let Some(ref s) = settings {
        if has_tint {
            let load_cb = load_tint.clone();
            s.connect_changed(Some(glass::KEY), move |_, _| load_cb());
        }
    }

    gtk::style_context_add_provider_for_display(
        display,
        &tint_provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
    );

    std::mem::forget(base_provider);
    std::mem::forget(tint_provider);
    if let Some(s) = settings {
        std::mem::forget(s);
    }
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
    }

    #[test]
    fn glass_tint_clamps_and_handles_non_finite() {
        let low = glass_tint_css(0.0);
        assert!(low.contains("70.0%"));
        assert!(low.contains("74.0%"));

        let mid = glass_tint_css(0.6);
        assert!(mid.contains("88.0%"));
        assert!(mid.contains("89.6%"));

        let high = glass_tint_css(1.0);
        assert!(high.contains("100.0%"));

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
    }
}
