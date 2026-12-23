//! macOS-style nine-choice accent colour picker plus Manual palette / Neovim
//! colorscheme tab for the Appearance page.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gio::prelude::*;
use gtk::prelude::*;
use ringo_common::manual_palette::{ManualModeColors, ManualPaletteConfig, normalize_hex};

use crate::manual_themes;

pub const NATIVE_KEY: &str = "accent-color";
pub const CUSTOM_KEY: &str = "accent-color-choice";
pub const MULTICOLOR_NATIVE_KEY: &str = "multicolor-native-accent";
pub const MANUAL_PALETTE_KEY: &str = "manual-accent-palette";
pub const MANUAL_CHOICE: &str = "manual";
pub const SYSTEM_COLOR_LABEL: &str = "システムのカラー";
pub const MANUAL_LABEL: &str = "手動設定";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccentChoice {
    pub key: &'static str,
    pub label: &'static str,
    pub native: &'static str,
    pub light: Option<&'static str>,
    pub dark: Option<&'static str>,
}

pub const ACCENT_CHOICES: &[AccentChoice] = &[
    AccentChoice {
        key: "multicolor",
        label: "マルチカラー",
        native: "blue",
        light: None,
        dark: None,
    },
    AccentChoice {
        key: "blue",
        label: "ブルー",
        native: "blue",
        light: Some("#6ea6ec"),
        dark: Some("#0079fe"),
    },
    AccentChoice {
        key: "purple",
        label: "パープル",
        native: "purple",
        light: Some("#b076c3"),
        dark: Some("#a650a7"),
    },
    AccentChoice {
        key: "pink",
        label: "ピンク",
        native: "pink",
        light: Some("#e18db6"),
        dark: Some("#f74f9f"),
    },
    AccentChoice {
        key: "red",
        label: "レッド",
        native: "red",
        light: Some("#ed6877"),
        dark: Some("#ff5257"),
    },
    AccentChoice {
        key: "orange",
        label: "オレンジ",
        native: "orange",
        light: Some("#f28947"),
        dark: Some("#f7811a"),
    },
    AccentChoice {
        key: "yellow",
        label: "イエロー",
        native: "yellow",
        light: Some("#d7a947"),
        dark: Some("#ffc600"),
    },
    AccentChoice {
        key: "green",
        label: "グリーン",
        native: "green",
        light: Some("#71b27d"),
        dark: Some("#62ba47"),
    },
    AccentChoice {
        key: "graphite",
        label: "グラファイト",
        native: "slate",
        light: Some("#97a6b3"),
        dark: Some("#8c8c8c"),
    },
];

struct ColorRoleDef {
    key: &'static str,
    label: &'static str,
}

const COLOR_ROLES: &[ColorRoleDef] = &[
    ColorRoleDef {
        key: "primary",
        label: "アクセント",
    },
    ColorRoleDef {
        key: "on_primary",
        label: "アクセント文字",
    },
    ColorRoleDef {
        key: "secondary",
        label: "サブアクセント",
    },
    ColorRoleDef {
        key: "tertiary",
        label: "ターシャリ",
    },
    ColorRoleDef {
        key: "surface",
        label: "ウィンドウ背景",
    },
    ColorRoleDef {
        key: "surface_container",
        label: "カード / サーフェス",
    },
    ColorRoleDef {
        key: "on_surface",
        label: "テキスト",
    },
    ColorRoleDef {
        key: "on_surface_variant",
        label: "補助テキスト",
    },
    ColorRoleDef {
        key: "outline",
        label: "枠線",
    },
    ColorRoleDef {
        key: "error",
        label: "エラー / 警告",
    },
];

pub fn find_choice(key: &str) -> Option<&'static AccentChoice> {
    ACCENT_CHOICES.iter().find(|entry| entry.key == key)
}

pub fn resolve_choice_with_multicolor(
    stored: Option<&str>,
    native: Option<&str>,
    multicolor_native: Option<&str>,
) -> Option<&'static str> {
    if let Some(stored_key) = stored {
        if stored_key == MANUAL_CHOICE {
            match multicolor_native.filter(|s| !s.is_empty()) {
                None => return Some(MANUAL_CHOICE),
                Some(recorded) if native == Some(recorded) => return Some(MANUAL_CHOICE),
                Some(_) => {}
            }
        } else if let Some(entry) = find_choice(stored_key) {
            if stored_key == "multicolor" {
                match multicolor_native.filter(|s| !s.is_empty()) {
                    None => return Some("multicolor"),
                    Some(recorded) if native == Some(recorded) => return Some("multicolor"),
                    Some(_) => {}
                }
            } else if native == Some(entry.native) {
                return Some(entry.key);
            }
        }
    }
    if let Some(native_val) = native {
        if let Some(found) = ACCENT_CHOICES
            .iter()
            .find(|entry| entry.key != "multicolor" && entry.native == native_val)
        {
            return Some(found.key);
        }
    }
    None
}

#[allow(dead_code)]
pub fn resolve_choice(stored: Option<&str>, native: Option<&str>) -> Option<&'static str> {
    resolve_choice_with_multicolor(stored, native, None)
}

fn hex_to_rgba(hex: &str) -> gtk::gdk::RGBA {
    let [r, g, b] = ringo_common::color::parse_hex_rgb(hex).unwrap_or([0x0a, 0x84, 0xff]);
    gtk::gdk::RGBA::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

fn update_manual_role(
    cfg: &mut ManualPaletteConfig,
    dark: bool,
    role_key: &str,
    norm: String,
) -> bool {
    let target = if dark { &mut cfg.dark } else { &mut cfg.light };
    if target.get(role_key) == norm {
        return false;
    }
    if target.set(role_key, norm) {
        cfg.theme = None;
        true
    } else {
        false
    }
}

fn rgba_to_hex(rgba: &gtk::gdk::RGBA) -> String {
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    ringo_common::color::rgb_to_hex([to_u8(rgba.red()), to_u8(rgba.green()), to_u8(rgba.blue())])
}

pub fn build_css() -> String {
    let mut rules = String::from(
        ".macos-accent-picker {
  margin: 0;
}

.macos-accent-picker .accent-header {
  font-size: 13px;
  font-weight: 500;
  margin: 0;
}

.macos-accent-picker .accent-selected {
  font-size: 11.5px;
  opacity: 0.65;
  margin: 0;
}

.macos-accent-picker .accent-tab-bar {
  padding: 2px;
  border-radius: 9px;
  background-color: alpha(currentColor, 0.06);
  border: 1px solid alpha(currentColor, 0.08);
}

.macos-accent-picker button.accent-tab-btn {
  min-height: 24px;
  min-width: 72px;
  padding: 0 10px;
  margin: 0;
  border-radius: 7px;
  border: none;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  font-size: 12px;
  font-weight: 500;
  color: alpha(currentColor, 0.72);
  transition: background-color 120ms ease, color 120ms ease, box-shadow 120ms ease;
}

.macos-accent-picker button.accent-tab-btn:hover:not(:checked) {
  background-color: alpha(currentColor, 0.05);
  color: currentColor;
}

.macos-accent-picker button.accent-tab-btn:checked {
  background-color: var(--ss-capsule-bg, rgba(255, 255, 255, 0.85));
  color: var(--ss-fg, currentColor);
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.12);
}

.macos-accent-picker button.accent-choice {
  min-width: 24px;
  min-height: 24px;
  padding: 0;
  margin: 0;
  border-radius: 999px;
  background-image: none;
  background-color: transparent;
  border: 1px solid transparent;
  box-shadow: none;
  outline: none;
  transition: border-color 120ms ease, box-shadow 120ms ease, background-color 120ms ease;
}

.macos-accent-picker button.accent-choice:hover {
  background-color: alpha(currentColor, 0.07);
}

.macos-accent-picker button.accent-choice.multicolor:checked {
  background-color: transparent;
  border-color: alpha(var(--accent-bg-color, #6ea6ec), 0.72);
  box-shadow: 0 0 0 1px alpha(var(--accent-bg-color, #6ea6ec), 0.30);
}

@media (prefers-color-scheme: dark) {
  .macos-accent-picker button.accent-choice.multicolor:checked {
    border-color: alpha(var(--accent-bg-color, #0079fe), 0.78);
    box-shadow: 0 0 0 1px alpha(var(--accent-bg-color, #0079fe), 0.36);
  }
}

.macos-accent-picker button.accent-choice:focus-visible {
  outline: 2px solid alpha(currentColor, 0.72);
  outline-offset: 2px;
}

.macos-accent-picker .accent-swatch {
  min-width: 18px;
  min-height: 18px;
  border-radius: 999px;
  background-image: none;
  background-color: transparent;
  border: none;
  box-shadow:
    inset 0 1px rgba(255, 255, 255, 0.32),
    inset 0 0 0 1px rgba(0, 0, 0, 0.14);
}

.macos-accent-picker .accent-swatch.multicolor {
  background-image: conic-gradient(red, yellow, lime, cyan, blue, magenta, red);
  background-color: transparent;
}

.macos-accent-picker button.accent-choice.multicolor:checked .accent-swatch.multicolor {
  background-image:
    radial-gradient(circle at center, rgba(255, 255, 255, 0.96) 0, rgba(255, 255, 255, 0.96) 3.1px, transparent 3.6px),
    conic-gradient(red, yellow, lime, cyan, blue, magenta, red);
}

.macos-accent-picker .manual-mode-bar {
  padding: 2px;
  border-radius: 8px;
  background-color: alpha(currentColor, 0.06);
  border: 1px solid alpha(currentColor, 0.08);
}

.macos-accent-picker button.manual-mode-btn {
  min-height: 22px;
  padding: 0 10px;
  margin: 0;
  border-radius: 6px;
  border: none;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  font-size: 11.5px;
  font-weight: 500;
  color: alpha(currentColor, 0.70);
}

.macos-accent-picker button.manual-mode-btn:checked {
  background-color: var(--ss-capsule-bg, rgba(255, 255, 255, 0.85));
  color: var(--ss-fg, currentColor);
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.10);
}

.macos-accent-picker button.manual-action-btn {
  min-height: 26px;
  padding: 0 11px;
  border-radius: 7px;
  font-size: 11.5px;
  font-weight: 500;
  border: 1px solid var(--ss-capsule-edge, alpha(currentColor, 0.12));
  background-color: var(--ss-capsule-bg, alpha(currentColor, 0.06));
  background-image: none;
  box-shadow: none;
  color: var(--ss-fg, currentColor);
  transition: background-color 110ms ease, border-color 110ms ease, color 110ms ease, box-shadow 110ms ease, opacity 110ms ease;
}

.macos-accent-picker button.manual-action-btn.manual-reset-btn {
  min-width: 96px;
}

.macos-accent-picker button.manual-action-btn.manual-apply-btn {
  min-width: 78px;
}

.macos-accent-picker button.manual-action-btn:hover {
  background-color: var(--ss-hover, alpha(currentColor, 0.10));
  border-color: alpha(currentColor, 0.20);
}

.macos-accent-picker button.manual-action-btn:active {
  background-color: var(--ss-active, alpha(currentColor, 0.16));
  border-color: alpha(currentColor, 0.24);
  box-shadow: inset 0 1px 2px rgba(0, 0, 0, 0.16);
  opacity: 0.90;
}

.macos-accent-picker button.manual-action-btn.suggested-action {
  background-color: var(--accent-bg-color, #0079fe);
  border-color: transparent;
  color: var(--accent-fg-color, #ffffff);
}

.macos-accent-picker button.manual-action-btn.suggested-action:hover {
  box-shadow: inset 0 0 0 999px rgba(255, 255, 255, 0.14);
}

.macos-accent-picker button.manual-action-btn.suggested-action:active {
  box-shadow: inset 0 0 0 999px rgba(0, 0, 0, 0.20), inset 0 1px 3px rgba(0, 0, 0, 0.28);
  opacity: 0.92;
}

.macos-accent-picker button.manual-action-btn.feedback-done {
  background-color: #248a3d;
  border-color: transparent;
  color: #ffffff;
  box-shadow: 0 0 0 2px rgba(48, 209, 88, 0.26);
}

.macos-accent-picker button.manual-action-btn.feedback-error {
  background-color: #e62d42;
  border-color: transparent;
  color: #ffffff;
  box-shadow: 0 0 0 2px rgba(230, 45, 66, 0.26);
}

.macos-accent-picker .manual-action-feedback {
  font-size: 11px;
  font-weight: 500;
  padding: 2px 8px;
  border-radius: 999px;
  background-color: alpha(var(--accent-bg-color, #0079fe), 0.14);
  color: var(--ss-fg, currentColor);
  transition: opacity 150ms ease;
}

.macos-accent-picker .manual-action-feedback.error {
  background-color: rgba(230, 45, 66, 0.16);
  color: #e62d42;
}

@media (prefers-color-scheme: dark) {
  .macos-accent-picker button.manual-action-btn.feedback-done {
    background-color: #28a745;
    color: #ffffff;
  }

  .macos-accent-picker .manual-action-feedback.error {
    background-color: rgba(255, 69, 58, 0.20);
    color: #ff6961;
  }
}

.macos-accent-picker .manual-role-label {
  font-size: 11.5px;
  color: alpha(currentColor, 0.84);
}

.macos-accent-picker colorbutton > button,
.macos-accent-picker colordialogbutton > button {
  min-width: 28px;
  min-height: 26px;
  padding: 2px;
  border-radius: 6px;
  border: 1px solid alpha(currentColor, 0.14);
  background-image: none;
  box-shadow: none;
}

.macos-accent-picker entry.manual-hex-entry {
  min-height: 26px;
  min-width: 82px;
  padding: 0 7px;
  border-radius: 6px;
  font-family: monospace;
  font-size: 11.5px;
  background-color: var(--ss-field-bg, alpha(currentColor, 0.06));
  background-image: none;
  border: 1px solid var(--ss-field-edge, alpha(currentColor, 0.12));
  box-shadow: none;
  color: var(--ss-fg, currentColor);
}

.macos-accent-picker entry.manual-hex-entry:focus-within {
  border-color: alpha(var(--accent-bg-color, #0079fe), 0.78);
  box-shadow: 0 0 0 2px alpha(var(--accent-bg-color, #0079fe), 0.22);
}

.macos-accent-picker entry.manual-hex-entry.invalid {
  border-color: #e62d42;
  box-shadow: 0 0 0 2px rgba(230, 45, 66, 0.20);
}

.macos-accent-picker .manual-themes-heading {
  font-size: 12.5px;
  font-weight: 600;
}

.macos-accent-picker .manual-themes-count {
  font-size: 11px;
  opacity: 0.65;
}

.macos-accent-picker searchentry.manual-theme-search {
  min-height: 26px;
  padding: 0 8px;
  border-radius: 7px;
  background-color: var(--ss-field-bg, alpha(currentColor, 0.06));
  background-image: none;
  border: 1px solid var(--ss-field-edge, alpha(currentColor, 0.12));
  box-shadow: none;
  font-size: 11.5px;
  color: var(--ss-fg, currentColor);
}

.macos-accent-picker .manual-theme-scroller {
  border-radius: 10px;
  border: 1px solid alpha(currentColor, 0.08);
  background-color: alpha(currentColor, 0.025);
}

.macos-accent-picker .manual-theme-grid {
  padding: 6px;
  background-color: transparent;
}

.macos-accent-picker button.manual-theme-card {
  padding: 8px 10px;
  margin: 0;
  border-radius: 9px;
  border: 1.5px solid alpha(currentColor, 0.08);
  background-color: var(--ss-card-bg, alpha(currentColor, 0.04));
  background-image: none;
  box-shadow: none;
  color: var(--ss-fg, currentColor);
  transition: border-color 120ms ease, background-color 120ms ease, box-shadow 120ms ease;
}

.macos-accent-picker button.manual-theme-card:hover:not(.selected) {
  border-color: alpha(currentColor, 0.20);
  background-color: var(--ss-hover, alpha(currentColor, 0.07));
}

.macos-accent-picker button.manual-theme-card.selected {
  border-color: var(--accent-bg-color, #0079fe);
  background-color: alpha(var(--accent-bg-color, #0079fe), 0.10);
  box-shadow: 0 0 0 1px alpha(var(--accent-bg-color, #0079fe), 0.35);
}

.macos-accent-picker .manual-theme-name {
  font-size: 12px;
  font-weight: 600;
}

.macos-accent-picker .manual-theme-stars {
  font-size: 10.5px;
  opacity: 0.70;
}

.macos-accent-picker .manual-theme-repo {
  font-size: 10.5px;
  opacity: 0.58;
}
",
    );

    for choice in ACCENT_CHOICES {
        if choice.key == "multicolor" {
            continue;
        }
        let light_css = choice.light.unwrap_or("transparent");
        let dark_css = choice.dark.unwrap_or("transparent");
        let key = choice.key;
        rules.push_str(&format!(
            "\n.macos-accent-picker .accent-swatch.{key} {{
  background-color: {light_css};
}}

.macos-accent-picker button.accent-choice.{key}:checked {{
  border-color: alpha({light_css}, 0.72);
  box-shadow: 0 0 0 1px alpha({light_css}, 0.30);
}}

.macos-accent-picker button.accent-choice.{key}:checked .accent-swatch.{key} {{
  background-image: radial-gradient(circle at center, rgba(255, 255, 255, 0.96) 0, rgba(255, 255, 255, 0.96) 3.1px, transparent 3.6px);
}}

@media (prefers-color-scheme: dark) {{
  .macos-accent-picker .accent-swatch.{key} {{
    background-color: {dark_css};
  }}

  .macos-accent-picker button.accent-choice.{key}:checked {{
    border-color: alpha({dark_css}, 0.78);
    box-shadow: 0 0 0 1px alpha({dark_css}, 0.36);
  }}
}}
"
        ));
    }

    rules.trim().to_string()
}

thread_local! {
    static INSTALLED_DISPLAYS: RefCell<HashMap<usize, gtk::CssProvider>> = RefCell::new(HashMap::new());
}

fn install_accent_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let key = display.as_ptr() as usize;
    let already_installed = INSTALLED_DISPLAYS.with(|map| map.borrow().contains_key(&key));
    if already_installed {
        return;
    }

    let provider = gtk::CssProvider::new();
    provider.load_from_string(&build_css());
    common_glass::bind_color_scheme(&display, &provider);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 3,
    );
    INSTALLED_DISPLAYS.with(|map| {
        map.borrow_mut().insert(key, provider);
    });
}

struct RoleWidgets {
    key: &'static str,
    color_btn: gtk::ColorDialogButton,
    entry: gtk::Entry,
}

struct ThemeCard {
    theme: &'static manual_themes::NeovimColorTheme,
    flow_child: gtk::FlowBoxChild,
    button: gtk::Button,
    swatch: gtk::DrawingArea,
}

struct PickerState {
    interface: Option<gio::Settings>,
    desktop: Option<gio::Settings>,
    syncing: Cell<bool>,
    buttons: RefCell<HashMap<&'static str, gtk::ToggleButton>>,
    button_order: RefCell<Vec<&'static str>>,
    selected_label: gtk::Label,
    manual_palette: RefCell<ManualPaletteConfig>,
    edit_dark: Cell<bool>,
    mode_light_btn: gtk::ToggleButton,
    mode_dark_btn: gtk::ToggleButton,
    role_widgets: RefCell<Vec<RoleWidgets>>,
    theme_cards: RefCell<Vec<ThemeCard>>,
    theme_count_label: gtk::Label,
    debounce_id: RefCell<Option<glib::SourceId>>,
    tab_preset_btn: gtk::ToggleButton,
    tab_manual_btn: gtk::ToggleButton,
    stack: gtk::Stack,
    reset_btn: gtk::Button,
    apply_btn: gtk::Button,
    action_feedback_label: gtk::Label,
    reset_feedback_id: RefCell<Option<glib::SourceId>>,
    apply_feedback_id: RefCell<Option<glib::SourceId>>,
    status_feedback_id: RefCell<Option<glib::SourceId>>,
}

impl PickerState {
    fn has_desktop_key(&self, key: &str) -> bool {
        self.desktop
            .as_ref()
            .and_then(|d| d.settings_schema())
            .is_some_and(|s| s.has_key(key))
    }

    fn has_custom_key(&self) -> bool {
        self.has_desktop_key(CUSTOM_KEY)
    }

    fn has_manual_palette_key(&self) -> bool {
        self.has_desktop_key(MANUAL_PALETTE_KEY)
    }

    fn read_native(&self) -> Option<String> {
        self.interface
            .as_ref()
            .map(|i| i.string(NATIVE_KEY).to_string())
    }

    fn read_custom(&self) -> Option<String> {
        if !self.has_custom_key() {
            return None;
        }
        self.desktop
            .as_ref()
            .map(|d| d.string(CUSTOM_KEY).to_string())
    }

    fn read_multicolor_native(&self) -> Option<String> {
        if !self.has_desktop_key(MULTICOLOR_NATIVE_KEY) {
            return None;
        }
        self.desktop
            .as_ref()
            .map(|d| d.string(MULTICOLOR_NATIVE_KEY).to_string())
    }

    fn read_manual_palette(&self) -> Option<String> {
        if !self.has_manual_palette_key() {
            return None;
        }
        self.desktop
            .as_ref()
            .map(|d| d.string(MANUAL_PALETTE_KEY).to_string())
    }

    fn write_custom(&self, value: &str) {
        if !self.has_custom_key() {
            return;
        }
        if let Some(desktop) = &self.desktop {
            if desktop.string(CUSTOM_KEY) != value {
                let _ = desktop.set_string(CUSTOM_KEY, value);
            }
        }
    }

    fn write_multicolor_native(&self, value: &str) {
        if !self.has_desktop_key(MULTICOLOR_NATIVE_KEY) {
            return;
        }
        if let Some(desktop) = &self.desktop {
            if desktop.string(MULTICOLOR_NATIVE_KEY) != value {
                let _ = desktop.set_string(MULTICOLOR_NATIVE_KEY, value);
            }
        }
    }

    fn write_manual_palette(&self, json: &str) {
        if !self.has_manual_palette_key() {
            return;
        }
        if let Some(desktop) = &self.desktop {
            if desktop.string(MANUAL_PALETTE_KEY) != json {
                let _ = desktop.set_string(MANUAL_PALETTE_KEY, json);
            }
        }
    }

    fn write_native(&self, value: &str) {
        if let Some(interface) = &self.interface {
            if interface.string(NATIVE_KEY) != value {
                let _ = interface.set_string(NATIVE_KEY, value);
            }
        }
    }

    fn cancel_debounce(&self) {
        if let Some(id) = self.debounce_id.borrow_mut().take() {
            id.remove();
        }
    }

    fn apply_manual_palette(&self, cfg: &ManualPaletteConfig) {
        self.cancel_debounce();
        self.syncing.set(true);
        let json = cfg.to_json();
        self.write_manual_palette(&json);
        self.write_multicolor_native("");
        self.write_custom(MANUAL_CHOICE);
        self.syncing.set(false);
        self.sync_ui();
    }

    fn schedule_manual_apply(self: &Rc<Self>) {
        self.cancel_debounce();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(350), move || {
            if let Some(st) = weak.upgrade() {
                st.debounce_id.borrow_mut().take();
                let cfg = st.manual_palette.borrow().clone();
                st.apply_manual_palette(&cfg);
            }
        });
        *self.debounce_id.borrow_mut() = Some(id);
    }

    fn flash_reset_button(self: &Rc<Self>, temp_label: &str) {
        if let Some(id) = self.reset_feedback_id.borrow_mut().take() {
            id.remove();
        }
        self.reset_btn.set_label(temp_label);
        self.reset_btn.remove_css_class("feedback-error");
        self.reset_btn.add_css_class("feedback-done");
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(1400), move || {
            if let Some(st) = weak.upgrade() {
                st.reset_feedback_id.borrow_mut().take();
                st.reset_btn.set_label("既定に戻す");
                st.reset_btn.remove_css_class("feedback-done");
            }
        });
        *self.reset_feedback_id.borrow_mut() = Some(id);
    }

    fn flash_apply_button(self: &Rc<Self>, temp_label: &str, is_error: bool) {
        if let Some(id) = self.apply_feedback_id.borrow_mut().take() {
            id.remove();
        }
        self.apply_btn.set_label(temp_label);
        if is_error {
            self.apply_btn.remove_css_class("feedback-done");
            self.apply_btn.add_css_class("feedback-error");
        } else {
            self.apply_btn.remove_css_class("feedback-error");
            self.apply_btn.add_css_class("feedback-done");
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(1400), move || {
            if let Some(st) = weak.upgrade() {
                st.apply_feedback_id.borrow_mut().take();
                st.apply_btn.set_label("適用");
                st.apply_btn.remove_css_class("feedback-done");
                st.apply_btn.remove_css_class("feedback-error");
            }
        });
        *self.apply_feedback_id.borrow_mut() = Some(id);
    }

    fn show_action_feedback(self: &Rc<Self>, message: &str, is_error: bool) {
        if let Some(id) = self.status_feedback_id.borrow_mut().take() {
            id.remove();
        }
        self.action_feedback_label.set_text(message);
        if is_error {
            self.action_feedback_label.add_css_class("error");
        } else {
            self.action_feedback_label.remove_css_class("error");
        }
        self.action_feedback_label.set_visible(true);
        let timeout_ms = if is_error { 3200 } else { 2400 };
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(timeout_ms), move || {
            if let Some(st) = weak.upgrade() {
                st.status_feedback_id.borrow_mut().take();
                st.action_feedback_label.set_visible(false);
                st.action_feedback_label.set_text("");
                st.action_feedback_label.remove_css_class("error");
            }
        });
        *self.status_feedback_id.borrow_mut() = Some(id);
    }

    fn refresh_manual_fields(&self) {
        let dark = self.edit_dark.get();
        let cfg = self.manual_palette.borrow();
        let colors: &ManualModeColors = if dark { &cfg.dark } else { &cfg.light };
        let prev = self.syncing.get();
        self.syncing.set(true);
        for rw in self.role_widgets.borrow().iter() {
            let hex = colors.get(rw.key);
            if rw.entry.text().as_str() != hex {
                rw.entry.set_text(hex);
            }
            rw.entry.remove_css_class("invalid");
            rw.color_btn.set_rgba(&hex_to_rgba(hex));
        }
        self.mode_dark_btn.set_active(dark);
        self.mode_light_btn.set_active(!dark);
        self.syncing.set(prev);

        let selected_theme = cfg.theme.as_deref();
        for card in self.theme_cards.borrow().iter() {
            if selected_theme == Some(card.theme.id.as_str()) {
                card.button.add_css_class("selected");
            } else {
                card.button.remove_css_class("selected");
            }
            card.swatch.queue_draw();
        }
    }

    fn sync_subtitle(&self, selected: Option<&'static str>) {
        if selected == Some(MANUAL_CHOICE) {
            let theme_name = self
                .manual_palette
                .borrow()
                .theme
                .as_deref()
                .and_then(manual_themes::find_theme)
                .map(|t| t.name.as_str());
            if let Some(name) = theme_name {
                self.selected_label
                    .set_text(&format!("{MANUAL_LABEL} · {name}"));
            } else {
                self.selected_label.set_text(MANUAL_LABEL);
            }
        } else if let Some(entry) = selected.and_then(find_choice) {
            self.selected_label.set_text(entry.label);
        } else {
            self.selected_label.set_text(SYSTEM_COLOR_LABEL);
        }
    }

    fn sync_ui(&self) {
        let stored = self.read_custom();
        let native = self.read_native();
        let multicolor_native = self.read_multicolor_native();
        let selected = resolve_choice_with_multicolor(
            stored.as_deref(),
            native.as_deref(),
            multicolor_native.as_deref(),
        );

        self.syncing.set(true);
        for (key, button) in self.buttons.borrow().iter() {
            button.set_active(selected == Some(*key));
        }
        if let Some(raw_pal) = self.read_manual_palette() {
            if let Some(parsed) = ManualPaletteConfig::from_json(&raw_pal) {
                *self.manual_palette.borrow_mut() = parsed;
            }
        }
        self.sync_subtitle(selected);
        self.refresh_manual_fields();
        self.syncing.set(false);
    }

    fn set_tab(&self, manual: bool) {
        let prev = self.syncing.get();
        self.syncing.set(true);
        self.tab_manual_btn.set_active(manual);
        self.tab_preset_btn.set_active(!manual);
        self.stack
            .set_visible_child_name(if manual { "manual" } else { "preset" });
        self.syncing.set(prev);
    }

    fn filter_themes(&self, query: &str) {
        let q = query.trim().to_ascii_lowercase();
        let total = self.theme_cards.borrow().len();
        let mut shown = 0usize;
        for card in self.theme_cards.borrow().iter() {
            let visible = q.is_empty()
                || card.theme.name.to_ascii_lowercase().contains(&q)
                || card.theme.id.to_ascii_lowercase().contains(&q)
                || card.theme.repo.to_ascii_lowercase().contains(&q);
            card.flow_child.set_visible(visible);
            if visible {
                shown += 1;
            }
        }
        if q.is_empty() {
            self.theme_count_label
                .set_text(&format!("{total} 種類"));
        } else {
            self.theme_count_label
                .set_text(&format!("{shown} / {total} 種類"));
        }
    }
}

fn draw_theme_swatches(
    cr: &cairo::Context,
    w: i32,
    h: i32,
    colors: &ManualModeColors,
) {
    let wf = f64::from(w.max(1));
    let hf = f64::from(h.max(1));
    let samples = [
        colors.surface.as_str(),
        colors.surface_container.as_str(),
        colors.primary.as_str(),
        colors.secondary.as_str(),
        colors.tertiary.as_str(),
    ];
    let n = samples.len() as f64;
    let gap = 4.0;
    let sw = ((wf - gap * (n - 1.0)) / n).max(6.0);
    let radius = 4.0_f64.min(hf / 2.0);
    for (idx, hex) in samples.iter().enumerate() {
        let x = idx as f64 * (sw + gap);
        let [r, g, b] = ringo_common::color::parse_hex_rgb(hex).unwrap_or([128, 128, 128]);
        cr.new_sub_path();
        cr.arc(x + sw - radius, radius, radius, -std::f64::consts::FRAC_PI_2, 0.0);
        cr.arc(x + sw - radius, hf - radius, radius, 0.0, std::f64::consts::FRAC_PI_2);
        cr.arc(x + radius, hf - radius, radius, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
        cr.arc(x + radius, radius, radius, std::f64::consts::PI, 3.0 * std::f64::consts::FRAC_PI_2);
        cr.close_path();
        cr.set_source_rgb(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
        let _ = cr.fill_preserve();
        cr.set_line_width(0.8);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.16);
        let _ = cr.stroke();
    }
}

pub fn build_accent_picker(
    interface: Option<gio::Settings>,
    desktop: Option<gio::Settings>,
) -> gtk::Box {
    install_accent_css();

    let root = app_common::make_box(true, 10, "macos-accent-picker");
    root.set_hexpand(true);

    // Header row: title + subtitle on left, segmented Preset / Manual tab bar on right
    let header_row = app_common::make_box(false, 12, "");
    header_row.set_hexpand(true);

    let text_col = app_common::make_box(true, 2, "");
    text_col.set_hexpand(true);
    text_col.set_valign(gtk::Align::Center);

    let header = gtk::Label::new(Some("アクセントカラー"));
    header.set_xalign(0.0);
    header.add_css_class("accent-header");

    let selected_label = gtk::Label::new(Some(SYSTEM_COLOR_LABEL));
    selected_label.set_xalign(0.0);
    selected_label.add_css_class("accent-selected");

    text_col.append(&header);
    text_col.append(&selected_label);

    let tab_bar = app_common::make_box(false, 2, "accent-tab-bar");
    tab_bar.set_valign(gtk::Align::Center);

    let tab_preset_btn = gtk::ToggleButton::with_label("プリセット");
    tab_preset_btn.add_css_class("accent-tab-btn");
    let tab_manual_btn = gtk::ToggleButton::with_label("手動設定");
    tab_manual_btn.add_css_class("accent-tab-btn");
    tab_manual_btn.set_group(Some(&tab_preset_btn));
    tab_bar.append(&tab_preset_btn);
    tab_bar.append(&tab_manual_btn);

    header_row.append(&text_col);
    header_row.append(&tab_bar);
    root.append(&header_row);

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_transition_duration(120);
    stack.set_vhomogeneous(false);
    stack.set_hexpand(true);
    root.append(&stack);

    // --- Page 1: Preset 9 circular swatches ---
    let preset_page = app_common::make_box(false, 8, "");
    preset_page.set_valign(gtk::Align::Center);
    preset_page.set_margin_top(2);

    let preset_hint = gtk::Label::new(Some("システム配色を選択"));
    preset_hint.set_xalign(0.0);
    preset_hint.set_hexpand(true);
    preset_hint.add_css_class("accent-selected");
    preset_page.append(&preset_hint);

    let row = app_common::make_box(false, 5, "accent-row");
    row.set_valign(gtk::Align::Center);
    preset_page.append(&row);

    stack.add_named(&preset_page, Some("preset"));

    // --- Page 2: Manual color codes + Top 100 Neovim colorschemes ---
    let manual_page = app_common::make_box(true, 12, "manual-accent-page");
    manual_page.set_margin_top(4);

    let toolbar = app_common::make_box(false, 8, "");
    toolbar.set_hexpand(true);

    let mode_bar = app_common::make_box(false, 2, "manual-mode-bar");
    mode_bar.set_valign(gtk::Align::Center);
    let mode_light_btn = gtk::ToggleButton::with_label("ライト用");
    mode_light_btn.add_css_class("manual-mode-btn");
    let mode_dark_btn = gtk::ToggleButton::with_label("ダーク用");
    mode_dark_btn.add_css_class("manual-mode-btn");
    mode_dark_btn.set_group(Some(&mode_light_btn));
    mode_bar.append(&mode_light_btn);
    mode_bar.append(&mode_dark_btn);

    let toolbar_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    toolbar_spacer.set_hexpand(true);

    let action_feedback_label = gtk::Label::new(None);
    action_feedback_label.add_css_class("manual-action-feedback");
    action_feedback_label.set_valign(gtk::Align::Center);
    action_feedback_label.set_ellipsize(pango::EllipsizeMode::End);
    action_feedback_label.set_max_width_chars(24);
    action_feedback_label.set_visible(false);

    let reset_btn = gtk::Button::with_label("既定に戻す");
    reset_btn.add_css_class("manual-action-btn");
    reset_btn.add_css_class("manual-reset-btn");
    reset_btn.set_tooltip_text(Some(
        "現在表示中のモード（ライト用 / ダーク用）のカラーを既定値に戻して適用",
    ));
    let apply_btn = gtk::Button::with_label("適用");
    apply_btn.add_css_class("manual-action-btn");
    apply_btn.add_css_class("manual-apply-btn");
    apply_btn.add_css_class("suggested-action");
    apply_btn.set_tooltip_text(Some("入力中のカラーコードを検証して手動パレットを適用"));

    toolbar.append(&mode_bar);
    toolbar.append(&toolbar_spacer);
    toolbar.append(&action_feedback_label);
    toolbar.append(&reset_btn);
    toolbar.append(&apply_btn);
    manual_page.append(&toolbar);

    let grid = gtk::Grid::new();
    grid.add_css_class("manual-color-grid");
    grid.set_column_spacing(18);
    grid.set_row_spacing(8);
    grid.set_column_homogeneous(true);
    grid.set_hexpand(true);
    manual_page.append(&grid);

    let themes_sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    themes_sep.add_css_class("settings-card-sep");
    manual_page.append(&themes_sep);

    let themes_header = app_common::make_box(false, 8, "");
    themes_header.set_hexpand(true);
    let themes_title = gtk::Label::new(Some("カラーテーマ"));
    themes_title.set_xalign(0.0);
    themes_title.add_css_class("manual-themes-heading");
    let all_themes = manual_themes::neovim_themes();
    let theme_count_label = gtk::Label::new(Some(&format!("{} 種類", all_themes.len())));
    theme_count_label.set_xalign(0.0);
    theme_count_label.set_hexpand(true);
    theme_count_label.add_css_class("manual-themes-count");
    let search_entry = gtk::SearchEntry::new();
    search_entry.add_css_class("manual-theme-search");
    search_entry.set_placeholder_text(Some("テーマ名・リポジトリで検索…"));
    search_entry.set_size_request(210, -1);
    themes_header.append(&themes_title);
    themes_header.append(&theme_count_label);
    themes_header.append(&search_entry);
    manual_page.append(&themes_header);

    let flow = gtk::FlowBox::new();
    flow.add_css_class("manual-theme-grid");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_min_children_per_line(2);
    flow.set_max_children_per_line(2);
    flow.set_column_spacing(8);
    flow.set_row_spacing(8);

    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("manual-theme-scroller");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_min_content_height(300);
    scroller.set_max_content_height(360);
    scroller.set_child(Some(&flow));
    manual_page.append(&scroller);

    stack.add_named(&manual_page, Some("manual"));

    let initial_dark = interface
        .as_ref()
        .is_some_and(|i| i.string("color-scheme") == "prefer-dark");
    let initial_manual_cfg = desktop
        .as_ref()
        .filter(|d| d.settings_schema().is_some_and(|s| s.has_key(MANUAL_PALETTE_KEY)))
        .and_then(|d| ManualPaletteConfig::from_json(d.string(MANUAL_PALETTE_KEY).as_str()))
        .unwrap_or_default();

    let state = Rc::new(PickerState {
        interface,
        desktop,
        syncing: Cell::new(false),
        buttons: RefCell::new(HashMap::new()),
        button_order: RefCell::new(Vec::new()),
        selected_label,
        manual_palette: RefCell::new(initial_manual_cfg),
        edit_dark: Cell::new(initial_dark),
        mode_light_btn,
        mode_dark_btn,
        role_widgets: RefCell::new(Vec::new()),
        theme_cards: RefCell::new(Vec::new()),
        theme_count_label,
        debounce_id: RefCell::new(None),
        tab_preset_btn,
        tab_manual_btn,
        stack,
        reset_btn,
        apply_btn,
        action_feedback_label,
        reset_feedback_id: RefCell::new(None),
        apply_feedback_id: RefCell::new(None),
        status_feedback_id: RefCell::new(None),
    });

    // Populate preset 9 circular accent buttons
    let mut group: Option<gtk::ToggleButton> = None;
    for choice in ACCENT_CHOICES {
        let button = gtk::ToggleButton::new();
        button.add_css_class("accent-choice");
        button.add_css_class(choice.key);
        button.set_tooltip_text(Some(choice.label));
        button.set_can_focus(true);
        button.set_focus_on_click(true);
        button.update_property(&[gtk::accessible::Property::Label(choice.label)]);

        let swatch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        swatch.add_css_class("accent-swatch");
        swatch.add_css_class(choice.key);
        swatch.set_halign(gtk::Align::Center);
        swatch.set_valign(gtk::Align::Center);
        button.set_child(Some(&swatch));

        if let Some(first) = &group {
            button.set_group(Some(first));
        } else {
            group = Some(button.clone());
        }

        let key = choice.key;
        let state_cb = Rc::clone(&state);
        button.connect_toggled(move |btn| {
            if state_cb.syncing.get() || !btn.is_active() {
                return;
            }
            let Some(entry) = find_choice(key) else {
                return;
            };
            state_cb.cancel_debounce();
            state_cb.syncing.set(true);
            if key == "multicolor" {
                state_cb.write_multicolor_native("");
                state_cb.write_custom(key);
            } else {
                state_cb.write_custom(key);
                state_cb.write_native(entry.native);
                state_cb.write_multicolor_native("");
            }
            state_cb.syncing.set(false);
            state_cb.sync_ui();
        });

        row.append(&button);
        state.buttons.borrow_mut().insert(key, button);
        state.button_order.borrow_mut().push(key);
    }

    // Populate manual color code role grid (2 columns × 5 rows)
    for (idx, role_def) in COLOR_ROLES.iter().enumerate() {
        let cell_box = app_common::make_box(false, 8, "");
        cell_box.set_hexpand(true);

        let lbl = gtk::Label::new(Some(role_def.label));
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        lbl.add_css_class("manual-role-label");

        let dialog = gtk::ColorDialog::builder().with_alpha(false).build();
        let color_btn = gtk::ColorDialogButton::new(Some(dialog));
        color_btn.set_valign(gtk::Align::Center);

        let entry = gtk::Entry::new();
        entry.add_css_class("manual-hex-entry");
        entry.set_max_length(7);
        entry.set_width_chars(8);
        entry.set_valign(gtk::Align::Center);
        entry.set_placeholder_text(Some("#rrggbb"));
        entry.update_property(&[gtk::accessible::Property::Label(role_def.label)]);

        cell_box.append(&lbl);
        cell_box.append(&color_btn);
        cell_box.append(&entry);

        let col = (idx % 2) as i32;
        let row_idx = (idx / 2) as i32;
        grid.attach(&cell_box, col, row_idx, 1, 1);

        let role_key = role_def.key;

        // ColorDialogButton change -> update palette & apply immediately
        let st_pick = Rc::clone(&state);
        color_btn.connect_rgba_notify(move |btn| {
            if st_pick.syncing.get() {
                return;
            }
            let hex = rgba_to_hex(&btn.rgba());
            let changed = {
                let mut cfg = st_pick.manual_palette.borrow_mut();
                update_manual_role(&mut *cfg, st_pick.edit_dark.get(), role_key, hex)
            };
            if changed {
                let cfg = st_pick.manual_palette.borrow().clone();
                st_pick.apply_manual_palette(&cfg);
            }
        });

        // Entry typing -> live preview on valid 6-digit hex, debounced apply
        let st_chg = Rc::clone(&state);
        let btn_chg = color_btn.clone();
        entry.connect_changed(move |ent| {
            if st_chg.syncing.get() {
                return;
            }
            let text = ent.text().to_string();
            let trimmed = text.trim().strip_prefix('#').unwrap_or(text.trim());
            if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                if let Some(norm) = normalize_hex(&text) {
                    ent.remove_css_class("invalid");
                    st_chg.syncing.set(true);
                    btn_chg.set_rgba(&hex_to_rgba(&norm));
                    st_chg.syncing.set(false);
                    {
                        let mut cfg = st_chg.manual_palette.borrow_mut();
                        update_manual_role(&mut *cfg, st_chg.edit_dark.get(), role_key, norm);
                    }
                    st_chg.schedule_manual_apply();
                    return;
                }
            }
            if !text.trim().is_empty() {
                ent.add_css_class("invalid");
            } else {
                ent.remove_css_class("invalid");
            }
        });

        // Entry Enter -> normalize (#RGB supported) and apply immediately
        let st_act = Rc::clone(&state);
        entry.connect_activate(move |ent| {
            if let Some(norm) = normalize_hex(ent.text().as_str()) {
                ent.remove_css_class("invalid");
                {
                    let mut cfg = st_act.manual_palette.borrow_mut();
                    update_manual_role(&mut *cfg, st_act.edit_dark.get(), role_key, norm);
                }
                let cfg = st_act.manual_palette.borrow().clone();
                st_act.apply_manual_palette(&cfg);
            } else {
                st_act.refresh_manual_fields();
            }
        });

        // Focus leave -> normalize and apply or revert invalid input
        let focus_ctrl = gtk::EventControllerFocus::new();
        let st_leave = Rc::clone(&state);
        let ent_leave = entry.clone();
        focus_ctrl.connect_leave(move |_| {
            if st_leave.syncing.get() {
                return;
            }
            let raw = ent_leave.text().to_string();
            if let Some(norm) = normalize_hex(&raw) {
                let mut cfg = st_leave.manual_palette.borrow_mut();
                if update_manual_role(&mut *cfg, st_leave.edit_dark.get(), role_key, norm) {
                    let snapshot = cfg.clone();
                    drop(cfg);
                    st_leave.apply_manual_palette(&snapshot);
                } else {
                    drop(cfg);
                    st_leave.refresh_manual_fields();
                }
            } else {
                st_leave.refresh_manual_fields();
            }
        });
        entry.add_controller(focus_ctrl);

        state.role_widgets.borrow_mut().push(RoleWidgets {
            key: role_key,
            color_btn,
            entry,
        });
    }

    // Populate Top 100 Neovim colorscheme cards
    for theme in all_themes {
        let card_box = app_common::make_box(true, 4, "");
        card_box.set_hexpand(true);

        let top_row = app_common::make_box(false, 6, "");
        let name_lbl = gtk::Label::new(Some(&format!("{}. {}", theme.rank, theme.name)));
        name_lbl.set_xalign(0.0);
        name_lbl.set_hexpand(true);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        name_lbl.add_css_class("manual-theme-name");

        let stars_lbl = gtk::Label::new(Some(&format!(
            "★ {}",
            manual_themes::format_stars(theme.stars)
        )));
        stars_lbl.set_xalign(1.0);
        stars_lbl.add_css_class("manual-theme-stars");

        top_row.append(&name_lbl);
        top_row.append(&stars_lbl);

        let repo_lbl = gtk::Label::new(Some(&theme.repo));
        repo_lbl.set_xalign(0.0);
        repo_lbl.set_ellipsize(pango::EllipsizeMode::End);
        repo_lbl.add_css_class("manual-theme-repo");

        let swatch = gtk::DrawingArea::new();
        swatch.set_content_height(14);
        swatch.set_hexpand(true);
        swatch.set_margin_top(2);
        let st_draw = Rc::clone(&state);
        swatch.set_draw_func(move |_da, cr, w, h| {
            let colors = theme.colors_for_mode(st_draw.edit_dark.get());
            draw_theme_swatches(cr, w, h, colors);
        });

        card_box.append(&top_row);
        card_box.append(&repo_lbl);
        card_box.append(&swatch);

        let btn = gtk::Button::new();
        btn.add_css_class("manual-theme-card");
        btn.set_child(Some(&card_box));
        btn.set_tooltip_text(Some(&format!(
            "{} ({}) — ★{}",
            theme.name, theme.repo, theme.stars
        )));

        let st_click = Rc::clone(&state);
        btn.connect_clicked(move |_| {
            let cfg = theme.to_manual_palette();
            *st_click.manual_palette.borrow_mut() = cfg.clone();
            st_click.apply_manual_palette(&cfg);
        });

        let flow_child = gtk::FlowBoxChild::new();
        flow_child.set_child(Some(&btn));
        flow.append(&flow_child);

        state.theme_cards.borrow_mut().push(ThemeCard {
            theme,
            flow_child,
            button: btn,
            swatch,
        });
    }

    // Tab switching signals
    let st_tp = Rc::clone(&state);
    state.tab_preset_btn.connect_toggled(move |btn| {
        if !st_tp.syncing.get() && btn.is_active() {
            st_tp.set_tab(false);
        }
    });
    let st_tm = Rc::clone(&state);
    state.tab_manual_btn.connect_toggled(move |btn| {
        if !st_tm.syncing.get() && btn.is_active() {
            st_tm.set_tab(true);
        }
    });

    // Light/Dark edit mode toggle
    let st_ml = Rc::clone(&state);
    state.mode_light_btn.connect_toggled(move |btn| {
        if !st_ml.syncing.get() && btn.is_active() {
            st_ml.edit_dark.set(false);
            st_ml.refresh_manual_fields();
        }
    });
    let st_md = Rc::clone(&state);
    state.mode_dark_btn.connect_toggled(move |btn| {
        if !st_md.syncing.get() && btn.is_active() {
            st_md.edit_dark.set(true);
            st_md.refresh_manual_fields();
        }
    });

    // Reset & Apply buttons
    let st_reset = Rc::clone(&state);
    state.reset_btn.connect_clicked(move |_| {
        let edit_dark = st_reset.edit_dark.get();
        let mode_name = if edit_dark { "ダーク用" } else { "ライト用" };
        let default_colors = if edit_dark {
            ManualModeColors::default_dark()
        } else {
            ManualModeColors::default_light()
        };
        let mut cfg = st_reset.manual_palette.borrow_mut();
        let current_colors = if edit_dark { &cfg.dark } else { &cfg.light };
        let already_default = cfg.theme.is_none() && current_colors == &default_colors;
        cfg.theme = None;
        if edit_dark {
            cfg.dark = default_colors;
        } else {
            cfg.light = default_colors;
        }
        let snapshot = cfg.clone();
        drop(cfg);
        st_reset.apply_manual_palette(&snapshot);
        st_reset.flash_reset_button("戻しました ✓");
        let msg = if already_default {
            format!("{mode_name}は既に既定値です")
        } else {
            format!("{mode_name}を既定に戻しました")
        };
        st_reset.show_action_feedback(&msg, false);
    });
    let st_apply = Rc::clone(&state);
    state.apply_btn.connect_clicked(move |_| {
        let edit_dark = st_apply.edit_dark.get();
        let mode_name = if edit_dark { "ダーク用" } else { "ライト用" };
        let mut cfg = st_apply.manual_palette.borrow().clone();
        let mut any_invalid = false;
        for rw in st_apply.role_widgets.borrow().iter() {
            if let Some(norm) = normalize_hex(rw.entry.text().as_str()) {
                rw.entry.remove_css_class("invalid");
                update_manual_role(&mut cfg, edit_dark, rw.key, norm);
            } else {
                rw.entry.add_css_class("invalid");
                any_invalid = true;
            }
        }
        if any_invalid {
            st_apply.flash_apply_button("入力エラー", true);
            st_apply.show_action_feedback("無効なカラーコードがあります", true);
        } else {
            *st_apply.manual_palette.borrow_mut() = cfg.clone();
            st_apply.apply_manual_palette(&cfg);
            st_apply.flash_apply_button("適用済 ✓", false);
            let system_dark = st_apply
                .interface
                .as_ref()
                .is_some_and(|i| i.string("color-scheme") == "prefer-dark");
            let msg = if system_dark == edit_dark {
                "手動カラーを適用しました".to_string()
            } else {
                format!("{mode_name}を保存・適用しました")
            };
            st_apply.show_action_feedback(&msg, false);
        }
    });

    // Theme search filtering
    let st_search = Rc::clone(&state);
    search_entry.connect_search_changed(move |ent| {
        st_search.filter_themes(ent.text().as_str());
    });

    // External GSettings change watches
    if let Some(interface) = &state.interface {
        let state_ext = Rc::clone(&state);
        interface.connect_changed(Some(NATIVE_KEY), move |_, _| {
            if !state_ext.syncing.get() {
                state_ext.sync_ui();
            }
        });
        let state_cs = Rc::clone(&state);
        interface.connect_changed(Some("color-scheme"), move |iface, _| {
            if !state_cs.syncing.get() {
                state_cs
                    .edit_dark
                    .set(iface.string("color-scheme") == "prefer-dark");
                state_cs.refresh_manual_fields();
            }
        });
    }
    if state.has_custom_key() {
        if let Some(desktop) = &state.desktop {
            let state_ext = Rc::clone(&state);
            desktop.connect_changed(Some(CUSTOM_KEY), move |_, _| {
                if !state_ext.syncing.get() {
                    state_ext.sync_ui();
                }
            });
            if state.has_desktop_key(MULTICOLOR_NATIVE_KEY) {
                let state_mc = Rc::clone(&state);
                desktop.connect_changed(Some(MULTICOLOR_NATIVE_KEY), move |_, _| {
                    if !state_mc.syncing.get() {
                        state_mc.sync_ui();
                    }
                });
            }
            if state.has_manual_palette_key() {
                let state_mp = Rc::clone(&state);
                desktop.connect_changed(Some(MANUAL_PALETTE_KEY), move |_, _| {
                    if !state_mp.syncing.get() {
                        state_mp.sync_ui();
                    }
                });
            }
        }
    }

    let initial_stored = state.read_custom();
    let _ = state.read_native();
    let _ = state.read_multicolor_native();
    let _ = state.read_manual_palette();
    state.set_tab(initial_stored.as_deref() == Some(MANUAL_CHOICE));
    state.sync_ui();

    // Keyboard left/right/Home/End navigation for preset circular buttons
    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
    let state_keys = Rc::clone(&state);
    let root_ref = root.clone();
    key_ctrl.connect_key_pressed(move |_, keyval, _, modifiers| {
        if modifiers.intersects(
            gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::SUPER_MASK,
        ) {
            return glib::Propagation::Proceed;
        }

        let Some(focused) = root_ref.root().and_then(|r| r.focus()) else {
            return glib::Propagation::Proceed;
        };

        let buttons = state_keys.buttons.borrow();
        let current_key = buttons.iter().find_map(|(k, b)| {
            if b.upcast_ref::<gtk::Widget>() == &focused {
                Some(*k)
            } else {
                None
            }
        });
        let Some(current_key) = current_key else {
            return glib::Propagation::Proceed;
        };

        let order = state_keys.button_order.borrow();
        let Some(index) = order.iter().position(|k| *k == current_key) else {
            return glib::Propagation::Proceed;
        };
        let len = order.len();
        let target_index = match keyval {
            gtk::gdk::Key::Left | gtk::gdk::Key::KP_Left => (index + len - 1) % len,
            gtk::gdk::Key::Right | gtk::gdk::Key::KP_Right => (index + 1) % len,
            gtk::gdk::Key::Home => 0,
            gtk::gdk::Key::End => len - 1,
            _ => return glib::Propagation::Proceed,
        };

        let target_key = order[target_index];
        if let Some(target_button) = buttons.get(target_key) {
            target_button.grab_focus();
            target_button.set_active(true);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    root.add_controller(key_ctrl);

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_action_button_css_includes_feedback_states() {
        let css = build_css();
        assert!(css.contains(".macos-accent-picker button.manual-action-btn:active"));
        assert!(css.contains(".macos-accent-picker button.manual-action-btn.suggested-action:hover"));
        assert!(css.contains(".macos-accent-picker button.manual-action-btn.suggested-action:active"));
        assert!(css.contains(".macos-accent-picker button.manual-action-btn.feedback-done"));
        assert!(css.contains(".macos-accent-picker button.manual-action-btn.feedback-error"));
        assert!(css.contains(".macos-accent-picker .manual-action-feedback"));
    }
}
