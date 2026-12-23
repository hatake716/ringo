//! 面の濃さを Liquid Glass の濃さ (設定 > 外観 のスライダー) に合わせる。
//!
//! macOS 27 の Liquid Glass のスライダー (透明 ↔ 色付き) は、macos-desktop 拡張の
//! GSettings org.ringo.shell.extensions.desktop の glass-tint (0.0〜1.0) が
//! 持つ。アプリの style.css の上に 2 つ目の CSS の provider を 1 段上の優先度で
//! 重ね、面の background-color だけを glass-tint から作り直す。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gio::prelude::*;

pub const SCHEMA: &str = "org.ringo.shell.extensions.desktop";
pub const KEY: &str = "glass-tint";
pub const DEFAULT_TINT: f64 = 0.6;
pub const SCHEMA_DIR_ENV: &str = "RINGO_DESKTOP_SCHEMA_DIR";

const LIGHT_ALPHA: (f64, f64) = (0.62, 0.35);
const DARK_ALPHA: (f64, f64) = (0.75, 0.22);

pub fn alpha(tint: f64, dark: bool) -> f64 {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        DEFAULT_TINT
    };
    let (clear, span) = if dark { DARK_ALPHA } else { LIGHT_ALPHA };
    ((clear + span * t) * 1000.0).round() / 1000.0
}

pub fn css(
    selectors: &[&str],
    light_rgb: (u8, u8, u8),
    dark_rgb: (u8, u8, u8),
    tint: f64,
) -> String {
    let rule = |rgb: (u8, u8, u8), dark: bool, indent: &str| -> String {
        let head = selectors.join(&format!(",\n{indent}"));
        let a = alpha(tint, dark);
        format!(
            "{indent}{head} {{\n{indent}  background-color: rgba({}, {}, {}, {a:.3});\n{indent}}}\n",
            rgb.0, rgb.1, rgb.2
        )
    };
    format!(
        "/* Liquid Glass の濃さ (glass.rs が glass-tint から作る) */\n{}\n@media (prefers-color-scheme: dark) {{\n{}}}\n",
        rule(light_rgb, false, ""),
        rule(dark_rgb, true, "  "),
    )
}

pub fn find_settings_for_key(program: &str, key: &str) -> Option<gio::Settings> {
    let default = gio::SettingsSchemaSource::default();
    let mut source = default.clone();
    let directory = std::env::var(SCHEMA_DIR_ENV).unwrap_or_default();
    let mut reported = false;
    if !directory.is_empty() {
        match gio::SettingsSchemaSource::from_directory(&directory, default.as_ref(), false) {
            Ok(custom) => source = Some(custom),
            Err(error) => {
                eprintln!("{program}: {SCHEMA_DIR_ENV} ({directory}) を読めない: {error}");
                reported = true;
            }
        }
    }
    let schema = source.as_ref().and_then(|s| s.lookup(SCHEMA, true));
    let Some(schema) = schema else {
        if !directory.is_empty() && !reported {
            eprintln!("{program}: {SCHEMA} の {key} が見つからない。面の濃さは固定のまま");
        }
        return None;
    };
    if !schema.has_key(key) {
        if !directory.is_empty() && !reported {
            eprintln!("{program}: {SCHEMA} の {key} が見つからない。面の濃さは固定のまま");
        }
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

pub fn find_settings(program: &str) -> Option<gio::Settings> {
    find_settings_for_key(program, KEY)
}

pub struct GlassStyle {
    settings: gio::Settings,
    pub provider: gtk::CssProvider,
    selectors: Vec<String>,
    light_rgb: (u8, u8, u8),
    dark_rgb: (u8, u8, u8),
    last_css: Rc<RefCell<Option<String>>>,
    loads: Rc<Cell<usize>>,
}

impl GlassStyle {
    pub fn new(
        settings: gio::Settings,
        selectors: Vec<String>,
        light_rgb: (u8, u8, u8),
        dark_rgb: (u8, u8, u8),
    ) -> Self {
        let provider = gtk::CssProvider::new();
        let last_css: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let loads = Rc::new(Cell::new(0));

        let reload_fn = {
            let provider = provider.clone();
            let last_css = Rc::clone(&last_css);
            let loads = Rc::clone(&loads);
            let selectors = selectors.clone();
            move |s: &gio::Settings| {
                let sel_refs: Vec<&str> = selectors.iter().map(|v| v.as_str()).collect();
                let text = css(&sel_refs, light_rgb, dark_rgb, s.double(KEY));
                let mut guard = last_css.borrow_mut();
                if guard.as_deref() == Some(text.as_str()) {
                    return;
                }
                provider.load_from_string(&text);
                *guard = Some(text);
                loads.set(loads.get() + 1);
            }
        };

        let reload_cb = reload_fn.clone();
        settings.connect_changed(Some(KEY), move |s, _key| {
            reload_cb(s);
        });
        reload_fn(&settings);

        GlassStyle {
            settings,
            provider,
            selectors,
            light_rgb,
            dark_rgb,
            last_css,
            loads,
        }
    }

    pub fn reload(&self) {
        let sel_refs: Vec<&str> = self.selectors.iter().map(|v| v.as_str()).collect();
        let text = css(
            &sel_refs,
            self.light_rgb,
            self.dark_rgb,
            self.settings.double(KEY),
        );
        let mut guard = self.last_css.borrow_mut();
        if guard.as_deref() == Some(text.as_str()) {
            return;
        }
        self.provider.load_from_string(&text);
        *guard = Some(text);
        self.loads.set(self.loads.get() + 1);
    }

    pub fn loads(&self) -> usize {
        self.loads.get()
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
    path: &std::path::Path,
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
            let matches_target = file.basename().as_deref() == Some(std::path::Path::new("matugen-colors.css"))
                || other_file
                    .and_then(|f| f.basename())
                    .as_deref()
                    == Some(std::path::Path::new("matugen-colors.css"));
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
                reload_matugen_provider(&prov, &watch_path, started_with_matugen, iface.as_ref(), &last);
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

pub fn bind_color_scheme(display: &gtk::gdk::Display, provider: &gtk::CssProvider) {
    let settings = gtk::Settings::for_display(display);
    settings
        .bind_property("gtk-interface-color-scheme", provider, "prefers-color-scheme")
        .sync_create()
        .build();
    ensure_matugen_live_reload(display);
}

pub fn install(
    display: &gtk::gdk::Display,
    settings: Option<gio::Settings>,
    selectors: &[&str],
    light_rgb: (u8, u8, u8),
    dark_rgb: (u8, u8, u8),
    priority: u32,
) -> Option<GlassStyle> {
    let settings = settings?;
    let glass = GlassStyle::new(
        settings,
        selectors.iter().map(|s| (*s).to_string()).collect(),
        light_rgb,
        dark_rgb,
    );
    bind_color_scheme(display, &glass.provider);
    gtk::style_context_add_provider_for_display(display, &glass.provider, priority);
    Some(glass)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formula_matches_spec() {
        for step in 0..=10 {
            let t = step as f64 / 10.0;
            let expected_light = ((0.62 + 0.35 * t) * 1000.0).round() / 1000.0;
            let expected_dark = ((0.75 + 0.22 * t) * 1000.0).round() / 1000.0;
            assert_eq!(alpha(t, false), expected_light);
            assert_eq!(alpha(t, true), expected_dark);
        }
        assert_eq!(alpha(1.0, false), 0.97);
        assert_eq!(alpha(1.0, true), 0.97);
        assert!(alpha(1.0, false) - alpha(0.0, false) >= 0.3);
        assert!(alpha(1.0, true) - alpha(0.0, true) >= 0.2);
    }

    #[test]
    fn bad_values_fall_back() {
        for dark in [false, true] {
            assert_eq!(alpha(-1.0, dark), alpha(0.0, dark));
            assert_eq!(alpha(2.0, dark), alpha(1.0, dark));
            assert_eq!(alpha(f64::NAN, dark), alpha(DEFAULT_TINT, dark));
        }
    }

    #[test]
    fn css_contains_light_and_dark_rules() {
        let text = css(
            &["window.about-window"],
            (246, 246, 248),
            (28, 30, 38),
            0.6,
        );
        assert!(text.contains("rgba(246, 246, 248, 0.830)"));
        assert!(text.contains("@media (prefers-color-scheme: dark)"));
        assert!(text.contains("rgba(28, 30, 38, 0.882)"));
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

        let slate = build_fixed_accent_reset_css("slate", None);
        assert!(slate.contains("--accent-slate"));
        assert!(slate.contains("@define-color accent_bg_color #6f8396;"));

        let unknown = build_fixed_accent_reset_css("unknown", None);
        assert!(unknown.contains("--accent-blue"));
        assert!(unknown.contains("@define-color accent_bg_color #3584e4;"));
    }
}
