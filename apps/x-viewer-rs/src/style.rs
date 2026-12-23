//! Adaptive light/dark CSS, embedded app icon, and 28px native window titlebar
//! for X Viewer (`org.nixos.XViewer`), keeping the reference dark palette under
//! `@media (prefers-color-scheme: dark)` and a bright theme in light mode.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gio::prelude::*;
use gtk::prelude::*;

const ICON_SVG: &[u8] = include_bytes!("../assets/icon.svg");

// Kept at APPLICATION priority so Ringo's USER-priority 13px Liquid Glass
// traffic-light windowcontrols rules stay intact when present.
pub const WINDOW_CONTROLS_FALLBACK_CSS: &str = r#"
.window-titlebar windowcontrols {
  margin: 0;
  padding: 0;
}

.window-titlebar windowcontrols button {
  min-width: 14px;
  min-height: 14px;
  padding: 2px;
  margin: 0 2px;
}
"#;

pub const BASE_CSS: &str = r#"
window.xviewer-root,
window.compose-root {
  --xviewer-window-bg: var(--window-bg-color, #f5f6f8);
  --xviewer-compose-bg: var(--window-bg-color, #f7f8fa);
  --xviewer-bar-bg: var(--headerbar-bg-color, #f7f8fa);
  --xviewer-col-heading-bg: var(--view-bg-color, #ffffff);
  --xviewer-canvas-bg: var(--view-bg-color, #ffffff);
  --xviewer-border: color-mix(in srgb, var(--window-fg-color, #111418) 12%, transparent);
  --xviewer-border-strong: color-mix(in srgb, var(--window-fg-color, #111418) 18%, transparent);
  --xviewer-fg: var(--window-fg-color, #111418);
  --xviewer-fg-sub: color-mix(in srgb, var(--window-fg-color, #111418) 80%, transparent);
  --xviewer-fg-muted: color-mix(in srgb, var(--window-fg-color, #111418) 62%, transparent);
  --xviewer-fg-label: color-mix(in srgb, var(--window-fg-color, #111418) 68%, transparent);
  --xviewer-fg-notice: color-mix(in srgb, var(--window-fg-color, #111418) 60%, transparent);
  --xviewer-fg-status: color-mix(in srgb, var(--window-fg-color, #111418) 54%, transparent);
  --xviewer-fg-placeholder: color-mix(in srgb, var(--window-fg-color, #111418) 50%, transparent);
  --xviewer-error: var(--error-bg-color, #c62828);
  --xviewer-btn-bg: var(--view-bg-color, #ffffff);
  --xviewer-btn-fg: var(--window-fg-color, #111418);
  --xviewer-btn-hover-bg: color-mix(in srgb, var(--window-fg-color, #111418) 8%, var(--view-bg-color, #ffffff));
  --xviewer-btn-hover-fg: var(--window-fg-color, #111418);
  --xviewer-btn-active-bg: var(--window-fg-color, #15181c);
  --xviewer-btn-active-fg: var(--view-bg-color, #ffffff);
  --xviewer-entry-bg: var(--view-bg-color, #ffffff);
  --xviewer-entry-fg: var(--window-fg-color, #111418);
  --xviewer-icon-fg: color-mix(in srgb, var(--window-fg-color, #111418) 76%, transparent);
  --xviewer-icon-hover-bg: color-mix(in srgb, var(--window-fg-color, #111418) 9%, transparent);
  --xviewer-icon-hover-fg: var(--window-fg-color, #111418);
  --xviewer-dot-blue: #0d8bf0;
  --xviewer-dot-green: #1f9d5c;
  --xviewer-dot-purple: #7c52e6;
}

@media (prefers-color-scheme: dark) {
  window.xviewer-root,
  window.compose-root {
    --xviewer-window-bg: #08090b;
    --xviewer-compose-bg: #0e1014;
    --xviewer-bar-bg: #0e1014;
    --xviewer-col-heading-bg: #101216;
    --xviewer-canvas-bg: #000000;
    --xviewer-border: #252831;
    --xviewer-border-strong: #2a2e35;
    --xviewer-fg: #f2f4f7;
    --xviewer-fg-sub: #d0d5dd;
    --xviewer-fg-muted: #929baa;
    --xviewer-fg-label: #a3adbc;
    --xviewer-fg-notice: #95a0af;
    --xviewer-fg-status: #83909f;
    --xviewer-fg-placeholder: #737e8c;
    --xviewer-error: #ff9999;
    --xviewer-btn-bg: #14171c;
    --xviewer-btn-fg: #dbe1e9;
    --xviewer-btn-hover-bg: #252a33;
    --xviewer-btn-hover-fg: #ffffff;
    --xviewer-btn-active-bg: #e7ebf0;
    --xviewer-btn-active-fg: #111318;
    --xviewer-entry-bg: #14171c;
    --xviewer-entry-fg: #f4f7fa;
    --xviewer-icon-fg: #dbe1e9;
    --xviewer-icon-hover-bg: #252a33;
    --xviewer-icon-hover-fg: #ffffff;
    --xviewer-dot-blue: #53b2ff;
    --xviewer-dot-green: #70dba4;
    --xviewer-dot-purple: #bb9cff;
  }
}

window.xviewer-root,
window.xviewer-root:backdrop {
  font-family: "Geist", "Noto Sans CJK JP", sans-serif;
  background-color: var(--xviewer-window-bg);
  color: var(--xviewer-fg);
}

window.compose-root,
window.compose-root:backdrop {
  font-family: "Geist", "Noto Sans CJK JP", sans-serif;
  background-color: var(--xviewer-compose-bg);
  color: var(--xviewer-fg);
}

.window-titlebar {
  min-height: 28px;
  padding: 0 10px;
  background-color: var(--xviewer-bar-bg);
  border-bottom: 1px solid var(--xviewer-border);
}

.window-title {
  padding: 0 4px;
  color: var(--xviewer-fg-muted);
  font-size: 11px;
}

.xviewer-toolbar {
  min-height: 36px;
  padding: 0 12px;
  background-color: var(--xviewer-bar-bg);
  border-bottom: 1px solid var(--xviewer-border);
}

.xviewer-brand-x {
  font-size: 14px;
  font-weight: 700;
  letter-spacing: 0.02em;
  color: var(--xviewer-fg);
}

.xviewer-brand-sub {
  font-size: 12px;
  font-weight: 500;
  color: var(--xviewer-fg-sub);
}

.xviewer-picker-label {
  color: var(--xviewer-fg-muted);
  font-size: 12px;
  margin-right: 4px;
}

button.xviewer-btn {
  color: var(--xviewer-btn-fg);
  border: 1px solid var(--xviewer-border-strong);
  background-color: var(--xviewer-btn-bg);
  background-image: none;
  box-shadow: none;
  border-radius: 8px;
  padding: 3px 12px;
  font-size: 12px;
  min-height: 24px;
}

button.xviewer-btn:hover,
button.xviewer-btn:active {
  background-color: var(--xviewer-btn-hover-bg);
  background-image: none;
  border-color: var(--xviewer-border-strong);
  box-shadow: none;
  color: var(--xviewer-btn-hover-fg);
}

button.xviewer-btn-active {
  background-color: var(--xviewer-btn-active-bg);
  background-image: none;
  border-color: var(--xviewer-btn-active-bg);
  box-shadow: none;
  color: var(--xviewer-btn-active-fg);
}

button.xviewer-btn-active:hover,
button.xviewer-btn-active:active {
  background-color: var(--xviewer-btn-active-bg);
  background-image: none;
  border-color: var(--xviewer-btn-active-bg);
  box-shadow: none;
  color: var(--xviewer-btn-active-fg);
}

.xviewer-custom-row {
  min-height: 48px;
  padding: 6px 20px;
  background-color: var(--xviewer-window-bg);
}

.xviewer-custom-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--xviewer-fg-label);
}

entry.xviewer-entry,
entry.xviewer-entry:focus-within {
  background-color: var(--xviewer-entry-bg);
  background-image: none;
  box-shadow: none;
  color: var(--xviewer-entry-fg);
  border: 1px solid var(--xviewer-border-strong);
  border-radius: 8px;
  min-height: 32px;
  padding: 0 12px;
  font-size: 12px;
}

.xviewer-notice {
  min-height: 24px;
  padding: 0 20px;
  font-size: 10px;
  color: var(--xviewer-fg-notice);
  background-color: var(--xviewer-window-bg);
}

.xviewer-notice-error {
  color: var(--xviewer-error);
}

.xviewer-columns {
  background-color: var(--xviewer-canvas-bg);
}

.xviewer-column {
  background-color: var(--xviewer-canvas-bg);
  border-right: 1px solid var(--xviewer-border-strong);
}

.xviewer-col-heading {
  min-height: 48px;
  padding: 5px 12px;
  background-color: var(--xviewer-col-heading-bg);
  border-top: 1px solid var(--xviewer-border);
  border-bottom: 1px solid var(--xviewer-border);
}

.xviewer-col-title {
  font-size: 13px;
  font-weight: 700;
  color: var(--xviewer-fg);
}

.xviewer-col-status {
  font-size: 9px;
  color: var(--xviewer-fg-status);
}

.xviewer-dot {
  min-width: 6px;
  min-height: 6px;
  border-radius: 3px;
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
  border-radius: 8px;
  min-width: 26px;
  min-height: 26px;
  padding: 3px 5px;
  font-size: 17px;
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

.xviewer-placeholder-box {
  background-color: var(--xviewer-canvas-bg);
}

.xviewer-placeholder {
  color: var(--xviewer-fg-placeholder);
  font-size: 13px;
  padding-top: 80px;
}

.xviewer-compose-bar {
  background-color: var(--xviewer-bar-bg);
  border-bottom: 1px solid var(--xviewer-border);
  padding: 0 12px;
  min-height: 36px;
}

.xviewer-compose-title {
  font-size: 13px;
  font-weight: 700;
  color: var(--xviewer-fg);
}

.xviewer-compose-status {
  font-size: 11px;
  color: var(--xviewer-fg-notice);
}

.xviewer-compose-cover {
  background-color: var(--xviewer-compose-bg);
}
"#;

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

pub fn install_styles(display: &gdk::Display) {
    let fallback = gtk::CssProvider::new();
    fallback.load_from_data(WINDOW_CONTROLS_FALLBACK_CSS);
    gtk::style_context_add_provider_for_display(
        display,
        &fallback,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    ensure_matugen_live_reload(display);

    let base = gtk::CssProvider::new();
    bind_color_scheme(display, &base);
    base.load_from_data(BASE_CSS);
    gtk::style_context_add_provider_for_display(
        display,
        &base,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );
}

fn filter_decoration_layout(layout: &str, allow_maximize: bool) -> String {
    if allow_maximize {
        return layout.to_string();
    }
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

fn configure_controls(controls: &gtk::WindowControls, allow_maximize: bool) {
    if !allow_maximize {
        let base = controls
            .decoration_layout()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "close,minimize,maximize:".to_string());
        controls.set_decoration_layout(Some(&filter_decoration_layout(&base, false)));
    }
    controls.set_valign(gtk::Align::Center);
    controls.set_visible(!controls.is_empty());
    controls.connect_empty_notify(|c| c.set_visible(!c.is_empty()));
}

pub fn build_titlebar(title_text: &str, allow_maximize: bool) -> gtk::WindowHandle {
    let handle = gtk::WindowHandle::new();
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bar.add_css_class("window-titlebar");

    let start_controls = gtk::WindowControls::new(gtk::PackType::Start);
    configure_controls(&start_controls, allow_maximize);
    bar.append(&start_controls);

    let title = gtk::Label::new(Some(title_text));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_valign(gtk::Align::Center);
    title.add_css_class("window-title");
    bar.append(&title);

    let end_controls = gtk::WindowControls::new(gtk::PackType::End);
    configure_controls(&end_controls, allow_maximize);
    bar.append(&end_controls);

    handle.set_child(Some(&bar));
    handle
}

pub fn build_brand_icon() -> gtk::Widget {
    let image = match gdk::Texture::from_bytes(&glib::Bytes::from_static(ICON_SVG)) {
        Ok(tex) => gtk::Image::from_paintable(Some(&tex)),
        Err(_) => gtk::Image::from_icon_name("org.nixos.XViewer"),
    };
    image.set_pixel_size(24);
    image.set_valign(gtk::Align::Center);
    image.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_and_icon_match_reference_palette() {
        assert!(BASE_CSS.contains("#08090b"));
        assert!(BASE_CSS.contains("#0e1014"));
        assert!(BASE_CSS.contains("#101216"));
        assert!(BASE_CSS.contains("#53b2ff"));
        assert!(BASE_CSS.contains("#70dba4"));
        assert!(BASE_CSS.contains("#bb9cff"));
        assert!(std::str::from_utf8(ICON_SVG).unwrap().contains("<svg"));
    }

    #[test]
    fn light_and_dark_theme_tokens_and_windowcontrols_are_separated() {
        assert!(!BASE_CSS.contains("windowcontrols"));
        assert!(WINDOW_CONTROLS_FALLBACK_CSS.contains(".window-titlebar windowcontrols"));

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
        assert_eq!(light_vars, dark_vars);
    }

    #[test]
    fn filter_decoration_layout_removes_only_maximize_when_disallowed() {
        assert_eq!(
            filter_decoration_layout("close,minimize,maximize:", false),
            "close,minimize:"
        );
        assert_eq!(
            filter_decoration_layout(":minimize,maximize,close", false),
            ":minimize,close"
        );
        assert_eq!(
            filter_decoration_layout("close,minimize,maximize:", true),
            "close,minimize,maximize:"
        );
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
