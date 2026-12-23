use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gdk::prelude::*;
use gio::prelude::*;
use glib::subclass::prelude::*;
use gtk::prelude::*;

use crate::artwork::{self, RgbaColor, VectorIcon};

pub const BASE_STYLE_CSS: &str = include_str!("../../../assets/style.css");

const MACOS_DESKTOP_SCHEMA: &str = "org.ringo.shell.extensions.desktop";
const GLASS_TINT_KEY: &str = "glass-tint";
const ACCENT_CHOICE_KEY: &str = "accent-color-choice";
const MULTICOLOR_NATIVE_KEY: &str = "multicolor-native-accent";
const INTERFACE_SCHEMA: &str = "org.gnome.desktop.interface";
const COLOR_SCHEME_KEY: &str = "color-scheme";
const ACCENT_COLOR_KEY: &str = "accent-color";
const WM_PREFS_SCHEMA: &str = "org.gnome.desktop.wm.preferences";
const BUTTON_LAYOUT_KEY: &str = "button-layout";
const SCHEMA_DIR_ENV: &str = "RINGO_DESKTOP_SCHEMA_DIR";
const DEFAULT_TINT: f64 = 0.25;
const DEFAULT_BUTTON_LAYOUT: &str = "close,minimize,maximize:";

#[derive(Debug, Clone, PartialEq)]
pub struct GlassThemeState {
    pub dark: bool,
    pub glass_tint: f64,
    pub button_layout: String,
    pub accent_hex: Option<String>,
}

impl Default for GlassThemeState {
    fn default() -> Self {
        Self {
            dark: false,
            glass_tint: DEFAULT_TINT,
            button_layout: DEFAULT_BUTTON_LAYOUT.to_string(),
            accent_hex: None,
        }
    }
}

fn sanitize_tint(tint: f64) -> f64 {
    if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        DEFAULT_TINT
    }
}

fn round3(v: f64) -> f64 {
    (v.clamp(0.0, 1.0) * 1000.0).round() / 1000.0
}

fn lookup_settings(schema_id: &str, key: &str, use_macos_dir: bool) -> Option<gio::Settings> {
    let default_source = gio::SettingsSchemaSource::default();
    let mut source = default_source.clone();

    if use_macos_dir {
        if let Ok(dir) = std::env::var(SCHEMA_DIR_ENV) {
            if !dir.is_empty() {
                if let Ok(custom) =
                    gio::SettingsSchemaSource::from_directory(&dir, default_source.as_ref(), false)
                {
                    source = Some(custom);
                }
            }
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

fn validate_hex_color(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.len() == 7
        && t.starts_with('#')
        && t[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        Some(t.to_ascii_lowercase())
    } else {
        None
    }
}

fn native_accent_hex(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "blue" => Some("#3584e4"),
        "teal" => Some("#2190a4"),
        "green" => Some("#3a944a"),
        "yellow" => Some("#c88800"),
        "orange" => Some("#ed5b00"),
        "red" => Some("#e62d42"),
        "pink" => Some("#d56199"),
        "purple" => Some("#9141ac"),
        "slate" => Some("#6f8396"),
        _ => None,
    }
}

fn normalize_accent_name(name: &str) -> &'static str {
    match name.trim().to_ascii_lowercase().as_str() {
        "teal" => "teal",
        "green" => "green",
        "yellow" => "yellow",
        "orange" => "orange",
        "red" => "red",
        "pink" => "pink",
        "purple" => "purple",
        "slate" => "slate",
        _ => "blue",
    }
}

fn is_multicolor_active(
    choice: Option<&str>,
    native: Option<&str>,
    multicolor_native: Option<&str>,
) -> bool {
    let Some(c) = choice else {
        return false;
    };
    let trimmed = c.trim();
    if !trimmed.eq_ignore_ascii_case("multicolor") && !trimmed.eq_ignore_ascii_case("manual") {
        return false;
    }
    let Some(mc) = multicolor_native.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    native.map(normalize_accent_name) == Some(normalize_accent_name(mc))
}

fn native_accent_hex_for_mode(name: &str, dark: bool) -> Option<String> {
    let base = native_accent_hex(name)?;
    if dark {
        return Some(base.to_string());
    }
    let c = RgbaColor::from_hex_str(base)?;
    let mixed = c.mix(RgbaColor::hex(0xFFFFFF), 0.28);
    Some(format!("#{:02x}{:02x}{:02x}", mixed.r, mixed.g, mixed.b))
}

const APPEARANCE_STATE_DIR_NAME: &str = "ringo-appearance-apply";

fn accent_state_dir_from(
    xdg_state_home: Option<&std::ffi::OsStr>,
    home_dir: &std::path::Path,
) -> Option<PathBuf> {
    if let Some(st) = xdg_state_home {
        let p = PathBuf::from(st);
        if p.is_absolute() {
            return Some(p.join(APPEARANCE_STATE_DIR_NAME));
        }
    }
    home_dir
        .is_absolute()
        .then(|| home_dir.join(".local").join("state").join(APPEARANCE_STATE_DIR_NAME))
}

fn accent_state_dir() -> Option<PathBuf> {
    accent_state_dir_from(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        &glib::home_dir(),
    )
}

fn parse_accent_json_hex(raw: &str, dark: bool) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let primary_key = if dark { "color" } else { "light" };
    let fallback_key = if dark { "light" } else { "color" };
    v.get(primary_key)
        .and_then(|s| s.as_str())
        .and_then(validate_hex_color)
        .or_else(|| {
            v.get(fallback_key)
                .and_then(|s| s.as_str())
                .and_then(validate_hex_color)
        })
        .or_else(|| {
            v.get("native")
                .and_then(|s| s.as_str())
                .and_then(native_accent_hex)
                .map(ToString::to_string)
        })
}

fn resolve_accent_hex_from_dir(
    dir: Option<&std::path::Path>,
    dark: bool,
    fallback_native: Option<&str>,
) -> Option<String> {
    if let Some(dir) = dir {
        if let Ok(raw) = std::fs::read_to_string(dir.join("accent.json")) {
            if let Some(hex) = parse_accent_json_hex(&raw, dark) {
                return Some(hex);
            }
        }
    }
    fallback_native
        .and_then(native_accent_hex)
        .map(ToString::to_string)
}

fn resolve_accent_hex_with_state(
    dir: Option<&std::path::Path>,
    dark: bool,
    choice: Option<&str>,
    native: Option<&str>,
    multicolor_native: Option<&str>,
) -> Option<String> {
    let mc_active = is_multicolor_active(choice, native, multicolor_native);
    if let Some(dir) = dir {
        if let Ok(raw) = std::fs::read_to_string(dir.join("accent.json")) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                let is_mc = matches!(
                    val.get("mode").and_then(|v| v.as_str()),
                    Some("multicolor" | "manual")
                );
                let accepts = if mc_active {
                    is_mc
                } else if let Some(cur_native) = native {
                    !is_mc
                        && val
                            .get("native")
                            .and_then(|v| v.as_str())
                            .map(normalize_accent_name)
                            == Some(normalize_accent_name(cur_native))
                } else {
                    true
                };
                if accepts {
                    if let Some(hex) = parse_accent_json_hex(&raw, dark) {
                        return Some(hex);
                    }
                }
            }
        }
    }
    native.and_then(|n| native_accent_hex_for_mode(n, dark))
}

/// Resolve the active system accent color hex from ringo-appearance-apply state (`accent.json`)
/// or fallback `org.gnome.desktop.interface::accent-color`, rejecting stale `accent.json`
/// payloads while `ringo-appearance-apply` is still running.
fn invalidate_accent_cache() {
    ACCENT_CACHE.with(|c| {
        *c.borrow_mut() = None;
    });
}

pub fn resolve_system_accent_hex(dark: bool) -> Option<String> {
    const CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(250);
    if let Some(hit) = ACCENT_CACHE.with(|c| {
        let guard = c.borrow();
        if let Some((ts, cached_dark, ref hex)) = *guard {
            if cached_dark == dark && ts.elapsed() < CACHE_TTL {
                return Some(hex.clone());
            }
        }
        None
    }) {
        return hit;
    }

    let dir = accent_state_dir();
    let native = lookup_settings(INTERFACE_SCHEMA, ACCENT_COLOR_KEY, false)
        .map(|s| s.string(ACCENT_COLOR_KEY).to_string());
    let choice = lookup_settings(MACOS_DESKTOP_SCHEMA, ACCENT_CHOICE_KEY, true)
        .map(|s| s.string(ACCENT_CHOICE_KEY).to_string());
    let mc_native = lookup_settings(MACOS_DESKTOP_SCHEMA, MULTICOLOR_NATIVE_KEY, true)
        .map(|s| s.string(MULTICOLOR_NATIVE_KEY).to_string());
    let resolved = resolve_accent_hex_with_state(
        dir.as_deref(),
        dark,
        choice.as_deref(),
        native.as_deref(),
        mc_native.as_deref(),
    );

    ACCENT_CACHE.with(|c| {
        *c.borrow_mut() = Some((std::time::Instant::now(), dark, resolved.clone()));
    });
    resolved
}

pub(crate) fn effective_accent_rgba(dark: bool) -> RgbaColor {
    resolve_system_accent_hex(dark)
        .and_then(|hex| RgbaColor::from_hex_str(&hex))
        .unwrap_or_else(|| {
            if dark {
                RgbaColor::hex(0x0091FF)
            } else {
                RgbaColor::hex(0x0088FF)
            }
        })
}

fn srgb_to_linear(channel: u8) -> f64 {
    let s = channel as f64 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn accent_fg_for_hex(accent_hex: &str) -> &'static str {
    let Some(c) = RgbaColor::from_hex_str(accent_hex) else {
        return "#ffffff";
    };
    let lum =
        0.2126 * srgb_to_linear(c.r) + 0.7152 * srgb_to_linear(c.g) + 0.0722 * srgb_to_linear(c.b);
    if lum > 0.45 {
        "#1c1c1e"
    } else {
        "#ffffff"
    }
}

/// Generate Forma light/dark Liquid Glass CSS variable and `@define-color` overrides
/// scaled cleanly by `state.glass_tint.clamp(0.0, 1.0)`.
pub fn generate_dynamic_css(state: &GlassThemeState) -> String {
    let t = sanitize_tint(state.glass_tint);
    let default_accent = if state.dark { "#0091ff" } else { "#0088ff" };
    let accent = state
        .accent_hex
        .as_deref()
        .and_then(validate_hex_color)
        .unwrap_or_else(|| default_accent.to_string());
    let accent_fg = accent_fg_for_hex(&accent);

    if state.dark {
        let bg_a = round3(0.76 + 0.22 * t);
        let sidebar_a = round3(0.70 + 0.26 * t);
        let content_a = round3(0.92 + 0.08 * t);
        let chrome_a = round3(0.80 + 0.18 * t);
        let capsule_a = round3(0.055 + 0.065 * t);
        let search_a = round3(0.055 + 0.055 * t);
        let ql_a = round3(0.78 + 0.19 * t);

        format!(
            "/* Finder Liquid Glass dynamic overrides (dark, tint={t:.3}) */\n\
             @define-color finder_bg rgba(35, 35, 38, {bg_a:.3});\n\
             @define-color finder_content_bg rgba(28, 28, 30, {content_a:.3});\n\
             @define-color finder_canvas rgba(28, 28, 30, {content_a:.3});\n\
             @define-color finder_chrome_bg rgba(35, 35, 38, {chrome_a:.3});\n\
             @define-color finder_ink rgba(255, 255, 255, 0.88);\n\
             @define-color finder_fg rgba(255, 255, 255, 0.88);\n\
             @define-color finder_backdrop_fg rgba(255, 255, 255, 0.60);\n\
             @define-color finder_muted rgba(255, 255, 255, 0.55);\n\
             @define-color finder_caption rgba(255, 255, 255, 0.55);\n\
             @define-color finder_tertiary rgba(255, 255, 255, 0.28);\n\
             @define-color finder_accent {accent};\n\
             @define-color finder_selection {accent};\n\
             @define-color finder_selection_fg {accent_fg};\n\
             @define-color finder_row_icon {accent};\n\
             @define-color finder_drop_bg alpha({accent}, 0.18);\n\
             @define-color finder_drop_edge alpha({accent}, 0.80);\n\
             @define-color finder_rubberband_bg alpha({accent}, 0.22);\n\
             @define-color finder_rubberband_border alpha({accent}, 0.85);\n\
             @define-color accent_bg_color {accent};\n\
             @define-color accent_fg_color {accent_fg};\n\
             @define-color accent_color {accent};\n\
             @define-color finder_selection_unfocused rgba(255, 255, 255, 0.13);\n\
             @define-color finder_selection_backdrop rgba(255, 255, 255, 0.13);\n\
             @define-color finder_separator rgba(255, 255, 255, 0.12);\n\
             @define-color finder_hover rgba(255, 255, 255, 0.07);\n\
             @define-color finder_list_stripe rgba(255, 255, 255, 0.032);\n\
             @define-color finder_sidebar rgba(40, 40, 44, {sidebar_a:.3});\n\
             @define-color finder_sidebar_edge rgba(255, 255, 255, 0.12);\n\
             @define-color finder_sidebar_shadow rgba(0, 0, 0, 0.45);\n\
             @define-color finder_sidebar_sel rgba(255, 255, 255, 0.11);\n\
             @define-color finder_capsule rgba(255, 255, 255, {capsule_a:.3});\n\
             @define-color finder_search_bg rgba(255, 255, 255, {search_a:.3});\n\
             @define-color finder_tabbar rgba(35, 35, 38, {chrome_a:.3});\n\
             @define-color finder_tab_active rgba(255, 255, 255, 0.12);\n\
             @define-color finder_statusbar rgba(35, 35, 38, {chrome_a:.3});\n\
             @define-color finder_pickerbar rgba(35, 35, 38, {chrome_a:.3});\n\
             @define-color finder_preview_pane rgba(28, 28, 30, {content_a:.3});\n\
             @define-color finder_quicklook rgba(35, 35, 38, {ql_a:.3});\n\
             @define-color finder_quicklook_header rgba(40, 40, 44, {sidebar_a:.3});\n\
             @define-color finder_backdrop_chrome rgba(35, 35, 38, {chrome_a:.3});\n\
             \n\
             :root,\n\
             window.finder-quicklook {{\n\
               --accent-bg-color: {accent};\n\
               --accent-fg-color: {accent_fg};\n\
               --accent-color: {accent};\n\
             }}\n\
             \n\
             window.finder-window {{\n\
               --window-bg-color: rgba(35, 35, 38, {bg_a:.3});\n\
               --view-bg-color: rgba(28, 28, 30, {content_a:.3});\n\
               --headerbar-bg-color: rgba(35, 35, 38, {chrome_a:.3});\n\
               --sidebar-bg-color: rgba(40, 40, 44, {sidebar_a:.3});\n\
               --sidebar-border-color: rgba(255, 255, 255, 0.12);\n\
               --accent-bg-color: {accent};\n\
               --accent-fg-color: {accent_fg};\n\
               --accent-color: {accent};\n\
             }}\n"
        )
    } else {
        let bg_a = round3(0.70 + 0.28 * t);
        let sidebar_a = round3(0.68 + 0.28 * t);
        let content_a = round3(0.92 + 0.08 * t);
        let chrome_a = round3(0.76 + 0.22 * t);
        let capsule_a = round3(0.045 + 0.045 * t);
        let search_a = round3(0.045 + 0.045 * t);
        let ql_a = round3(0.76 + 0.21 * t);

        format!(
            "/* Finder Liquid Glass dynamic overrides (light, tint={t:.3}) */\n\
             @define-color finder_bg rgba(245, 245, 247, {bg_a:.3});\n\
             @define-color finder_content_bg rgba(255, 255, 255, {content_a:.3});\n\
             @define-color finder_canvas rgba(255, 255, 255, {content_a:.3});\n\
             @define-color finder_chrome_bg rgba(245, 245, 247, {chrome_a:.3});\n\
             @define-color finder_ink rgba(0, 0, 0, 0.85);\n\
             @define-color finder_fg rgba(0, 0, 0, 0.85);\n\
             @define-color finder_backdrop_fg rgba(0, 0, 0, 0.50);\n\
             @define-color finder_muted rgba(0, 0, 0, 0.52);\n\
             @define-color finder_caption rgba(0, 0, 0, 0.52);\n\
             @define-color finder_tertiary rgba(0, 0, 0, 0.28);\n\
             @define-color finder_accent {accent};\n\
             @define-color finder_selection {accent};\n\
             @define-color finder_selection_fg {accent_fg};\n\
             @define-color finder_row_icon {accent};\n\
             @define-color finder_drop_bg alpha({accent}, 0.14);\n\
             @define-color finder_drop_edge alpha({accent}, 0.72);\n\
             @define-color finder_rubberband_bg alpha({accent}, 0.16);\n\
             @define-color finder_rubberband_border alpha({accent}, 0.78);\n\
             @define-color accent_bg_color {accent};\n\
             @define-color accent_fg_color {accent_fg};\n\
             @define-color accent_color {accent};\n\
             @define-color finder_selection_unfocused rgba(0, 0, 0, 0.09);\n\
             @define-color finder_selection_backdrop rgba(0, 0, 0, 0.09);\n\
             @define-color finder_separator rgba(0, 0, 0, 0.10);\n\
             @define-color finder_hover rgba(0, 0, 0, 0.05);\n\
             @define-color finder_list_stripe rgba(0, 0, 0, 0.03);\n\
             @define-color finder_sidebar rgba(239, 239, 244, {sidebar_a:.3});\n\
             @define-color finder_sidebar_edge rgba(0, 0, 0, 0.09);\n\
             @define-color finder_sidebar_shadow rgba(0, 0, 0, 0.12);\n\
             @define-color finder_sidebar_sel rgba(0, 0, 0, 0.08);\n\
             @define-color finder_capsule rgba(0, 0, 0, {capsule_a:.3});\n\
             @define-color finder_search_bg rgba(0, 0, 0, {search_a:.3});\n\
             @define-color finder_tabbar rgba(240, 240, 244, {chrome_a:.3});\n\
             @define-color finder_tab_active rgba(255, 255, 255, 0.94);\n\
             @define-color finder_statusbar rgba(245, 245, 247, {chrome_a:.3});\n\
             @define-color finder_pickerbar rgba(245, 245, 247, {chrome_a:.3});\n\
             @define-color finder_preview_pane rgba(255, 255, 255, {content_a:.3});\n\
             @define-color finder_quicklook rgba(245, 245, 247, {ql_a:.3});\n\
             @define-color finder_quicklook_header rgba(239, 239, 244, {sidebar_a:.3});\n\
             @define-color finder_backdrop_chrome rgba(245, 245, 247, {chrome_a:.3});\n\
             \n\
             :root,\n\
             window.finder-quicklook {{\n\
               --accent-bg-color: {accent};\n\
               --accent-fg-color: {accent_fg};\n\
               --accent-color: {accent};\n\
             }}\n\
             \n\
             window.finder-window {{\n\
               --window-bg-color: rgba(245, 245, 247, {bg_a:.3});\n\
               --view-bg-color: rgba(255, 255, 255, {content_a:.3});\n\
               --headerbar-bg-color: rgba(245, 245, 247, {chrome_a:.3});\n\
               --sidebar-bg-color: rgba(239, 239, 244, {sidebar_a:.3});\n\
               --sidebar-border-color: rgba(0, 0, 0, 0.09);\n\
               --accent-bg-color: {accent};\n\
               --accent-fg-color: {accent_fg};\n\
               --accent-color: {accent};\n\
             }}\n"
        )
    }
}

/// Safely read current macOS desktop glass-tint, color-scheme, accent-color,
/// and button-layout from state/GSettings, falling back cleanly when unavailable.
pub fn read_theme_state() -> GlassThemeState {
    let mut state = GlassThemeState::default();

    if let Some(macos_settings) = lookup_settings(MACOS_DESKTOP_SCHEMA, GLASS_TINT_KEY, true) {
        state.glass_tint = sanitize_tint(macos_settings.double(GLASS_TINT_KEY));
    }

    if let Some(iface_settings) = lookup_settings(INTERFACE_SCHEMA, COLOR_SCHEME_KEY, false) {
        let scheme = iface_settings.string(COLOR_SCHEME_KEY);
        state.dark = scheme.as_str() == "prefer-dark";
    }

    if let Some(wm_settings) = lookup_settings(WM_PREFS_SCHEMA, BUTTON_LAYOUT_KEY, false) {
        let layout = wm_settings.string(BUTTON_LAYOUT_KEY);
        if !layout.is_empty() {
            state.button_layout = layout.to_string();
        }
    }

    state.accent_hex = resolve_system_accent_hex(state.dark);

    state
}

/// Watch desktop color-scheme and accent-color changes so custom Cairo icons can be re-rendered live.
pub(crate) fn connect_theme_changed<F: Fn() + 'static>(on_change: F) -> Vec<gio::Settings> {
    let mut handles = Vec::new();
    let cb: Rc<dyn Fn()> = Rc::new(on_change);
    let weak = Rc::downgrade(&cb);
    THEME_LISTENERS.with(|list| {
        list.borrow_mut().push(weak);
    });
    if let Some(s) = lookup_settings(INTERFACE_SCHEMA, COLOR_SCHEME_KEY, false) {
        let cb_clone = Rc::clone(&cb);
        s.connect_changed(Some(COLOR_SCHEME_KEY), move |_, _| {
            invalidate_accent_cache();
            cb_clone();
        });
        let _ = s.string(COLOR_SCHEME_KEY);
        let cb_accent = Rc::clone(&cb);
        if s.settings_schema()
            .is_some_and(|schema| schema.has_key(ACCENT_COLOR_KEY))
        {
            s.connect_changed(Some(ACCENT_COLOR_KEY), move |_, _| {
                invalidate_accent_cache();
                cb_accent();
            });
            let _ = s.string(ACCENT_COLOR_KEY);
        }
        handles.push(s);
    }
    if let Some(s) = lookup_settings(MACOS_DESKTOP_SCHEMA, ACCENT_CHOICE_KEY, true) {
        if let Some(schema) = s.settings_schema() {
            if schema.has_key(ACCENT_CHOICE_KEY) {
                let cb_choice = Rc::clone(&cb);
                s.connect_changed(Some(ACCENT_CHOICE_KEY), move |_, _| {
                    invalidate_accent_cache();
                    cb_choice();
                });
                let _ = s.string(ACCENT_CHOICE_KEY);
            }
            if schema.has_key(MULTICOLOR_NATIVE_KEY) {
                let cb_mc = Rc::clone(&cb);
                s.connect_changed(Some(MULTICOLOR_NATIVE_KEY), move |_, _| {
                    invalidate_accent_cache();
                    cb_mc();
                });
                let _ = s.string(MULTICOLOR_NATIVE_KEY);
            }
        }
        handles.push(s);
    }
    handles
}

mod imp {
    use std::cell::{Cell, RefCell};

    use gdk::prelude::*;
    use gdk::subclass::prelude::*;

    #[derive(Default)]
    pub struct ScaledTexture {
        pub texture: RefCell<Option<gdk::Texture>>,
        pub width: Cell<i32>,
        pub height: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ScaledTexture {
        const NAME: &'static str = "FinderGlassScaledTexture";
        type Type = super::ScaledTexture;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for ScaledTexture {}

    impl PaintableImpl for ScaledTexture {
        fn flags(&self) -> gdk::PaintableFlags {
            gdk::PaintableFlags::CONTENTS | gdk::PaintableFlags::SIZE
        }

        fn intrinsic_width(&self) -> i32 {
            self.width.get()
        }

        fn intrinsic_height(&self) -> i32 {
            self.height.get()
        }

        fn intrinsic_aspect_ratio(&self) -> f64 {
            let h = self.height.get();
            if h > 0 {
                self.width.get() as f64 / h as f64
            } else {
                0.0
            }
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            if let Some(ref tex) = *self.texture.borrow() {
                tex.snapshot(snapshot, width, height);
            }
        }
    }
}

glib::wrapper! {
    pub struct ScaledTexture(ObjectSubclass<imp::ScaledTexture>)
        @implements gdk::Paintable;
}

impl ScaledTexture {
    pub(crate) fn new(tex: gdk::Texture, logical_w: i32, logical_h: i32) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        *imp.texture.borrow_mut() = Some(tex);
        imp.width.set(logical_w.max(1));
        imp.height.set(logical_h.max(1));
        obj
    }
}

/// Build a `gtk::Image` locked to `logical_px x logical_px` logical pixels
/// while backing it with a HiDPI-scaled `gdk::Texture`.
///
/// Using `gtk::Image` (which always uses constant size request mode) prevents
/// `gtk::Picture`'s height-for-width negotiation from inflating compact toolbar
/// capsules when centered inside a taller header box.
pub(crate) fn picture_for_texture(tex: gdk::Texture, logical_px: i32) -> gtk::Image {
    let paintable = ScaledTexture::new(tex, logical_px, logical_px);
    let img = gtk::Image::from_paintable(Some(&paintable));
    img.set_pixel_size(logical_px);
    img.set_halign(gtk::Align::Center);
    img.set_valign(gtk::Align::Center);
    img
}

/// Render a `VectorIcon` into a crisp `logical_px x logical_px` `gtk::Image`.
pub(crate) fn vector_icon_picture(
    icon: VectorIcon,
    color: RgbaColor,
    logical_px: u32,
    scale: i32,
) -> gtk::Image {
    let tex = artwork::render_vector_icon_texture(icon, color, logical_px, scale);
    picture_for_texture(tex, logical_px as i32)
}

pub(crate) fn ink_color(dark: bool) -> RgbaColor {
    if dark {
        RgbaColor::rgba(255, 255, 255, 224)
    } else {
        RgbaColor::rgba(0, 0, 0, 217)
    }
}

pub(crate) fn muted_color(dark: bool) -> RgbaColor {
    if dark {
        RgbaColor::rgba(255, 255, 255, 145)
    } else {
        RgbaColor::rgba(0, 0, 0, 132)
    }
}

pub(crate) fn tertiary_color(dark: bool) -> RgbaColor {
    if dark {
        RgbaColor::rgba(255, 255, 255, 95)
    } else {
        RgbaColor::rgba(0, 0, 0, 85)
    }
}

struct GlassRuntime {
    display: gdk::Display,
    base_provider: gtk::CssProvider,
    dyn_provider: gtk::CssProvider,
    _settings_handles: Vec<gio::Settings>,
    _accent_monitor: Option<gio::FileMonitor>,
}

thread_local! {
    static GLASS_RUNTIME: RefCell<Option<GlassRuntime>> = const { RefCell::new(None) };
    static THEME_LISTENERS: RefCell<Vec<std::rc::Weak<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
    static ACCENT_CACHE: RefCell<Option<(std::time::Instant, bool, Option<String>)>> =
        const { RefCell::new(None) };
}

fn notify_theme_changed() {
    invalidate_accent_cache();
    let callbacks: Vec<Rc<dyn Fn()>> = THEME_LISTENERS.with(|list| {
        let mut guard = list.borrow_mut();
        guard.retain(|w| w.strong_count() > 0);
        guard.iter().filter_map(std::rc::Weak::upgrade).collect()
    });
    for cb in callbacks {
        cb();
    }
}

fn bind_color_scheme_if_supported(display: &gdk::Display, provider: &gtk::CssProvider) {
    let settings = gtk::Settings::for_display(display);
    if settings
        .find_property("gtk-interface-color-scheme")
        .is_some()
        && provider.find_property("prefers-color-scheme").is_some()
    {
        settings
            .bind_property("gtk-interface-color-scheme", provider, "prefers-color-scheme")
            .sync_create()
            .build();
    }
}

/// Install the base Liquid Glass stylesheet at `STYLE_PROVIDER_PRIORITY_APPLICATION`
/// and the dynamic theme override provider at `STYLE_PROVIDER_PRIORITY_USER`.
pub fn apply_glass_css(display: &gdk::Display) {
    GLASS_RUNTIME.with(|slot| {
        if let Some(prev) = slot.borrow_mut().take() {
            if let Some(mon) = prev._accent_monitor {
                mon.cancel();
            }
            gtk::style_context_remove_provider_for_display(&prev.display, &prev.base_provider);
            gtk::style_context_remove_provider_for_display(&prev.display, &prev.dyn_provider);
        }

        let base_provider = gtk::CssProvider::new();
        bind_color_scheme_if_supported(display, &base_provider);
        base_provider.load_from_data(BASE_STYLE_CSS);
        gtk::style_context_add_provider_for_display(
            display,
            &base_provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let dyn_provider = gtk::CssProvider::new();
        bind_color_scheme_if_supported(display, &dyn_provider);

        let last_css = Rc::new(RefCell::new(String::new()));
        let reload = {
            let dyn_provider = dyn_provider.clone();
            let last_css = Rc::clone(&last_css);
            move || {
                invalidate_accent_cache();
                let css = generate_dynamic_css(&read_theme_state());
                let mut guard = last_css.borrow_mut();
                if *guard == css {
                    return;
                }
                dyn_provider.load_from_data(&css);
                *guard = css;
            }
        };

        reload();

        gtk::style_context_add_provider_for_display(
            display,
            &dyn_provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );

        let mut settings_handles = Vec::new();
        if let Some(s) = lookup_settings(MACOS_DESKTOP_SCHEMA, GLASS_TINT_KEY, true) {
            let reload_cb = reload.clone();
            s.connect_changed(Some(GLASS_TINT_KEY), move |_, _| reload_cb());
            if let Some(schema) = s.settings_schema() {
                if schema.has_key(ACCENT_CHOICE_KEY) {
                    let reload_choice = reload.clone();
                    s.connect_changed(Some(ACCENT_CHOICE_KEY), move |_, _| {
                        reload_choice();
                        notify_theme_changed();
                    });
                    let _ = s.string(ACCENT_CHOICE_KEY);
                }
                if schema.has_key(MULTICOLOR_NATIVE_KEY) {
                    let reload_mc = reload.clone();
                    s.connect_changed(Some(MULTICOLOR_NATIVE_KEY), move |_, _| {
                        reload_mc();
                        notify_theme_changed();
                    });
                    let _ = s.string(MULTICOLOR_NATIVE_KEY);
                }
            }
            settings_handles.push(s);
        }
        if let Some(s) = lookup_settings(INTERFACE_SCHEMA, COLOR_SCHEME_KEY, false) {
            let reload_cb = reload.clone();
            s.connect_changed(Some(COLOR_SCHEME_KEY), move |_, _| reload_cb());
            let _ = s.string(COLOR_SCHEME_KEY);
            if s.settings_schema()
                .is_some_and(|schema| schema.has_key(ACCENT_COLOR_KEY))
            {
                let reload_accent = reload.clone();
                s.connect_changed(Some(ACCENT_COLOR_KEY), move |_, _| {
                    reload_accent();
                    notify_theme_changed();
                });
                let _ = s.string(ACCENT_COLOR_KEY);
            }
            settings_handles.push(s);
        }
        if let Some(s) = lookup_settings(WM_PREFS_SCHEMA, BUTTON_LAYOUT_KEY, false) {
            let reload_cb = reload.clone();
            s.connect_changed(Some(BUTTON_LAYOUT_KEY), move |_, _| reload_cb());
            settings_handles.push(s);
        }

        let accent_monitor = accent_state_dir().and_then(|dir| {
            if !dir.exists() {
                let _ = std::fs::create_dir_all(&dir);
            }
            gio::File::for_path(&dir)
                .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
                .ok()
        });
        if let Some(ref mon) = accent_monitor {
            let reload_cb = reload.clone();
            mon.connect_changed(move |_, file, other_file, _| {
                let is_accent_file = |f: &gio::File| {
                    matches!(
                        f.basename()
                            .and_then(|b| b.to_str().map(str::to_owned))
                            .as_deref(),
                        Some("accent.json" | "matugen-palette.json")
                    )
                };
                if is_accent_file(file) || other_file.is_some_and(is_accent_file) {
                    reload_cb();
                    notify_theme_changed();
                }
            });
        }

        *slot.borrow_mut() = Some(GlassRuntime {
            display: display.clone(),
            base_provider,
            dyn_provider,
            _settings_handles: settings_handles,
            _accent_monitor: accent_monitor,
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_css_generates_light_and_dark_overrides() {
        let light = generate_dynamic_css(&GlassThemeState {
            dark: false,
            glass_tint: 0.25,
            button_layout: DEFAULT_BUTTON_LAYOUT.to_string(),
            accent_hex: None,
        });
        assert!(light.contains("@define-color finder_bg rgba(245, 245, 247, 0.770);"));
        assert!(light.contains("@define-color finder_sidebar rgba(239, 239, 244, 0.750);"));
        assert!(light.contains("@define-color finder_selection #0088ff;"));

        let dark = generate_dynamic_css(&GlassThemeState {
            dark: true,
            glass_tint: 0.25,
            button_layout: DEFAULT_BUTTON_LAYOUT.to_string(),
            accent_hex: None,
        });
        assert!(dark.contains("@define-color finder_bg rgba(35, 35, 38, 0.815);"));
        assert!(dark.contains("@define-color finder_sidebar rgba(40, 40, 44, 0.765);"));
        assert!(dark.contains("@define-color finder_selection #0091ff;"));
    }

    #[test]
    fn dynamic_css_clamps_glass_tint() {
        let low_neg = generate_dynamic_css(&GlassThemeState {
            dark: false,
            glass_tint: -2.0,
            ..Default::default()
        });
        let low_zero = generate_dynamic_css(&GlassThemeState {
            dark: false,
            glass_tint: 0.0,
            ..Default::default()
        });
        assert_eq!(low_neg, low_zero);
        assert!(low_zero.contains("@define-color finder_bg rgba(245, 245, 247, 0.700);"));

        let high_over = generate_dynamic_css(&GlassThemeState {
            dark: true,
            glass_tint: 3.5,
            ..Default::default()
        });
        let high_one = generate_dynamic_css(&GlassThemeState {
            dark: true,
            glass_tint: 1.0,
            ..Default::default()
        });
        assert_eq!(high_over, high_one);
        assert!(high_one.contains("@define-color finder_bg rgba(35, 35, 38, 0.980);"));

        let nan_css = generate_dynamic_css(&GlassThemeState {
            dark: false,
            glass_tint: f64::NAN,
            ..Default::default()
        });
        let default_css = generate_dynamic_css(&GlassThemeState::default());
        assert_eq!(nan_css, default_css);
    }

    #[test]
    fn read_theme_state_never_panics_without_schemas() {
        let state = read_theme_state();
        assert!(state.glass_tint >= 0.0 && state.glass_tint <= 1.0);
        assert!(!state.button_layout.is_empty());
    }

    #[test]
    fn base_style_css_contains_all_required_classes() {
        for needle in [
            "window.finder-window",
            ".finder-window",
            "paned > separator",
            ".finder-sidebar-shell",
            ".finder-sidebar",
            ".finder-sidebar-header",
            ".finder-sidebar-row",
            ".finder-toolbar",
            ".finder-nav-capsule",
            ".finder-capsule-btn",
            ".finder-segmented",
            ".finder-seg-btn",
            ".finder-search-entry",
            ".finder-tabbar",
            ".finder-tab",
            ".finder-tab-active",
            ".finder-pathbar",
            ".finder-crumb",
            ".finder-crumb-current",
            ".finder-crumb-sep",
            ".finder-statusbar",
            ".finder-pickerbar",
            ".finder-view-canvas",
            ".finder-list-header",
            ".finder-list-header-btn",
            ".finder-list-divider",
            ".finder-list-row",
            ".finder-list-row-stripe",
            ".finder-row-join-above",
            ".finder-row-join-below",
            ".finder-grid-item",
            ".finder-grid-icon-wrap",
            ".finder-grid-label",
            ".finder-column",
            ".finder-column-row",
            ".finder-preview-pane",
            ".finder-info-row",
            ".drop-target-active",
            ".finder-rubberband",
            ".finder-quicklook",
            ".finder-quicklook-header",
            ".tag-dot-red",
            ".tag-dot-orange",
            ".tag-dot-yellow",
            ".tag-dot-green",
            ".tag-dot-blue",
            ".tag-dot-purple",
            ".tag-dot-gray",
            ".tag-pill",
        ] {
            assert!(
                BASE_STYLE_CSS.contains(needle),
                "assets/style.css missing {needle}"
            );
        }
    }

    #[test]
    fn resolves_accent_json_and_native_palette() {
        assert_eq!(native_accent_hex("purple"), Some("#9141ac"));
        assert_eq!(native_accent_hex("SLATE"), Some("#6f8396"));
        assert_eq!(native_accent_hex("invalid"), None);

        let raw = r##"{"mode":"multicolor","color":"#a8c7fa","light":"#0b57d0","native":"blue"}"##;
        assert_eq!(parse_accent_json_hex(raw, true), Some("#a8c7fa".to_string()));
        assert_eq!(parse_accent_json_hex(raw, false), Some("#0b57d0".to_string()));

        let native_only = r##"{"native":"orange"}"##;
        assert_eq!(parse_accent_json_hex(native_only, true), Some("#ed5b00".to_string()));
        assert_eq!(parse_accent_json_hex("not-json", true), None);
    }

    #[test]
    fn accent_state_dir_uses_ringo_appearance_apply() {
        let from_xdg = accent_state_dir_from(
            Some(std::ffi::OsStr::new("/tmp/xdg-state")),
            std::path::Path::new("/home/tester"),
        );
        assert_eq!(
            from_xdg,
            Some(PathBuf::from("/tmp/xdg-state/ringo-appearance-apply"))
        );

        let from_home = accent_state_dir_from(None, std::path::Path::new("/home/tester"));
        assert_eq!(
            from_home,
            Some(PathBuf::from("/home/tester/.local/state/ringo-appearance-apply"))
        );

        let from_relative = accent_state_dir_from(
            Some(std::ffi::OsStr::new("relative/state")),
            std::path::Path::new("/home/tester"),
        );
        assert_eq!(
            from_relative,
            Some(PathBuf::from("/home/tester/.local/state/ringo-appearance-apply"))
        );
    }

    #[test]
    fn resolve_accent_hex_reads_ringo_state_dir_and_falls_back() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "finder-glass-accent-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let json = r##"{"version":1,"native":"slate","color":"#b3c5ff","light":"#495d92","mode":"multicolor"}"##;
        std::fs::write(dir.join("accent.json"), json).unwrap();

        assert_eq!(
            resolve_accent_hex_from_dir(Some(&dir), true, Some("red")),
            Some("#b3c5ff".to_string())
        );
        assert_eq!(
            resolve_accent_hex_from_dir(Some(&dir), false, Some("red")),
            Some("#495d92".to_string())
        );

        std::fs::remove_file(dir.join("accent.json")).unwrap();
        assert_eq!(
            resolve_accent_hex_from_dir(Some(&dir), true, Some("green")),
            Some("#3a944a".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_accent_hex_with_state_rejects_stale_accent_json() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "finder-glass-stale-accent-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Stale multicolor accent.json must be rejected when switched to fixed purple.
        let mc_json = r##"{"version":1,"native":"green","color":"#93d5a9","light":"#2b6a46","mode":"multicolor"}"##;
        std::fs::write(dir.join("accent.json"), mc_json).unwrap();
        assert_eq!(
            resolve_accent_hex_with_state(Some(&dir), true, Some("purple"), Some("purple"), Some("")),
            Some("#9141ac".to_string())
        );
        let light_purple = native_accent_hex_for_mode("purple", false).unwrap();
        assert_eq!(
            resolve_accent_hex_with_state(Some(&dir), false, Some("purple"), Some("purple"), Some("")),
            Some(light_purple.clone())
        );
        assert_ne!(light_purple, "#9141ac");

        // 2. Matching multicolor accent.json is accepted when choice == "multicolor".
        assert_eq!(
            resolve_accent_hex_with_state(Some(&dir), true, Some("multicolor"), Some("green"), Some("green")),
            Some("#93d5a9".to_string())
        );
        assert_eq!(
            resolve_accent_hex_with_state(Some(&dir), false, Some("multicolor"), Some("green"), Some("green")),
            Some("#2b6a46".to_string())
        );

        // 3. Stale fixed blue accent.json must be rejected when switched to fixed red.
        let blue_json = r##"{"version":1,"native":"blue","color":"#3584e4","light":"#6ea6ec"}"##;
        std::fs::write(dir.join("accent.json"), blue_json).unwrap();
        assert_eq!(
            resolve_accent_hex_with_state(Some(&dir), true, Some("red"), Some("red"), Some("")),
            Some("#e62d42".to_string())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accent_fg_switches_to_dark_only_for_bright_pastels() {
        for dark_accent in ["#0088ff", "#3584e4", "#495d92", "#c88800", "#9141ac"] {
            assert_eq!(accent_fg_for_hex(dark_accent), "#ffffff", "{dark_accent}");
        }
        for pastel_accent in ["#b3c5ff", "#ffb3ae"] {
            assert_eq!(accent_fg_for_hex(pastel_accent), "#1c1c1e", "{pastel_accent}");
        }
    }

    #[test]
    fn dynamic_css_uses_custom_system_accent() {
        let css = generate_dynamic_css(&GlassThemeState {
            dark: true,
            accent_hex: Some("#9141ac".to_string()),
            ..Default::default()
        });
        assert!(css.contains("@define-color finder_accent #9141ac;"));
        assert!(css.contains("@define-color finder_selection #9141ac;"));
        assert!(css.contains("@define-color finder_selection_fg #ffffff;"));
        assert!(css.contains("@define-color finder_row_icon #9141ac;"));
        assert!(css.contains("@define-color finder_drop_bg alpha(#9141ac, 0.18);"));
        assert!(css.contains("@define-color finder_drop_edge alpha(#9141ac, 0.80);"));
        assert!(css.contains("@define-color finder_rubberband_bg alpha(#9141ac, 0.22);"));
        assert!(css.contains("@define-color finder_rubberband_border alpha(#9141ac, 0.85);"));
        assert!(css.contains("@define-color accent_bg_color #9141ac;"));
        assert!(css.contains("@define-color accent_fg_color #ffffff;"));
        assert!(css.contains("@define-color accent_color #9141ac;"));
        assert!(css.contains("window.finder-quicklook"));
        assert!(css.contains("--accent-bg-color: #9141ac;"));
        assert!(css.contains("--accent-fg-color: #ffffff;"));
        assert!(css.contains("--accent-color: #9141ac;"));

        let pastel_css = generate_dynamic_css(&GlassThemeState {
            dark: true,
            accent_hex: Some("#b3c5ff".to_string()),
            ..Default::default()
        });
        assert!(pastel_css.contains("@define-color finder_selection_fg #1c1c1e;"));
        assert!(pastel_css.contains("@define-color accent_fg_color #1c1c1e;"));
        assert!(pastel_css.contains("--accent-fg-color: #1c1c1e;"));

        let light_css = generate_dynamic_css(&GlassThemeState {
            dark: false,
            accent_hex: Some("#495d92".to_string()),
            ..Default::default()
        });
        assert!(light_css.contains("@define-color finder_drop_bg alpha(#495d92, 0.14);"));
        assert!(light_css.contains("@define-color finder_drop_edge alpha(#495d92, 0.72);"));
        assert!(light_css.contains("@define-color finder_rubberband_bg alpha(#495d92, 0.16);"));
        assert!(light_css.contains("@define-color finder_rubberband_border alpha(#495d92, 0.78);"));
        assert!(light_css.contains("@define-color finder_selection_fg #ffffff;"));
    }
}
