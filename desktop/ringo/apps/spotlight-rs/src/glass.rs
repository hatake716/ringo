//! 面の濃さを Liquid Glass の濃さ (設定 > 外観 のスライダー) に合わせる。
//!
//! style.css (USER + 1) の上に 2 つ目の CssProvider を 1 段上の優先度 (USER + 2) で
//! 重ね、面の background-color・方向性リム・Matugen 表面色・ハイコントラストを
//! `org.ringo.shell.extensions.desktop` の設定変化に追従して作り直す。
//! 外観 (ライト / ダーク) は GtkSettings の `gtk-interface-color-scheme` を
//! `prefers-color-scheme` に束ねて追従する。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gio::prelude::*;

pub const SCHEMA: &str = "org.ringo.shell.extensions.desktop";
pub const KEY: &str = "glass-tint";
pub const ACCENT_CHOICE_KEY: &str = "accent-color-choice";
pub const DEFAULT_TINT: f64 = 0.5;
pub const SCHEMA_DIR_ENV: &str = "RINGO_DESKTOP_SCHEMA_DIR";

const A11Y_SCHEMA: &str = "org.gnome.desktop.a11y.interface";
const HIGH_CONTRAST_KEY: &str = "high-contrast";

const LIGHT_ALPHA: (f64, f64) = (0.62, 0.35);
const DARK_ALPHA: (f64, f64) = (0.75, 0.22);

pub fn state_home_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local").join("state"))
}

pub fn matugen_palette_path() -> PathBuf {
    state_home_dir()
        .join("ringo-appearance-apply")
        .join("matugen-palette.json")
}

pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match s.len() {
        3 => {
            let mut ch = s.chars();
            let r = ch.next()?.to_digit(16)? as u8;
            let g = ch.next()?.to_digit(16)? as u8;
            let b = ch.next()?.to_digit(16)? as u8;
            Some((r * 17, g * 17, b * 17))
        }
        6 => {
            let n = u32::from_str_radix(s, 16).ok()?;
            Some((
                ((n >> 16) & 0xff) as u8,
                ((n >> 8) & 0xff) as u8,
                (n & 0xff) as u8,
            ))
        }
        _ => None,
    }
}

pub fn mix_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let u = t.clamp(0.0, 1.0);
    (
        (a.0 as f64 + (b.0 as f64 - a.0 as f64) * u)
            .round()
            .clamp(0.0, 255.0) as u8,
        (a.1 as f64 + (b.1 as f64 - a.1 as f64) * u)
            .round()
            .clamp(0.0, 255.0) as u8,
        (a.2 as f64 + (b.2 as f64 - a.2 as f64) * u)
            .round()
            .clamp(0.0, 255.0) as u8,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatugenSurfacePair {
    pub light_surface_container: Option<(u8, u8, u8)>,
    pub dark_surface_container: Option<(u8, u8, u8)>,
}

pub fn load_matugen_surface_containers(path: &Path) -> Option<MatugenSurfacePair> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if val.get("active").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let extract = |variant: &str| -> Option<(u8, u8, u8)> {
        val.get(variant)?
            .get("surface_container")?
            .as_str()
            .and_then(parse_hex_rgb)
    };
    Some(MatugenSurfacePair {
        light_surface_container: extract("light"),
        dark_surface_container: extract("dark"),
    })
}

pub fn effective_glass_rgb(
    base_light: (u8, u8, u8),
    base_dark: (u8, u8, u8),
    surfaces: Option<&MatugenSurfacePair>,
) -> ((u8, u8, u8), (u8, u8, u8)) {
    let Some(s) = surfaces else {
        return (base_light, base_dark);
    };
    let light = s
        .light_surface_container
        .map(|sc| mix_rgb(base_light, sc, 0.22))
        .unwrap_or(base_light);
    let dark = s
        .dark_surface_container
        .map(|sc| mix_rgb(base_dark, sc, 0.28))
        .unwrap_or(base_dark);
    (light, dark)
}

pub fn is_dynamic_accent_active(settings: &gio::Settings) -> bool {
    if settings
        .settings_schema()
        .is_some_and(|schema| schema.has_key(ACCENT_CHOICE_KEY))
    {
        matches!(
            settings.string(ACCENT_CHOICE_KEY).as_str(),
            "multicolor" | "manual"
        )
    } else {
        true
    }
}

pub fn find_a11y_settings() -> Option<gio::Settings> {
    gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup(A11Y_SCHEMA, true))
        .filter(|s| s.has_key(HIGH_CONTRAST_KEY))
        .map(|schema| gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None))
}

/// 濃さ tint (0..=1) の、外観ごとの面の不透明度 (小数 3 桁丸め)。
pub fn alpha(tint: f64, dark: bool) -> f64 {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        DEFAULT_TINT
    };
    let (clear, span) = if dark { DARK_ALPHA } else { LIGHT_ALPHA };
    ((clear + span * t) * 1000.0).round() / 1000.0
}

/// 面の background-color だけを書いた CSS を生成する。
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

/// Ringo Liquid Glass のパネル・ポップオーバー面の背景色と方向性リム CSS を生成する。
pub fn ringo_glass_css(
    panel_selectors: &[&str],
    popover_selectors: &[&str],
    light_rgb: (u8, u8, u8),
    dark_rgb: (u8, u8, u8),
    tint: f64,
    high_contrast: bool,
) -> String {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        DEFAULT_TINT
    };
    let pop_a = if high_contrast {
        1.0
    } else {
        (((0.88 + 0.09 * t) * 1000.0).round() / 1000.0).clamp(0.88, 0.97)
    };

    let render_variant = |rgb: (u8, u8, u8), dark: bool, indent: &str| -> String {
        let panel_a = if high_contrast { 1.0 } else { alpha(t, dark) };
        let (border_color, rim_top, rim_bottom) = if dark {
            let bc = if high_contrast {
                "rgba(255, 255, 255, 0.36)".to_string()
            } else {
                format!("rgba(255, 255, 255, {:.3})", 0.30 - 0.12 * t)
            };
            let rt = format!("rgba(255, 255, 255, {:.3})", 0.40 - 0.14 * t);
            let rb = format!("rgba(0, 0, 0, {:.3})", 0.28 - 0.06 * t);
            (bc, rt, rb)
        } else {
            let bc = if high_contrast {
                "rgba(0, 0, 0, 0.24)".to_string()
            } else {
                format!("rgba(0, 0, 0, {:.3})", 0.14 - 0.04 * t)
            };
            let rt = format!("rgba(255, 255, 255, {:.3})", 0.80 - 0.18 * t);
            let rb = format!("rgba(0, 0, 0, {:.3})", 0.16 - 0.04 * t);
            (bc, rt, rb)
        };

        let mut out = String::new();
        if !panel_selectors.is_empty() {
            let head = panel_selectors.join(&format!(",\n{indent}"));
            out.push_str(&format!(
                "{indent}{head} {{\n\
                 {indent}  background-color: rgba({}, {}, {}, {panel_a:.3});\n\
                 {indent}  border-color: {border_color};\n\
                 {indent}  border-top-color: {rim_top};\n\
                 {indent}  border-bottom-color: {rim_bottom};\n\
                 {indent}}}\n",
                rgb.0, rgb.1, rgb.2
            ));
        }
        if !popover_selectors.is_empty() {
            let head = popover_selectors.join(&format!(",\n{indent}"));
            out.push_str(&format!(
                "{indent}{head} {{\n\
                 {indent}  background-color: rgba({}, {}, {}, {pop_a:.3});\n\
                 {indent}  border-color: {border_color};\n\
                 {indent}  border-top-color: {rim_top};\n\
                 {indent}  border-bottom-color: {rim_bottom};\n\
                 {indent}}}\n",
                rgb.0, rgb.1, rgb.2
            ));
        }
        out
    };

    format!(
        "/* Ringo Liquid Glass (glass.rs: glass-tint + Matugen surface + high-contrast) */\n{}\n@media (prefers-color-scheme: dark) {{\n{}}}\n",
        render_variant(light_rgb, false, ""),
        render_variant(dark_rgb, true, "  "),
    )
}

/// glass-tint を読む gio::Settings。見つからなければ None (固定の濃さのまま)。
pub fn find_settings(program: &str) -> Option<gio::Settings> {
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
            eprintln!("{program}: {SCHEMA} の {KEY} が見つからない。面の濃さは固定のまま");
        }
        return None;
    };
    if !schema.has_key(KEY) {
        if !directory.is_empty() && !reported {
            eprintln!("{program}: {SCHEMA} の {KEY} が見つからない。面の濃さは固定のまま");
        }
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

/// glass-tint・Matugen 表面色・ハイコントラストに合わせて面の CSS を作り直す provider。
/// settings と監視ハンドルを持ち続けることで、常駐中も外観変更に追従する。
pub struct GlassStyle {
    _settings: gio::Settings,
    _a11y_settings: Option<gio::Settings>,
    _palette_monitor: Option<gio::FileMonitor>,
    reload_fn: Rc<dyn Fn()>,
    pub provider: gtk::CssProvider,
}

impl GlassStyle {
    pub fn new(
        settings: gio::Settings,
        a11y_settings: Option<gio::Settings>,
        palette_path: PathBuf,
        panel_selectors: Vec<String>,
        popover_selectors: Vec<String>,
        base_light_rgb: (u8, u8, u8),
        base_dark_rgb: (u8, u8, u8),
    ) -> Self {
        let provider = gtk::CssProvider::new();
        let last_css: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        let reload_fn: Rc<dyn Fn()> = {
            let provider = provider.clone();
            let last_css = Rc::clone(&last_css);
            let settings = settings.clone();
            let a11y_settings = a11y_settings.clone();
            let palette_path = palette_path.clone();
            Rc::new(move || {
                let tint = settings.double(KEY);
                let high_contrast = a11y_settings
                    .as_ref()
                    .is_some_and(|a| a.boolean(HIGH_CONTRAST_KEY));
                let surfaces = if is_dynamic_accent_active(&settings) {
                    load_matugen_surface_containers(&palette_path)
                } else {
                    None
                };
                let (eff_light, eff_dark) =
                    effective_glass_rgb(base_light_rgb, base_dark_rgb, surfaces.as_ref());
                let panel_refs: Vec<&str> = panel_selectors.iter().map(|v| v.as_str()).collect();
                let popover_refs: Vec<&str> =
                    popover_selectors.iter().map(|v| v.as_str()).collect();
                let text = ringo_glass_css(
                    &panel_refs,
                    &popover_refs,
                    eff_light,
                    eff_dark,
                    tint,
                    high_contrast,
                );
                let mut guard = last_css.borrow_mut();
                if guard.as_deref() == Some(text.as_str()) {
                    return;
                }
                provider.load_from_data(&text);
                *guard = Some(text);
            })
        };

        {
            let reload = Rc::clone(&reload_fn);
            settings.connect_changed(Some(KEY), move |_, _| {
                reload();
            });
        }
        if settings
            .settings_schema()
            .is_some_and(|s| s.has_key(ACCENT_CHOICE_KEY))
        {
            let reload = Rc::clone(&reload_fn);
            settings.connect_changed(Some(ACCENT_CHOICE_KEY), move |_, _| {
                reload();
            });
            let _ = settings.string(ACCENT_CHOICE_KEY);
        }
        if let Some(ref a11y) = a11y_settings {
            let reload = Rc::clone(&reload_fn);
            a11y.connect_changed(Some(HIGH_CONTRAST_KEY), move |_, _| {
                reload();
            });
            let _ = a11y.boolean(HIGH_CONTRAST_KEY);
        }

        let palette_monitor = palette_path.parent().and_then(|dir| {
            let gdir = gio::File::for_path(dir);
            let mon = gdir
                .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
                .ok()?;
            let reload = Rc::clone(&reload_fn);
            mon.connect_changed(move |_, file, other_file, event| {
                let matches_target = file.basename().as_deref()
                    == Some(Path::new("matugen-palette.json"))
                    || other_file.and_then(|f| f.basename()).as_deref()
                        == Some(Path::new("matugen-palette.json"));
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
                    reload();
                }
            });
            Some(mon)
        });

        reload_fn();

        GlassStyle {
            _settings: settings,
            _a11y_settings: a11y_settings,
            _palette_monitor: palette_monitor,
            reload_fn,
            provider,
        }
    }

    pub fn reload(&self) {
        (self.reload_fn)();
    }
}

struct MatugenWatcher {
    provider: gtk::CssProvider,
    path: PathBuf,
    started_with_matugen: bool,
    last_css: Rc<RefCell<Option<String>>>,
    interface: Option<gio::Settings>,
    _monitor: Option<gio::FileMonitor>,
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

fn native_accent_hex(name: &str) -> (&'static str, &'static str) {
    match name {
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
  @define-color sidebar_backdrop-color rgba(34, 37, 46, 0.70);\n\
  @define-color secondary_sidebar_bg_color rgba(34, 37, 47, 0.64);\n\
  @define-color secondary_sidebar_fg_color #ffffff;\n\
  @define-color secondary_sidebar_backdrop-color rgba(30, 32, 40, 0.74);\n\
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
    provider.load_from_data(&next);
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
                provider,
                path,
                started_with_matugen,
                last_css,
                interface,
                _monitor: monitor,
            },
        );
    });
}

pub fn refresh_accent_style(display: &gtk::gdk::Display) {
    ensure_matugen_live_reload(display);
    let key = display.as_ptr() as usize;
    MATUGEN_WATCHERS.with(|m| {
        if let Some(watcher) = m.borrow().get(&key) {
            reload_matugen_provider(
                &watcher.provider,
                &watcher.path,
                watcher.started_with_matugen,
                watcher.interface.as_ref(),
                &watcher.last_css,
            );
        }
    });
}

/// GtkSettings の gtk-interface-color-scheme を CssProvider の
/// prefers-color-scheme に束ねる (@media (prefers-color-scheme: dark) を効かせる)。
pub fn bind_color_scheme(display: &gtk::gdk::Display, provider: &gtk::CssProvider) {
    let settings = gtk::Settings::for_display(display);
    settings
        .bind_property("gtk-interface-color-scheme", provider, "prefers-color-scheme")
        .sync_create()
        .build();
    ensure_matugen_live_reload(display);
}

/// GlassStyle を作り、外観に束ねて display へ追加する。
pub fn install(
    display: &gtk::gdk::Display,
    settings: Option<gio::Settings>,
    panel_selectors: &[&str],
    popover_selectors: &[&str],
    light_rgb: (u8, u8, u8),
    dark_rgb: (u8, u8, u8),
    priority: u32,
) -> Option<GlassStyle> {
    let settings = settings?;
    let a11y_settings = find_a11y_settings();
    let palette_path = matugen_palette_path();
    let glass = GlassStyle::new(
        settings,
        a11y_settings,
        palette_path,
        panel_selectors.iter().map(|s| (*s).to_string()).collect(),
        popover_selectors.iter().map(|s| (*s).to_string()).collect(),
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
    fn alpha_matches_python_formula() {
        assert_eq!(alpha(0.0, false), 0.62);
        assert_eq!(alpha(1.0, false), 0.97);
        assert_eq!(alpha(0.6, false), 0.83);
        assert_eq!(alpha(0.0, true), 0.75);
        assert_eq!(alpha(1.0, true), 0.97);
        assert_eq!(alpha(0.6, true), 0.882);
        assert_eq!(alpha(f64::NAN, false), alpha(DEFAULT_TINT, false));
        assert_eq!(alpha(-1.0, true), 0.75);
        assert_eq!(alpha(2.0, true), 0.97);
    }

    #[test]
    fn css_contains_light_and_dark_rules() {
        let rendered = css(&[".spotlight-panel"], (246, 246, 248), (38, 41, 49), 0.6);
        assert!(rendered.contains("background-color: rgba(246, 246, 248, 0.830);"));
        assert!(rendered.contains("@media (prefers-color-scheme: dark)"));
        assert!(rendered.contains("background-color: rgba(38, 41, 49, 0.882);"));
    }

    #[test]
    fn parse_and_mix_rgb_match_ringo_ui_contract() {
        assert_eq!(parse_hex_rgb("#f6f6f8"), Some((246, 246, 248)));
        assert_eq!(parse_hex_rgb("262931"), Some((38, 41, 49)));
        assert_eq!(parse_hex_rgb("#abc"), Some((0xaa, 0xbb, 0xcc)));
        assert_eq!(parse_hex_rgb("invalid"), None);

        assert_eq!(mix_rgb((0, 0, 0), (100, 200, 255), 0.0), (0, 0, 0));
        assert_eq!(mix_rgb((0, 0, 0), (100, 200, 255), 1.0), (100, 200, 255));
        assert_eq!(mix_rgb((246, 246, 248), (246, 235, 242), 0.22), (246, 244, 247));
        assert_eq!(mix_rgb((38, 41, 49), (35, 30, 35), 0.28), (37, 38, 45));
    }

    #[test]
    fn matugen_surface_containers_load_only_when_active() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlight-glass-test-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("matugen-palette.json");

        assert!(load_matugen_surface_containers(&path).is_none());

        std::fs::write(
            &path,
            r##"{"active":false,"light":{"surface_container":"#f6ebf2"},"dark":{"surface_container":"#231e23"}}"##,
        )
        .unwrap();
        assert!(load_matugen_surface_containers(&path).is_none());

        std::fs::write(
            &path,
            r##"{"active":true,"light":{"surface_container":"#f6ebf2"},"dark":{"surface_container":"#231e23"}}"##,
        )
        .unwrap();
        let loaded = load_matugen_surface_containers(&path).expect("active matugen surfaces");
        assert_eq!(loaded.light_surface_container, Some((0xf6, 0xeb, 0xf2)));
        assert_eq!(loaded.dark_surface_container, Some((0x23, 0x1e, 0x23)));

        let (eff_l, eff_d) =
            effective_glass_rgb((246, 246, 248), (38, 41, 49), Some(&loaded));
        assert_eq!(eff_l, (246, 244, 247));
        assert_eq!(eff_d, (37, 38, 45));

        assert_eq!(
            effective_glass_rgb((246, 246, 248), (38, 41, 49), None),
            ((246, 246, 248), (38, 41, 49))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ringo_glass_css_renders_directional_rim_popover_and_high_contrast() {
        let normal = ringo_glass_css(
            &["window.spotlight-window .spotlight-panel"],
            &["popover.spotlight-popover > contents"],
            (246, 246, 248),
            (38, 41, 49),
            0.73,
            false,
        );
        assert!(normal.contains("window.spotlight-window .spotlight-panel {"));
        assert!(normal.contains("popover.spotlight-popover > contents {"));
        assert!(normal.contains("background-color: rgba(246, 246, 248, 0.876);"));
        assert!(normal.contains("background-color: rgba(246, 246, 248, 0.946);"));
        assert!(normal.contains("border-top-color: rgba(255, 255, 255, 0.669);"));
        assert!(normal.contains("border-bottom-color: rgba(0, 0, 0, 0.131);"));
        assert!(normal.contains("@media (prefers-color-scheme: dark)"));
        assert!(normal.contains("background-color: rgba(38, 41, 49, 0.911);"));
        assert!(normal.contains("background-color: rgba(38, 41, 49, 0.946);"));
        assert!(normal.contains("border-top-color: rgba(255, 255, 255, 0.298);"));
        assert!(normal.contains("border-bottom-color: rgba(0, 0, 0, 0.236);"));

        let hc = ringo_glass_css(
            &["window.spotlight-window .spotlight-panel"],
            &["popover.spotlight-popover > contents"],
            (246, 246, 248),
            (38, 41, 49),
            0.73,
            true,
        );
        assert!(hc.contains("background-color: rgba(246, 246, 248, 1.000);"));
        assert!(hc.contains("background-color: rgba(38, 41, 49, 1.000);"));
        assert!(hc.contains("border-color: rgba(0, 0, 0, 0.24);"));
        assert!(hc.contains("border-color: rgba(255, 255, 255, 0.36);"));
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

        let unknown = build_fixed_accent_reset_css("unknown", None);
        assert!(unknown.contains("--accent-blue"));
        assert!(unknown.contains("@define-color accent_bg_color #3584e4;"));
    }
}
