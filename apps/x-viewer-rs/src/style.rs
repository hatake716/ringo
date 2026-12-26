//! Ringo-aligned adaptive light/dark CSS, Liquid Glass tint live sync,
//! Matugen dynamic palette live reload, and embedded app icon for X Viewer
//! (`org.nixos.XViewer`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gio::prelude::*;
use gtk::prelude::*;

const ICON_SVG: &[u8] = include_bytes!("../assets/icon.svg");

pub const GLASS_SCHEMA: &str = "org.ringo.shell.extensions.desktop";
pub const GLASS_KEY: &str = "glass-tint";
pub const DEFAULT_GLASS_TINT: f64 = 0.5;
pub const GLASS_SCHEMA_DIR_ENV: &str = "RINGO_DESKTOP_SCHEMA_DIR";

const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (38, 41, 49);
const GLASS_LIGHT_ALPHA: (f64, f64) = (0.62, 0.35);
const GLASS_DARK_ALPHA: (f64, f64) = (0.75, 0.22);

pub const BASE_CSS: &str = r#"
window.xviewer-root,
window.compose-root {
  --xviewer-window-bg: var(--window-bg-color, #f5f5f7);
  --xviewer-compose-bg: var(--window-bg-color, #f5f5f7);
  --xviewer-bar-bg: var(--headerbar-bg-color, rgba(246, 246, 248, 0.80));
  --xviewer-col-heading-bg: color-mix(in srgb, var(--view-bg-color, #ffffff) 92%, var(--window-bg-color, #f5f5f7));
  --xviewer-canvas-bg: var(--view-bg-color, #ffffff);
  --xviewer-border: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 10%, transparent);
  --xviewer-border-strong: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 16%, transparent);
  --xviewer-fg: var(--window-fg-color, rgba(0, 0, 0, 0.85));
  --xviewer-fg-muted: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 58%, transparent);
  --xviewer-fg-status: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 52%, transparent);
  --xviewer-fg-placeholder: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 50%, transparent);
  --xviewer-error: var(--error-bg-color, #ff383c);
  --xviewer-accent: var(--accent-bg-color, #0088ff);
  --xviewer-accent-fg: var(--accent-fg-color, #ffffff);
  --xviewer-seg-bg: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 6%, transparent);
  --xviewer-seg-hover: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 10%, transparent);
  --xviewer-entry-bg: color-mix(in srgb, var(--view-bg-color, #ffffff) 88%, var(--window-bg-color, #f5f5f7));
  --xviewer-entry-fg: var(--window-fg-color, rgba(0, 0, 0, 0.85));
  --xviewer-icon-fg: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 78%, transparent);
  --xviewer-icon-hover-bg: color-mix(in srgb, var(--window-fg-color, rgba(0, 0, 0, 0.85)) 9%, transparent);
  --xviewer-icon-hover-fg: var(--window-fg-color, rgba(0, 0, 0, 0.85));
  --xviewer-card-bg: var(--card-bg-color, rgba(250, 250, 252, 0.94));
  --xviewer-dot-blue: #0088ff;
  --xviewer-dot-green: #34c759;
  --xviewer-dot-purple: #af52de;
}

@media (prefers-color-scheme: dark) {
  window.xviewer-root,
  window.compose-root {
    --xviewer-window-bg: var(--window-bg-color, rgb(18, 20, 27));
    --xviewer-compose-bg: var(--window-bg-color, rgb(18, 20, 27));
    --xviewer-bar-bg: var(--headerbar-bg-color, rgba(38, 41, 49, 0.78));
    --xviewer-col-heading-bg: color-mix(in srgb, var(--view-bg-color, rgb(16, 18, 24)) 82%, var(--window-bg-color, rgb(26, 29, 37)));
    --xviewer-canvas-bg: var(--view-bg-color, rgb(16, 18, 24));
    --xviewer-border: color-mix(in srgb, var(--window-fg-color, #ffffff) 10%, transparent);
    --xviewer-border-strong: color-mix(in srgb, var(--window-fg-color, #ffffff) 16%, transparent);
    --xviewer-fg: var(--window-fg-color, rgba(255, 255, 255, 0.92));
    --xviewer-fg-muted: color-mix(in srgb, var(--window-fg-color, #ffffff) 60%, transparent);
    --xviewer-fg-status: color-mix(in srgb, var(--window-fg-color, #ffffff) 52%, transparent);
    --xviewer-fg-placeholder: color-mix(in srgb, var(--window-fg-color, #ffffff) 48%, transparent);
    --xviewer-error: var(--error-bg-color, #ff453a);
    --xviewer-accent: var(--accent-bg-color, #0a84ff);
    --xviewer-accent-fg: var(--accent-fg-color, #ffffff);
    --xviewer-seg-bg: color-mix(in srgb, var(--window-fg-color, #ffffff) 8%, transparent);
    --xviewer-seg-hover: color-mix(in srgb, var(--window-fg-color, #ffffff) 13%, transparent);
    --xviewer-entry-bg: color-mix(in srgb, var(--view-bg-color, rgb(16, 18, 24)) 78%, rgb(42, 45, 56));
    --xviewer-entry-fg: var(--window-fg-color, #ffffff);
    --xviewer-icon-fg: color-mix(in srgb, var(--window-fg-color, #ffffff) 82%, transparent);
    --xviewer-icon-hover-bg: color-mix(in srgb, var(--window-fg-color, #ffffff) 11%, transparent);
    --xviewer-icon-hover-fg: #ffffff;
    --xviewer-card-bg: var(--card-bg-color, rgba(38, 41, 49, 0.92));
    --xviewer-dot-blue: #0a84ff;
    --xviewer-dot-green: #30d158;
    --xviewer-dot-purple: #bf5af2;
  }
}

window.xviewer-root,
window.xviewer-root:backdrop {
  background-color: var(--xviewer-window-bg);
  color: var(--xviewer-fg);
}

window.compose-root,
window.compose-root:backdrop {
  background-color: var(--xviewer-compose-bg);
  color: var(--xviewer-fg);
}

window.xviewer-root toolbarview > .top-bar,
window.xviewer-root toolbarview > .bottom-bar,
window.compose-root toolbarview > .top-bar,
window.compose-root toolbarview > .bottom-bar {
  background: transparent;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  border: none;
}

headerbar.xviewer-headerbar,
headerbar.xviewer-compose-header {
  min-height: 46px;
  padding: 0 12px;
  background-color: var(--xviewer-bar-bg);
  border-bottom: 1px solid var(--xviewer-border);
  box-shadow: none;
}

.xviewer-brand-icon {
  border-radius: 5px;
}

.xviewer-brand-title {
  font-size: 13px;
  font-weight: 700;
  color: var(--xviewer-fg);
}

.xviewer-segment {
  background-color: var(--xviewer-seg-bg);
  border: 1px solid var(--xviewer-border);
  border-radius: 999px;
  padding: 2px;
}

button.xviewer-seg-btn {
  border: none;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  border-radius: 999px;
  min-height: 24px;
  min-width: 44px;
  padding: 2px 12px;
  font-size: 12px;
  font-weight: 500;
  color: var(--xviewer-fg-muted);
}

button.xviewer-seg-btn:hover {
  background-color: var(--xviewer-seg-hover);
  background-image: none;
  border-color: transparent;
  box-shadow: none;
  color: var(--xviewer-fg);
}

button.xviewer-seg-btn.xviewer-btn-active,
button.xviewer-seg-btn.xviewer-btn-active:hover,
button.xviewer-seg-btn.xviewer-btn-active:active {
  background-color: var(--xviewer-accent);
  background-image: none;
  border-color: transparent;
  box-shadow: 0 1px 4px color-mix(in srgb, var(--xviewer-accent) 28%, transparent);
  color: var(--xviewer-accent-fg);
  font-weight: 600;
}

button.xviewer-compose-btn {
  min-height: 28px;
  padding: 0 12px;
  font-size: 12px;
  font-weight: 600;
  color: var(--xviewer-accent-fg);
}

button.xviewer-btn {
  border-radius: 999px;
  min-height: 28px;
  padding: 0 14px;
  font-size: 12px;
  font-weight: 600;
}

.xviewer-custom-row {
  min-height: 44px;
  padding: 6px 14px;
  background-color: var(--xviewer-bar-bg);
  border-bottom: 1px solid var(--xviewer-border);
}

.xviewer-custom-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--xviewer-fg-muted);
}

entry.xviewer-entry {
  background-color: var(--xviewer-entry-bg);
  background-image: none;
  box-shadow: none;
  color: var(--xviewer-entry-fg);
  border: 1px solid var(--xviewer-border-strong);
  border-radius: 10px;
  min-height: 30px;
  padding: 0 12px;
  font-size: 12px;
}

entry.xviewer-entry:focus-within {
  border-color: alpha(var(--xviewer-accent), 0.72);
  box-shadow: 0 0 0 3px alpha(var(--xviewer-accent), 0.24);
}

.xviewer-statusbar {
  min-height: 26px;
  padding: 2px 14px;
  background-color: var(--xviewer-bar-bg);
  border-top: 1px solid var(--xviewer-border);
}

.xviewer-notice {
  font-size: 11px;
  color: var(--xviewer-fg-muted);
}

.xviewer-notice-error {
  color: var(--xviewer-error);
  font-weight: 600;
}

.xviewer-columns {
  background-color: var(--xviewer-canvas-bg);
}

.xviewer-column {
  background-color: var(--xviewer-canvas-bg);
  border-right: 1px solid var(--xviewer-border);
}

.xviewer-column:last-child {
  border-right: none;
}

.xviewer-col-heading {
  min-height: 44px;
  padding: 5px 12px;
  background-color: var(--xviewer-col-heading-bg);
  border-bottom: 1px solid var(--xviewer-border);
}

.xviewer-col-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--xviewer-fg);
}

.xviewer-col-status {
  font-size: 11px;
  color: var(--xviewer-fg-status);
}

.xviewer-dot {
  min-width: 7px;
  min-height: 7px;
  border-radius: 999px;
}

.dot-blue { background-color: var(--xviewer-dot-blue); }
.dot-green { background-color: var(--xviewer-dot-green); }
.dot-purple { background-color: var(--xviewer-dot-purple); }

button.xviewer-icon-btn {
  border: none;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  color: var(--xviewer-icon-fg);
  border-radius: 999px;
  min-width: 28px;
  min-height: 28px;
  padding: 0;
}

button.xviewer-icon-btn:hover,
button.xviewer-icon-btn:active {
  background-color: var(--xviewer-icon-hover-bg);
  background-image: none;
  border-color: transparent;
  box-shadow: none;
  color: var(--xviewer-icon-hover-fg);
}

button.xviewer-icon-btn:disabled {
  opacity: 0.30;
}

progressbar.xviewer-progress,
progressbar.xviewer-progress trough,
progressbar.xviewer-progress progress {
  min-height: 2px;
  border: none;
  border-radius: 0;
  box-shadow: none;
  background-image: none;
}

progressbar.xviewer-progress trough {
  background-color: transparent;
}

progressbar.xviewer-progress progress {
  background-color: var(--xviewer-accent);
}

.xviewer-placeholder-box {
  background-color: var(--xviewer-canvas-bg);
}

.xviewer-placeholder {
  color: var(--xviewer-fg-placeholder);
  font-size: 13px;
}

.xviewer-recovery-backdrop {
  background-color: color-mix(in srgb, var(--xviewer-canvas-bg) 82%, transparent);
}

.xviewer-recovery-card {
  background-color: var(--xviewer-card-bg);
  border: 1px solid var(--xviewer-border-strong);
  border-radius: 16px;
  padding: 20px 24px;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
}

.xviewer-recovery-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--xviewer-fg);
}

.xviewer-recovery-sub {
  font-size: 12px;
  color: var(--xviewer-fg-muted);
}

.xviewer-compose-error-bar {
  padding: 6px 14px;
  background-color: color-mix(in srgb, var(--xviewer-error) 12%, var(--xviewer-bar-bg));
  border-bottom: 1px solid color-mix(in srgb, var(--xviewer-error) 30%, transparent);
}

.xviewer-compose-cover {
  background-color: var(--xviewer-canvas-bg);
}
"#;

pub fn glass_alpha(tint: f64, dark: bool) -> f64 {
    let t = if tint.is_finite() {
        tint.clamp(0.0, 1.0)
    } else {
        DEFAULT_GLASS_TINT
    };
    let (clear, span) = if dark {
        GLASS_DARK_ALPHA
    } else {
        GLASS_LIGHT_ALPHA
    };
    ((clear + span * t) * 1000.0).round() / 1000.0
}

pub fn build_glass_css(tint: f64) -> String {
    let a_light = glass_alpha(tint, false);
    let a_dark = glass_alpha(tint, true);
    format!(
        "/* Liquid Glass tint sync from org.ringo.shell.extensions.desktop::glass-tint */\n\
headerbar.xviewer-headerbar,\n\
.xviewer-statusbar,\n\
headerbar.xviewer-compose-header {{\n\
  background-color: rgba({}, {}, {}, {a_light:.3});\n\
}}\n\
@media (prefers-color-scheme: dark) {{\n\
  headerbar.xviewer-headerbar,\n\
  .xviewer-statusbar,\n\
  headerbar.xviewer-compose-header {{\n\
    background-color: rgba({}, {}, {}, {a_dark:.3});\n\
  }}\n\
}}\n",
        GLASS_LIGHT_RGB.0,
        GLASS_LIGHT_RGB.1,
        GLASS_LIGHT_RGB.2,
        GLASS_DARK_RGB.0,
        GLASS_DARK_RGB.1,
        GLASS_DARK_RGB.2,
    )
}

pub fn strip_maximize_from_layout(layout: &str) -> String {
    layout
        .split(':')
        .map(|side| {
            side.split(',')
                .filter(|tok| *tok != "maximize")
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join(":")
}

fn bind_color_scheme(display: &gdk::Display, provider: &gtk::CssProvider) {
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

struct MatugenWatcher {
    _provider: gtk::CssProvider,
    _monitor: Option<gio::FileMonitor>,
    _interface: Option<gio::Settings>,
}

struct GlassWatcher {
    _provider: gtk::CssProvider,
    _settings: gio::Settings,
}

thread_local! {
    static MATUGEN_WATCHERS: RefCell<HashMap<usize, MatugenWatcher>> = RefCell::new(HashMap::new());
    static GLASS_WATCHERS: RefCell<HashMap<usize, GlassWatcher>> = RefCell::new(HashMap::new());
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
    provider.load_from_data(&next);
    *guard = Some(next);
}

fn ensure_matugen_live_reload(display: &gdk::Display) {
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
    bind_color_scheme(display, &provider);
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

fn find_glass_settings() -> Option<gio::Settings> {
    let default = gio::SettingsSchemaSource::default();
    let mut source = default.clone();
    let directory = std::env::var(GLASS_SCHEMA_DIR_ENV).unwrap_or_default();
    if !directory.is_empty() {
        if let Ok(custom) =
            gio::SettingsSchemaSource::from_directory(&directory, default.as_ref(), false)
        {
            source = Some(custom);
        }
    }
    let schema = source.as_ref().and_then(|s| s.lookup(GLASS_SCHEMA, true))?;
    if !schema.has_key(GLASS_KEY) {
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

fn ensure_glass_tint_live_reload(display: &gdk::Display) {
    let key = display.as_ptr() as usize;
    let already = GLASS_WATCHERS.with(|m| m.borrow().contains_key(&key));
    if already {
        return;
    }
    let Some(settings) = find_glass_settings() else {
        return;
    };

    let provider = gtk::CssProvider::new();
    let last_css: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    bind_color_scheme(display, &provider);

    let reload_fn = {
        let prov = provider.clone();
        let last = Rc::clone(&last_css);
        move |s: &gio::Settings| {
            let next = build_glass_css(s.double(GLASS_KEY));
            let mut guard = last.borrow_mut();
            if guard.as_deref() == Some(next.as_str()) {
                return;
            }
            prov.load_from_data(&next);
            *guard = Some(next);
        }
    };

    reload_fn(&settings);
    let reload_cb = reload_fn.clone();
    settings.connect_changed(Some(GLASS_KEY), move |s, _| {
        reload_cb(s);
    });

    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
    );

    GLASS_WATCHERS.with(|m| {
        m.borrow_mut().insert(
            key,
            GlassWatcher {
                _provider: provider,
                _settings: settings,
            },
        );
    });
}

pub fn install_styles(display: &gdk::Display) {
    ensure_matugen_live_reload(display);

    let base = gtk::CssProvider::new();
    bind_color_scheme(display, &base);
    base.load_from_data(BASE_CSS);
    gtk::style_context_add_provider_for_display(
        display,
        &base,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );

    ensure_glass_tint_live_reload(display);
}

pub fn build_brand_icon() -> gtk::Widget {
    let image = match gdk::Texture::from_bytes(&glib::Bytes::from_static(ICON_SVG)) {
        Ok(tex) => gtk::Image::from_paintable(Some(&tex)),
        Err(_) => gtk::Image::from_icon_name("org.nixos.XViewer"),
    };
    image.set_pixel_size(20);
    image.set_valign(gtk::Align::Center);
    image.add_css_class("xviewer-brand-icon");
    image.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_matches_ringo_tokens_and_avoids_windowcontrols_override() {
        assert!(!BASE_CSS.contains("windowcontrols"));
        assert!(!BASE_CSS.contains("font-family"));
        assert!(BASE_CSS.contains("--accent-bg-color"));
        assert!(BASE_CSS.contains("--window-bg-color"));
        assert!(BASE_CSS.contains("--view-bg-color"));
        assert!(BASE_CSS.contains("--headerbar-bg-color"));
        assert!(BASE_CSS.contains("progressbar.xviewer-progress"));
        assert!(std::str::from_utf8(ICON_SVG).unwrap().contains("<svg"));
    }

    #[test]
    fn light_and_dark_theme_tokens_match_between_modes() {
        let (light_part, dark_part) = BASE_CSS
            .split_once("@media (prefers-color-scheme: dark)")
            .expect("dark media query missing");
        let dark_block = dark_part
            .split_once("window.xviewer-root,")
            .expect("dark root selector missing")
            .1;
        let dark_vars_end = dark_block.find('}').expect("dark block end missing");
        let dark_vars_section = &dark_block[..dark_vars_end];

        let extract_vars = |section: &str| -> std::collections::BTreeSet<String> {
            section
                .lines()
                .filter_map(|line| {
                    let trimmed = line.trim();
                    if trimmed.starts_with("--xviewer-") {
                        trimmed.split(':').next().map(|k| k.trim().to_string())
                    } else {
                        None
                    }
                })
                .collect()
        };

        let light_vars = extract_vars(light_part);
        let dark_vars = extract_vars(dark_vars_section);
        assert!(light_vars.contains("--xviewer-bar-bg"));
        assert!(light_vars.contains("--xviewer-window-bg"));
        assert!(light_vars.contains("--xviewer-accent"));
        assert_eq!(light_vars, dark_vars);
    }

    #[test]
    fn glass_alpha_and_css_match_ringo_common_glass_spec() {
        for step in 0..=10 {
            let t = step as f64 / 10.0;
            let expected_light = ((0.62 + 0.35 * t) * 1000.0).round() / 1000.0;
            let expected_dark = ((0.75 + 0.22 * t) * 1000.0).round() / 1000.0;
            assert_eq!(glass_alpha(t, false), expected_light);
            assert_eq!(glass_alpha(t, true), expected_dark);
        }
        assert_eq!(glass_alpha(-1.0, false), 0.62);
        assert_eq!(glass_alpha(2.0, true), 0.97);
        assert_eq!(glass_alpha(f64::NAN, false), glass_alpha(DEFAULT_GLASS_TINT, false));

        let css = build_glass_css(0.6);
        assert!(css.contains("rgba(246, 246, 248, 0.830)"));
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        assert!(css.contains("rgba(38, 41, 49, 0.882)"));
        assert!(css.contains("headerbar.xviewer-headerbar"));
        assert!(css.contains(".xviewer-statusbar"));
        assert!(css.contains("headerbar.xviewer-compose-header"));
    }

    #[test]
    fn strip_maximize_from_layout_removes_only_maximize() {
        assert_eq!(
            strip_maximize_from_layout("close,minimize,maximize:"),
            "close,minimize:"
        );
        assert_eq!(
            strip_maximize_from_layout(":minimize,maximize,close"),
            ":minimize,close"
        );
        assert_eq!(strip_maximize_from_layout("close:"), "close:");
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
