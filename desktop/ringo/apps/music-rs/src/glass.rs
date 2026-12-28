//! 面の濃さを Liquid Glass の濃さ (設定 > 外観 のスライダー) に合わせる。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gio::prelude::*;

pub const SCHEMA: &str = "org.ringo.shell.extensions.desktop";
pub const KEY: &str = "glass-tint";
pub const DEFAULT_TINT: f64 = 0.5;
pub const SCHEMA_DIR_ENV: &str = "RINGO_DESKTOP_SCHEMA_DIR";
pub const LIQUID_GLASS_SCHEMA: &str = "org.ringo.shell.extensions.liquid-glass";
pub const LIQUID_GLASS_KEY: &str = "application-tint-strength";
pub const LIQUID_GLASS_FALLBACK_KEY: &str = "menu-tint-strength";
pub const LIQUID_GLASS_SCHEMA_DIR_ENV: &str = "RINGO_LIQUID_GLASS_SCHEMA_DIR";

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn sanitize_tint(tint: f64) -> f64 {
    if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        DEFAULT_TINT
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
        (None, None) => DEFAULT_TINT,
    };
    sanitize_tint(raw)
}

pub fn alpha(tint: f64, dark: bool) -> f64 {
    let t = sanitize_tint(tint);
    let (clear, span) = if dark { (0.75, 0.22) } else { (0.62, 0.35) };
    round3(clear + span * t)
}

pub fn canvas_alpha(tint: f64, dark: bool) -> f64 {
    let t = sanitize_tint(tint);
    let (clear, span) = if dark { (0.58, 0.39) } else { (0.55, 0.42) };
    round3(clear + span * t)
}

pub fn sidebar_alpha(tint: f64, dark: bool) -> f64 {
    let t = sanitize_tint(tint);
    let (clear, span) = if dark { (0.68, 0.29) } else { (0.62, 0.35) };
    round3(clear + span * t)
}

pub fn bar_alpha(tint: f64, dark: bool) -> f64 {
    let t = sanitize_tint(tint);
    let (clear, span) = if dark { (0.72, 0.25) } else { (0.68, 0.29) };
    round3(clear + span * t)
}

pub fn music_css(tint: f64) -> String {
    let t = sanitize_tint(tint);
    let c_light = canvas_alpha(t, false);
    let c_dark = canvas_alpha(t, true);
    let s_light = sidebar_alpha(t, false);
    let s_dark = sidebar_alpha(t, true);
    let b_light = bar_alpha(t, false);
    let b_dark = bar_alpha(t, true);

    let scale_bar = 0.30 + 0.70 * t;
    let bar_fade_mid = round3(0.55 * scale_bar);
    let bar_fade_end = round3(0.86 * scale_bar);

    let scale_hdr = 0.38 + 0.62 * t;
    let hdr_fade_top = round3(0.97 * scale_hdr);
    let hdr_fade_mid = round3(0.90 * scale_hdr);

    format!(
        "/* Liquid Glass の濃さ (glass.rs が glass-tint から作る) */\n\
window.music.music-window,\n\
window.music.music-window:backdrop {{\n\
  --m-canvas: rgba(255, 255, 255, {c_light:.3});\n\
  --m-sidebar: rgba(242, 242, 246, {s_light:.3});\n\
  --m-bar: rgba(250, 250, 252, {b_light:.3});\n\
  --m-bar-fade: linear-gradient(to bottom, rgba(255, 255, 255, 0), rgba(255, 255, 255, {bar_fade_mid:.3}) 45%, rgba(255, 255, 255, {bar_fade_end:.3}));\n\
  --m-header-fade: linear-gradient(to bottom, rgba(255, 255, 255, {hdr_fade_top:.3}), rgba(255, 255, 255, {hdr_fade_mid:.3}) 62%, rgba(255, 255, 255, 0));\n\
}}\n\
\n\
window.music box.music-content-column,\n\
window.music box.music-content-column:backdrop {{\n\
  background-color: rgba(255, 255, 255, {c_light:.3});\n\
}}\n\
\n\
window.music overlay-split-view.music-split:not(.collapsed) > .sidebar-pane,\n\
window.music overlay-split-view.music-split:not(.collapsed) > .sidebar-pane:backdrop,\n\
window.music overlay-split-view.music-panel-split:not(.collapsed) > .sidebar-pane,\n\
window.music overlay-split-view.music-panel-split:not(.collapsed) > .sidebar-pane:backdrop {{\n\
  background-color: rgba(242, 242, 246, {s_light:.3});\n\
}}\n\
\n\
window.music box.music-player-bar {{\n\
  background-color: rgba(250, 250, 252, {b_light:.3});\n\
}}\n\
\n\
window.music.music-eq,\n\
window.music.music-eq:backdrop {{\n\
  background-color: rgba(245, 245, 247, {c_light:.3});\n\
}}\n\
\n\
@media (prefers-color-scheme: dark) {{\n\
  window.music.music-window,\n\
  window.music.music-window:backdrop {{\n\
    --m-canvas: rgba(28, 29, 33, {c_dark:.3});\n\
    --m-sidebar: rgba(41, 43, 50, {s_dark:.3});\n\
    --m-bar: rgba(48, 49, 57, {b_dark:.3});\n\
    --m-bar-fade: linear-gradient(to bottom, rgba(28, 29, 33, 0), rgba(28, 29, 33, {bar_fade_mid:.3}) 45%, rgba(28, 29, 33, {bar_fade_end:.3}));\n\
    --m-header-fade: linear-gradient(to bottom, rgba(28, 29, 33, {hdr_fade_top:.3}), rgba(28, 29, 33, {hdr_fade_mid:.3}) 62%, rgba(28, 29, 33, 0));\n\
  }}\n\
\n\
  window.music box.music-content-column,\n\
  window.music box.music-content-column:backdrop {{\n\
    background-color: rgba(28, 29, 33, {c_dark:.3});\n\
  }}\n\
\n\
  window.music overlay-split-view.music-split:not(.collapsed) > .sidebar-pane,\n\
  window.music overlay-split-view.music-split:not(.collapsed) > .sidebar-pane:backdrop,\n\
  window.music overlay-split-view.music-panel-split:not(.collapsed) > .sidebar-pane,\n\
  window.music overlay-split-view.music-panel-split:not(.collapsed) > .sidebar-pane:backdrop {{\n\
    background-color: rgba(41, 43, 50, {s_dark:.3});\n\
  }}\n\
\n\
  window.music box.music-player-bar {{\n\
    background-color: rgba(48, 49, 57, {b_dark:.3});\n\
  }}\n\
\n\
  window.music.music-eq,\n\
  window.music.music-eq:backdrop {{\n\
    background-color: rgba(36, 37, 43, {c_dark:.3});\n\
  }}\n\
}}\n"
    )
}

pub fn css(
    selectors: &[&str],
    light_rgb: (u8, u8, u8),
    dark_rgb: (u8, u8, u8),
    tint: f64,
) -> String {
    let rule = |rgb: (u8, u8, u8), dark: bool, indent: &str| -> String {
        let value = format!("rgba({}, {}, {}, {:.3})", rgb.0, rgb.1, rgb.2, alpha(tint, dark));
        let sep = format!(",\n{indent}");
        let head = selectors.join(&sep);
        format!("{indent}{head} {{\n{indent}  background-color: {value};\n{indent}}}\n")
    };
    format!(
        "/* Liquid Glass の濃さ (glass.rs が glass-tint から作る) */\n{}\n@media (prefers-color-scheme: dark) {{\n{}}}\n",
        rule(light_rgb, false, ""),
        rule(dark_rgb, true, "  ")
    )
}

pub fn find_settings(program: &str) -> Option<gio::Settings> {
    let default = gio::SettingsSchemaSource::default();
    let mut source = default.clone();
    let directory = std::env::var(SCHEMA_DIR_ENV).ok().filter(|s| !s.is_empty());
    let mut reported = false;
    if let Some(ref dir) = directory {
        match gio::SettingsSchemaSource::from_directory(dir, default.as_ref(), false) {
            Ok(src) => source = Some(src),
            Err(err) => {
                eprintln!("{program}: {SCHEMA_DIR_ENV} ({dir}) を読めない: {err}");
                reported = true;
            }
        }
    }
    let schema = source.and_then(|s| s.lookup(SCHEMA, true));
    let Some(schema) = schema else {
        if directory.is_some() && !reported {
            eprintln!("{program}: {SCHEMA} の {KEY} が見つからない。面の濃さは固定のまま");
        }
        return None;
    };
    if !schema.has_key(KEY) {
        if directory.is_some() && !reported {
            eprintln!("{program}: {SCHEMA} の {KEY} が見つからない。面の濃さは固定のまま");
        }
        return None;
    }
    Some(gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None))
}

fn lookup_schema_in_dir(
    dir: &Path,
    default: Option<&gio::SettingsSchemaSource>,
    schema_id: &str,
    key: &str,
) -> Option<gio::Settings> {
    let src = gio::SettingsSchemaSource::from_directory(dir, default, false).ok()?;
    let schema = src.lookup(schema_id, true)?;
    if !schema.has_key(key) {
        return None;
    }
    Some(gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None))
}

fn lookup_liquid_glass_in_dir(
    dir: &Path,
    default: Option<&gio::SettingsSchemaSource>,
) -> Option<(gio::Settings, &'static str)> {
    if let Some(settings) =
        lookup_schema_in_dir(dir, default, LIQUID_GLASS_SCHEMA, LIQUID_GLASS_KEY)
    {
        return Some((settings, LIQUID_GLASS_KEY));
    }
    lookup_schema_in_dir(dir, default, LIQUID_GLASS_SCHEMA, LIQUID_GLASS_FALLBACK_KEY)
        .map(|s| (s, LIQUID_GLASS_FALLBACK_KEY))
}

pub fn find_liquid_glass_settings() -> Option<(gio::Settings, &'static str)> {
    let default = gio::SettingsSchemaSource::default();
    if let Some(dir) = std::env::var_os(LIQUID_GLASS_SCHEMA_DIR_ENV).filter(|s| !s.is_empty()) {
        if let Some(found) = lookup_liquid_glass_in_dir(Path::new(&dir), default.as_ref()) {
            return Some(found);
        }
    }
    if let Some(desktop_dir) = std::env::var_os(SCHEMA_DIR_ENV).filter(|s| !s.is_empty()) {
        if let Some(sibling) = PathBuf::from(&desktop_dir)
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join("liquid-glass@ringo.local").join("schemas"))
        {
            if let Some(found) = lookup_liquid_glass_in_dir(&sibling, default.as_ref()) {
                return Some(found);
            }
        }
    }
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    for root in dirs {
        let schema_dir = root
            .join("gnome-shell")
            .join("extensions")
            .join("liquid-glass@ringo.local")
            .join("schemas");
        if schema_dir.is_dir() {
            if let Some(found) = lookup_liquid_glass_in_dir(&schema_dir, default.as_ref()) {
                return Some(found);
            }
        }
    }
    let schema = default.and_then(|s| s.lookup(LIQUID_GLASS_SCHEMA, true))?;
    let key = if schema.has_key(LIQUID_GLASS_KEY) {
        LIQUID_GLASS_KEY
    } else if schema.has_key(LIQUID_GLASS_FALLBACK_KEY) {
        LIQUID_GLASS_FALLBACK_KEY
    } else {
        return None;
    };
    Some((
        gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None),
        key,
    ))
}

pub struct MusicGlassStyle {
    _desktop: Option<gio::Settings>,
    _liquid_glass: Option<gio::Settings>,
    pub provider: gtk::CssProvider,
    _last_css: Rc<RefCell<Option<String>>>,
}

pub fn install_music(display: &gtk::gdk::Display, priority: u32) -> Option<MusicGlassStyle> {
    let desktop = find_settings("cliamp-music");
    let liquid_glass = find_liquid_glass_settings();
    if desktop.is_none() && liquid_glass.is_none() {
        return None;
    }

    let provider = gtk::CssProvider::new();
    let last_css: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let gtk_settings = gtk::Settings::for_display(display);
    gtk_settings
        .bind_property("gtk-interface-color-scheme", &provider, "prefers-color-scheme")
        .sync_create()
        .build();

    let apply_tint = {
        let provider = provider.clone();
        let last_css = Rc::clone(&last_css);
        move |tint: f64| {
            let text = music_css(tint);
            let mut cur = last_css.borrow_mut();
            if cur.as_deref() == Some(text.as_str()) {
                return;
            }
            provider.load_from_string(&text);
            *cur = Some(text);
        }
    };

    let desktop_val = desktop
        .as_ref()
        .map(|s| (s.double(KEY), s.user_value(KEY).is_some()));
    let lg_val = liquid_glass
        .as_ref()
        .map(|(s, k)| (s.double(k), s.user_value(k).is_some()));
    let initial_tint = resolve_initial_glass_tint(desktop_val, lg_val);
    apply_tint(initial_tint);

    if let Some(ref ds) = desktop {
        let apply_cb = apply_tint.clone();
        ds.connect_changed(Some(KEY), move |s, _| {
            apply_cb(s.double(KEY));
        });
        let _ = ds.double(KEY);
    }

    let lg_handle = if let Some((lg, lg_key)) = liquid_glass {
        let apply_cb = apply_tint;
        lg.connect_changed(Some(lg_key), move |s, _| {
            apply_cb(s.double(lg_key));
        });
        let _ = lg.double(lg_key);
        Some(lg)
    } else {
        None
    };

    gtk::style_context_add_provider_for_display(display, &provider, priority);
    Some(MusicGlassStyle {
        _desktop: desktop,
        _liquid_glass: lg_handle,
        provider,
        _last_css: last_css,
    })
}

pub struct GlassStyle {
    _settings: gio::Settings,
    pub provider: gtk::CssProvider,
    _last_css: Rc<RefCell<Option<String>>>,
}

impl GlassStyle {
    pub fn new(
        settings: gio::Settings,
        selectors: Vec<&'static str>,
        light_rgb: (u8, u8, u8),
        dark_rgb: (u8, u8, u8),
    ) -> Self {
        let provider = gtk::CssProvider::new();
        let last_css: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        let reload = {
            let provider = provider.clone();
            let last_css = Rc::clone(&last_css);
            let selectors = selectors.clone();
            move |s: &gio::Settings| {
                let text = css(&selectors, light_rgb, dark_rgb, s.double(KEY));
                let mut cur = last_css.borrow_mut();
                if cur.as_deref() == Some(text.as_str()) {
                    return;
                }
                provider.load_from_string(&text);
                *cur = Some(text);
            }
        };

        let reload_cb = reload.clone();
        settings.connect_changed(Some(KEY), move |s, _| {
            reload_cb(s);
        });
        reload(&settings);

        Self {
            _settings: settings,
            provider,
            _last_css: last_css,
        }
    }
}

struct MatugenWatcher {
    _provider: gtk::CssProvider,
    _monitor: Option<gio::FileMonitor>,
    _interface: Option<gio::Settings>,
}

thread_local! {
    static MATUGEN_WATCHERS: RefCell<HashMap<usize, MatugenWatcher>> = RefCell::new(HashMap::new());
}

fn config_home_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".config"))
}

fn matugen_colors_path() -> PathBuf {
    config_home_dir().join("gtk-4.0").join("matugen-colors.css")
}

fn gtk4_base_css_path() -> PathBuf {
    config_home_dir().join("gtk-4.0").join("gtk4-ringo-base.css")
}

pub fn is_matugen_css_active(css: &str) -> bool {
    css.contains("--accent-bg-color")
}

fn native_accent_hex(native: &str) -> (&'static str, &'static str) {
    match native {
        "teal" => ("teal", "#2190a4"),
        "green" => ("green", "#3a944a"),
        "yellow" => ("yellow", "#c88800"),
        "orange" => ("orange", "#ed5b00"),
        "red" => ("red", "#e62d42"),
        "pink" => ("pink", "#d56199"),
        "purple" => ("purple", "#9141ac"),
        "slate" => ("slate", "#6f8396"),
        _ => ("blue", "#3584e4"),
    }
}

pub fn build_fixed_accent_reset_css(native: &str, base_css: Option<&str>) -> String {
    let (norm, hex) = native_accent_hex(native);
    let mut out = String::new();
    if let Some(base) = base_css {
        out.push_str(base);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(&format!(
        "\n/* Reset Matugen dynamic palette back to fixed accent ({norm}). */\n\
@define-color accent_bg_color {hex};\n\
@define-color accent_fg_color #ffffff;\n\
@define-color accent_color {hex};\n\
@define-color link_color {hex};\n\
@define-color theme_selected_bg_color {hex};\n\
@define-color theme_selected_fg_color #ffffff;\n\
@define-color destructive_bg_color #ff383c;\n\
@define-color destructive_fg_color #ffffff;\n\
@define-color error_bg_color #ff383c;\n\
@define-color error_fg_color #ffffff;\n\
@define-color window_bg_color #f5f5f7;\n\
@define-color window_fg_color rgba(0, 0, 0, 0.85);\n\
@define-color view_bg_color #ffffff;\n\
@define-color view_fg_color rgba(0, 0, 0, 0.85);\n\
@define-color headerbar_bg_color rgba(246, 246, 248, 0.80);\n\
@define-color headerbar_fg_color rgba(0, 0, 0, 0.85);\n\
@define-color headerbar_backdrop_color rgba(246, 246, 248, 0.90);\n\
@define-color sidebar_bg_color rgba(242, 242, 246, 0.92);\n\
@define-color sidebar_fg_color rgba(0, 0, 0, 0.85);\n\
@define-color sidebar_backdrop_color rgba(246, 246, 248, 0.94);\n\
@define-color secondary_sidebar_bg_color rgba(246, 246, 249, 0.92);\n\
@define-color secondary_sidebar_fg_color rgba(0, 0, 0, 0.85);\n\
@define-color secondary_sidebar_backdrop_color rgba(249, 249, 251, 0.94);\n\
@define-color card_bg_color rgba(0, 0, 0, 0.035);\n\
@define-color card_fg_color rgba(0, 0, 0, 0.85);\n\
@define-color dialog_bg_color rgba(250, 250, 252, 0.96);\n\
@define-color dialog_fg_color rgba(0, 0, 0, 0.85);\n\
@define-color popover_bg_color rgba(250, 250, 252, 0.96);\n\
@define-color popover_fg_color rgba(0, 0, 0, 0.85);\n\
:root {{\n\
  --accent-bg-color: color-mix(in srgb, var(--accent-{norm}) 72%, white);\n\
  --accent-fg-color: #1c1c1e;\n\
  --accent-color: oklab(from var(--accent-bg-color) min(l, 0.5) a b);\n\
  --macos-selection-bg-color: var(--accent-bg-color);\n\
  --macos-selection-fg-color: #1c1c1e;\n\
  --window-bg-color: #f5f5f7;\n\
  --window-fg-color: rgba(0, 0, 0, 0.85);\n\
  --view-bg-color: #ffffff;\n\
  --view-fg-color: rgba(0, 0, 0, 0.85);\n\
  --headerbar-bg-color: rgba(246, 246, 248, 0.80);\n\
  --headerbar-fg-color: rgba(0, 0, 0, 0.85);\n\
  --headerbar-backdrop-color: rgba(246, 246, 248, 0.90);\n\
  --sidebar-bg-color: rgba(242, 242, 246, 0.92);\n\
  --sidebar-fg-color: rgba(0, 0, 0, 0.85);\n\
  --sidebar-backdrop-color: rgba(246, 246, 248, 0.94);\n\
  --secondary-sidebar-bg-color: rgba(246, 246, 249, 0.92);\n\
  --secondary-sidebar-fg-color: rgba(0, 0, 0, 0.85);\n\
  --secondary-sidebar-backdrop-color: rgba(249, 249, 251, 0.94);\n\
  --card-bg-color: rgba(0, 0, 0, 0.035);\n\
  --card-fg-color: rgba(0, 0, 0, 0.85);\n\
  --dialog-bg-color: rgba(250, 250, 252, 0.96);\n\
  --dialog-fg-color: rgba(0, 0, 0, 0.85);\n\
  --popover-bg-color: rgba(250, 250, 252, 0.96);\n\
  --popover-fg-color: rgba(0, 0, 0, 0.85);\n\
  --border-color: rgba(0, 0, 0, 0.10);\n\
  --destructive-bg-color: #ff383c;\n\
  --destructive-fg-color: #ffffff;\n\
  --error-bg-color: #ff383c;\n\
  --error-fg-color: #ffffff;\n\
}}\n\
@media (prefers-color-scheme: dark) {{\n\
  @define-color window_bg_color rgb(18, 20, 27);\n\
  @define-color window_fg_color #ffffff;\n\
  @define-color view_bg_color rgb(16, 18, 24);\n\
  @define-color view_fg_color #ffffff;\n\
  @define-color headerbar_bg_color rgba(38, 41, 51, 0.64);\n\
  @define-color headerbar_fg_color #ffffff;\n\
  @define-color headerbar_backdrop_color rgba(32, 34, 43, 0.72);\n\
  @define-color sidebar_bg_color rgba(42, 45, 56, 0.58);\n\
  @define-color sidebar_fg_color #ffffff;\n\
  @define-color sidebar_backdrop_color rgba(34, 37, 46, 0.70);\n\
  @define-color secondary_sidebar_bg_color rgba(34, 37, 47, 0.64);\n\
  @define-color secondary_sidebar_fg_color #ffffff;\n\
  @define-color secondary_sidebar_backdrop_color rgba(30, 32, 40, 0.74);\n\
  @define-color card_bg_color rgba(255, 255, 255, 0.075);\n\
  @define-color card_fg_color #ffffff;\n\
  @define-color dialog_bg_color rgba(42, 45, 56, 0.86);\n\
  @define-color dialog_fg_color #ffffff;\n\
  @define-color popover_bg_color rgba(42, 45, 56, 0.86);\n\
  @define-color popover_fg_color #ffffff;\n\
  @define-color destructive_bg_color #e01b24;\n\
  @define-color error_bg_color #e01b24;\n\
  :root {{\n\
    --accent-bg-color: var(--accent-{norm});\n\
    --accent-fg-color: #ffffff;\n\
    --accent-color: oklab(from var(--accent-bg-color) max(l, 0.85) a b);\n\
    --macos-selection-bg-color: color-mix(in srgb, var(--accent-bg-color) 80%, black);\n\
    --macos-selection-fg-color: #ffffff;\n\
    --window-bg-color: rgb(18, 20, 27);\n\
    --window-fg-color: #ffffff;\n\
    --view-bg-color: rgb(16, 18, 24);\n\
    --view-fg-color: #ffffff;\n\
    --headerbar-bg-color: rgba(38, 41, 51, 0.64);\n\
    --headerbar-fg-color: #ffffff;\n\
    --headerbar-backdrop-color: rgba(32, 34, 43, 0.72);\n\
    --sidebar-bg-color: rgba(42, 45, 56, 0.58);\n\
    --sidebar-fg-color: #ffffff;\n\
    --sidebar-backdrop-color: rgba(34, 37, 46, 0.70);\n\
    --secondary-sidebar-bg-color: rgba(34, 37, 47, 0.64);\n\
    --secondary-sidebar-fg-color: #ffffff;\n\
    --secondary-sidebar-backdrop-color: rgba(30, 32, 40, 0.74);\n\
    --card-bg-color: rgba(255, 255, 255, 0.075);\n\
    --card-fg-color: #ffffff;\n\
    --dialog-bg-color: rgba(42, 45, 56, 0.86);\n\
    --dialog-fg-color: #ffffff;\n\
    --popover-bg-color: rgba(42, 45, 56, 0.86);\n\
    --popover-fg-color: #ffffff;\n\
    --border-color: rgba(255, 255, 255, 0.12);\n\
    --destructive-bg-color: #e01b24;\n\
    --destructive-fg-color: #ffffff;\n\
    --error-bg-color: #e01b24;\n\
    --error-fg-color: #ffffff;\n\
  }}\n\
}}\n"
    ));
    out
}

fn reload_matugen_provider(
    provider: &gtk::CssProvider,
    path: &Path,
    started_with_matugen: bool,
    interface: Option<&gio::Settings>,
    last_css: &RefCell<Option<String>>,
) {
    let next = match std::fs::read_to_string(path) {
        Ok(css) if is_matugen_css_active(&css) => css,
        _ if started_with_matugen => {
            let native = interface
                .map(|s| s.string("accent-color").to_string())
                .unwrap_or_else(|| "blue".to_string());
            let base_css = std::fs::read_to_string(gtk4_base_css_path()).ok();
            build_fixed_accent_reset_css(&native, base_css.as_deref())
        }
        _ => String::new(),
    };
    let mut guard = last_css.borrow_mut();
    if guard.as_deref() == Some(next.as_str()) {
        return;
    }
    provider.load_from_string(&next);
    *guard = Some(next);
}

pub fn ensure_matugen_live_reload(display: &gtk::gdk::Display) {
    let key = display.as_ptr() as usize;
    let already = MATUGEN_WATCHERS.with(|m| m.borrow().contains_key(&key));
    if already {
        return;
    }

    let path = matugen_colors_path();
    let started_with_matugen = std::fs::read_to_string(&path)
        .map(|s| is_matugen_css_active(&s))
        .unwrap_or(false);
    let interface = gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup("org.gnome.desktop.interface", true))
        .filter(|s| s.has_key("accent-color"))
        .map(|schema| gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None));

    let provider = gtk::CssProvider::new();
    let last_css: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let settings = gtk::Settings::for_display(display);
    settings
        .bind_property("gtk-interface-color-scheme", &provider, "prefers-color-scheme")
        .sync_create()
        .build();
    reload_matugen_provider(
        &provider,
        &path,
        started_with_matugen,
        interface.as_ref(),
        &last_css,
    );
    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER,
    );

    if let Some(ref iface) = interface {
        let prov = provider.clone();
        let watch_path = path.clone();
        let last = Rc::clone(&last_css);
        iface.connect_changed(Some("accent-color"), move |s, _| {
            reload_matugen_provider(&prov, &watch_path, started_with_matugen, Some(s), &last);
        });
        let _ = iface.string("accent-color");
    }

    let monitor = path.parent().and_then(|dir| {
        let gdir = gio::File::for_path(dir);
        let mon = gdir
            .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            .ok()?;
        let prov = provider.clone();
        let watch_path = path.clone();
        let iface = interface.clone();
        let last = Rc::clone(&last_css);
        mon.connect_changed(move |_, file, other_file, event| {
            let matches_target = file.basename().as_deref()
                == Some(Path::new("matugen-colors.css"))
                || other_file.and_then(|f| f.basename()).as_deref()
                    == Some(Path::new("matugen-colors.css"));
            if !matches_target {
                return;
            }
            if matches!(
                event,
                gio::FileMonitorEvent::ChangesDoneHint
                    | gio::FileMonitorEvent::Created
                    | gio::FileMonitorEvent::Deleted
                    | gio::FileMonitorEvent::MovedIn
                    | gio::FileMonitorEvent::Renamed
                    | gio::FileMonitorEvent::Changed
            ) {
                reload_matugen_provider(
                    &prov,
                    &watch_path,
                    started_with_matugen,
                    iface.as_ref(),
                    &last,
                );
            }
        });
        Some(mon)
    });

    MATUGEN_WATCHERS.with(|m| {
        m.borrow_mut().insert(
            key,
            MatugenWatcher {
                _provider: provider,
                _monitor: monitor,
                _interface: interface,
            },
        );
    });
}

pub fn install(
    display: &gtk::gdk::Display,
    settings: Option<&gio::Settings>,
    selectors: Vec<&'static str>,
    light_rgb: (u8, u8, u8),
    dark_rgb: (u8, u8, u8),
    priority: u32,
) -> Option<GlassStyle> {
    let settings = settings?;
    let glass = GlassStyle::new(settings.clone(), selectors, light_rgb, dark_rgb);
    let gtk_settings = gtk::Settings::for_display(display);
    gtk_settings
        .bind_property("gtk-interface-color-scheme", &glass.provider, "prefers-color-scheme")
        .sync_create()
        .build();
    gtk::style_context_add_provider_for_display(display, &glass.provider, priority);
    Some(glass)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_glass_alpha() {
        assert_eq!(alpha(0.0, false), 0.62);
        assert_eq!(alpha(1.0, false), 0.97);
        assert_eq!(alpha(0.0, true), 0.75);
        assert_eq!(alpha(1.0, true), 0.97);
        assert_eq!(alpha(-1.0, false), 0.62);
        assert_eq!(alpha(2.0, true), 0.97);
        assert_eq!(alpha(f64::NAN, false), alpha(DEFAULT_TINT, false));

        assert_eq!(canvas_alpha(0.0, false), 0.55);
        assert_eq!(canvas_alpha(0.5, false), 0.76);
        assert_eq!(canvas_alpha(0.61, false), 0.806);
        assert_eq!(canvas_alpha(1.0, false), 0.97);
        assert_eq!(canvas_alpha(0.0, true), 0.58);
        assert_eq!(canvas_alpha(0.5, true), 0.775);
        assert_eq!(canvas_alpha(0.61, true), 0.818);
        assert_eq!(canvas_alpha(1.0, true), 0.97);
        assert_eq!(canvas_alpha(-1.0, true), 0.58);
        assert_eq!(canvas_alpha(2.0, false), 0.97);
        assert_eq!(canvas_alpha(f64::NAN, true), 0.775);

        assert_eq!(sidebar_alpha(0.0, false), 0.62);
        assert_eq!(sidebar_alpha(0.5, false), 0.795);
        assert_eq!(sidebar_alpha(0.61, false), 0.834);
        assert_eq!(sidebar_alpha(1.0, false), 0.97);
        assert_eq!(sidebar_alpha(0.0, true), 0.68);
        assert_eq!(sidebar_alpha(0.5, true), 0.825);
        assert_eq!(sidebar_alpha(0.61, true), 0.857);
        assert_eq!(sidebar_alpha(1.0, true), 0.97);
        assert_eq!(sidebar_alpha(f64::NAN, true), 0.825);

        assert_eq!(bar_alpha(0.0, false), 0.68);
        assert_eq!(bar_alpha(0.5, false), 0.825);
        assert_eq!(bar_alpha(0.61, false), 0.857);
        assert_eq!(bar_alpha(1.0, false), 0.97);
        assert_eq!(bar_alpha(0.0, true), 0.72);
        assert_eq!(bar_alpha(0.5, true), 0.845);
        assert_eq!(bar_alpha(0.61, true), 0.872);
        assert_eq!(bar_alpha(1.0, true), 0.97);
        assert_eq!(bar_alpha(f64::NAN, false), 0.825);
    }

    #[test]
    fn resolve_initial_glass_tint_priority() {
        assert_eq!(resolve_initial_glass_tint(Some((0.5, false)), Some((0.25, true))), 0.25);
        assert_eq!(resolve_initial_glass_tint(Some((0.35, true)), Some((0.5, false))), 0.35);
        assert_eq!(resolve_initial_glass_tint(Some((0.35, true)), Some((0.72, true))), 0.72);
        assert_eq!(resolve_initial_glass_tint(Some((0.5, false)), Some((0.61, false))), 0.61);
        assert_eq!(resolve_initial_glass_tint(Some((0.42, false)), None), 0.42);
        assert_eq!(resolve_initial_glass_tint(None, Some((0.8, true))), 0.8);
        assert_eq!(resolve_initial_glass_tint(None, None), DEFAULT_TINT);
        assert_eq!(resolve_initial_glass_tint(Some((f64::NAN, true)), None), DEFAULT_TINT);
        assert_eq!(resolve_initial_glass_tint(None, Some((1.8, true))), 1.0);
    }

    #[test]
    fn matugen_reset_css_maps_accents_and_detects_active() {
        assert!(is_matugen_css_active(":root { --accent-bg-color: #123456; }"));
        assert!(!is_matugen_css_active("/* Matugen dynamic palette inactive */"));

        let purple = build_fixed_accent_reset_css("purple", Some("/* base */\n"));
        assert!(purple.starts_with("/* base */"));
        assert!(purple.contains("--accent-purple"));
        assert!(purple.contains("@define-color accent_bg_color #9141ac;"));
        assert!(purple.contains("oklab(from var(--accent-bg-color) min(l, 0.5) a b)"));
        assert!(purple.contains("oklab(from var(--accent-bg-color) max(l, 0.85) a b)"));
        assert!(purple.contains("--window-bg-color: #f5f5f7;"));
        assert!(purple.contains("--window-bg-color: rgb(18, 20, 27);"));
        assert!(purple.contains("--border-color: rgba(0, 0, 0, 0.10);"));
        assert!(purple.contains("--border-color: rgba(255, 255, 255, 0.12);"));
        assert!(purple.contains("oklab(from var(--accent-bg-color) max(l, 0.85) a b)"));

        let slate = build_fixed_accent_reset_css("slate", None);
        assert!(slate.contains("--accent-slate"));
        assert!(slate.contains("@define-color accent_bg_color #6f8396;"));

        let unknown = build_fixed_accent_reset_css("unknown", None);
        assert!(unknown.contains("--accent-blue"));
        assert!(unknown.contains("@define-color accent_bg_color #3584e4;"));
    }

    #[test]
    fn music_css_clamps_and_targets_expected_selectors() {
        assert_eq!(music_css(-1.0), music_css(0.0));
        assert_eq!(music_css(2.0), music_css(1.0));
        assert_eq!(music_css(f64::NAN), music_css(DEFAULT_TINT));

        let css_mid = music_css(0.5);
        assert!(css_mid.contains("@media (prefers-color-scheme: dark)"));
        for expected in [
            "window.music.music-window,\nwindow.music.music-window:backdrop",
            "window.music box.music-content-column,\nwindow.music box.music-content-column:backdrop",
            "window.music overlay-split-view.music-split:not(.collapsed) > .sidebar-pane,\nwindow.music overlay-split-view.music-split:not(.collapsed) > .sidebar-pane:backdrop",
            "window.music overlay-split-view.music-panel-split:not(.collapsed) > .sidebar-pane,\nwindow.music overlay-split-view.music-panel-split:not(.collapsed) > .sidebar-pane:backdrop",
            "window.music box.music-player-bar",
            "window.music.music-eq,\nwindow.music.music-eq:backdrop",
        ] {
            assert!(css_mid.contains(expected), "missing selector: {expected}");
        }
        assert!(!css_mid.contains("music-panel-split > .content-pane"));
        assert!(!css_mid.contains("> widget.background"));

        // Ensure window.music.music-window blocks only define CSS vars, never background-color.
        let mut cursor = css_mid.as_str();
        let mut found_window_blocks = 0;
        while let Some(pos) = cursor.find("window.music.music-window") {
            let after = &cursor[pos..];
            let open = after.find('{').expect("opening brace");
            let close = after[open..].find('}').expect("closing brace") + open;
            let body = &after[open + 1..close];
            assert!(
                !body.contains("background-color"),
                "window.music.music-window must not set background-color: {body}"
            );
            found_window_blocks += 1;
            cursor = &after[close + 1..];
        }
        assert_eq!(found_window_blocks, 2);
    }

    #[test]
    fn music_css_scales_fade_alphas_with_tint() {
        let low = music_css(0.0);
        let high = music_css(1.0);

        let extract_line = |css: &str, key: &str| -> String {
            css.lines()
                .find(|line| line.trim_start().starts_with(key))
                .expect("missing fade line")
                .to_string()
        };
        let extract_last_alpha = |line: &str| -> f64 {
            let inner = line
                .trim()
                .trim_end_matches(';')
                .strip_suffix(')')
                .expect("outer closing paren");
            let end_rgba = inner.rfind(')').expect("rgba closing paren");
            let comma = inner[..end_rgba].rfind(',').expect("alpha comma");
            inner[comma + 1..end_rgba]
                .trim()
                .parse::<f64>()
                .expect("f64 alpha")
        };

        let bar_low = extract_last_alpha(&extract_line(&low, "--m-bar-fade:"));
        let bar_high = extract_last_alpha(&extract_line(&high, "--m-bar-fade:"));
        assert!(bar_low < bar_high, "bar fade {bar_low} >= {bar_high}");

        let hdr_low_line = extract_line(&low, "--m-header-fade:");
        let hdr_high_line = extract_line(&high, "--m-header-fade:");
        assert!(hdr_low_line.contains("0.369") && hdr_low_line.contains("0.342"));
        assert!(hdr_high_line.contains("0.970") && hdr_high_line.contains("0.900"));
    }

    #[test]
    fn shell_css_keeps_inner_layers_transparent() {
        let shell = include_str!("../assets/style/shell.css");
        let rule_body = |needle: &str| -> &str {
            let pos = shell.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
            let after = &shell[pos..];
            let open = after.find('{').expect("open brace");
            let close = after[open..].find('}').expect("close brace") + open;
            &after[open + 1..close]
        };

        for needle in [
            "window.music.music-window,\nwindow.music.music-window:backdrop",
            "window.music overlay-split-view.music-split > .content-pane",
            "window.music overlay-split-view.music-panel-split > .content-pane",
            "window.music overlay.music-content navigation-view,\nwindow.music overlay.music-content navigation-view-page",
            "window.music toolbarview.music-offline",
        ] {
            let body = rule_body(needle);
            assert!(
                body.contains("background-color: transparent;"),
                "expected transparent background in rule for {needle}: {body}"
            );
        }

        let canvas_body = rule_body("window.music box.music-content-column,\nwindow.music box.music-content-column:backdrop");
        assert!(
            canvas_body.contains("background-color: var(--m-canvas);"),
            "expected var(--m-canvas) on music-content-column: {canvas_body}"
        );

        for overlay_needle in [
            "window.music overlay-split-view.music-split > .overlay-pane",
            "window.music overlay-split-view.music-panel-split > .overlay-pane",
        ] {
            let body = rule_body(overlay_needle);
            assert!(
                body.contains("background-color: var(--m-sidebar-over);"),
                "expected var(--m-sidebar-over) on {overlay_needle}: {body}"
            );
        }
    }
}
