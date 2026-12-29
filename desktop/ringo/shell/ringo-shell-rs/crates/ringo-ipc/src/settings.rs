//! Read-only snapshot reader for Ringo desktop GSettings / dconf keys,
//! Liquid Glass per-surface tint strengths, and Matugen wallpaper palette tokens.

use ringo_common::schemas;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::UNIX_EPOCH;

use crate::protocol::AppearanceMode;

/// Canonical valid GNOME/Ringo native accent names.
pub const VALID_ACCENTS: &[&str] = &[
    "blue", "teal", "green", "yellow", "orange", "red", "pink", "purple", "slate",
];

/// Normalizes an accent name to one of `VALID_ACCENTS`, falling back to `"blue"`.
pub fn normalize_accent(native: &str) -> &'static str {
    match native.trim().to_ascii_lowercase().as_str() {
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

/// Returns the canonical dark/native base hex for one of the 9 fixed accent colors.
///
/// Matches `apps/ringo-tools-rs/src/accent_assets.rs`. Light-mode pill tinting
/// (mixing 28% white) is applied by `ringo-ui/src/style.rs::build_css` so the
/// always-dark Notch continues to use the native color directly.
pub fn native_accent_hex(native: &str) -> &'static str {
    match normalize_accent(native) {
        "teal" => "#2190a4",
        "green" => "#3a944a",
        "yellow" => "#c88800",
        "orange" => "#ed5b00",
        "red" => "#e62d42",
        "pink" => "#d56199",
        "purple" => "#9141ac",
        "slate" => "#6f8396",
        _ => "#3584e4",
    }
}

/// Returns true when Matugen multicolor extraction is active and has not been
/// overridden by an external writer changing `org.gnome.desktop.interface::accent-color`.
pub fn is_multicolor_active(choice: &str, native: &str, multicolor_native: &str) -> bool {
    if !choice.trim().eq_ignore_ascii_case("multicolor") {
        return false;
    }
    if multicolor_native.trim().is_empty() {
        return true;
    }
    normalize_accent(native) == normalize_accent(multicolor_native)
}

/// Returns true when manual palette mode (`accent-color-choice == "manual"`) is active
/// and has not been overridden by an external writer changing `accent-color`.
pub fn is_manual_active(choice: &str, native: &str, multicolor_native: &str) -> bool {
    if !choice.trim().eq_ignore_ascii_case("manual") {
        return false;
    }
    if multicolor_native.trim().is_empty() {
        return true;
    }
    normalize_accent(native) == normalize_accent(multicolor_native)
}

/// Returns true when either `multicolor` or `manual` dynamic palette mode is active.
pub fn is_dynamic_accent_active(choice: &str, native: &str, multicolor_native: &str) -> bool {
    is_multicolor_active(choice, native, multicolor_native)
        || is_manual_active(choice, native, multicolor_native)
}

/// Generates a canonical key representing the active appearance, accent, and wallpaper state.
pub fn appearance_key(
    mode: AppearanceMode,
    native: &str,
    multicolor: bool,
    wallpaper_key: &str,
) -> String {
    let v = match mode {
        AppearanceMode::Dark => "dark",
        AppearanceMode::Light => "light",
    };
    if multicolor {
        format!("{v}:multicolor:{wallpaper_key}")
    } else {
        format!("{v}:{}", normalize_accent(native))
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn wallpaper_path_from_uri(uri: &str) -> Option<std::path::PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
        let decoded = percent_decode(path_part);
        if decoded.is_empty() {
            None
        } else {
            Some(std::path::PathBuf::from(decoded))
        }
    } else if trimmed.starts_with('/') {
        Some(std::path::PathBuf::from(trimmed))
    } else {
        None
    }
}

/// Returns a metadata fingerprint `"{secs}:{nanos}:{len}"` for a wallpaper URI/path,
/// or an empty string if the file cannot be inspected.
pub fn wallpaper_file_mtime_key(uri: &str) -> String {
    let Some(path) = wallpaper_path_from_uri(uri) else {
        return String::new();
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    format!("{secs}:{nanos}:{}", meta.len())
}

/// Resolves `snap.accent_hex` and `snap.matugen` from state files while rejecting
/// stale `accent.json` payloads left behind after switching away from multicolor
/// or between fixed accents.
pub fn resolve_accent_from_state(
    snap: &mut RingoSettingsSnapshot,
    palette: Option<ringo_common::matugen::MatugenPaletteFile>,
    accent_json_raw: Option<&str>,
) {
    snap.matugen = MatugenSurfaceTokens::default();
    snap.accent_hex = native_accent_hex(&snap.accent_native).to_string();

    if snap.is_dynamic_accent_active() {
        if let Some(pal) = palette {
            if pal.active {
                let dark_tokens = pal.dark.clone();
                let active_tokens = match snap.appearance {
                    AppearanceMode::Dark => pal.dark,
                    AppearanceMode::Light => pal.light,
                };
                if let Some(tok) = active_tokens {
                    if let Some(hex) = tok.primary.as_deref() {
                        if ringo_common::color::parse_hex_rgb(hex).is_some() {
                            snap.accent_hex = hex.to_string();
                        }
                    }
                    snap.matugen = MatugenSurfaceTokens {
                        active: true,
                        primary: tok.primary,
                        on_primary: tok.on_primary,
                        surface: tok.surface,
                        surface_container: tok.surface_container,
                        dark_primary: dark_tokens.as_ref().and_then(|d| d.primary.clone()),
                        dark_on_primary: dark_tokens.as_ref().and_then(|d| d.on_primary.clone()),
                    };
                }
            }
        }
        return;
    }

    if let Some(raw) = accent_json_raw {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) {
            let is_dynamic = matches!(
                val.get("mode").and_then(|v| v.as_str()),
                Some("multicolor" | "manual")
            );
            let native_matches = val
                .get("native")
                .and_then(|v| v.as_str())
                .map(normalize_accent)
                == Some(normalize_accent(&snap.accent_native));
            if !is_dynamic && native_matches {
                if let Some(hex) = val
                    .get("color")
                    .or_else(|| val.get("hex"))
                    .and_then(|v| v.as_str())
                {
                    if ringo_common::color::parse_hex_rgb(hex).is_some() {
                        snap.accent_hex = hex.to_string();
                    }
                }
            }
        }
    }
}

/// Loads `matugen-palette.json` and `accent.json` from `state_home` and resolves
/// `snap.accent_hex` / `snap.matugen` against `snap`'s current mode and accent keys.
pub fn refresh_accent_from_state_dir(snap: &mut RingoSettingsSnapshot, state_home: &Path) {
    let palette_path = ringo_common::state::matugen_palette_path(state_home);
    let palette = ringo_common::matugen::load_matugen_palette(&palette_path);
    let accent_path = ringo_common::state::accent_state_path(state_home);
    let accent_raw = std::fs::read_to_string(&accent_path).ok();
    resolve_accent_from_state(snap, palette, accent_raw.as_deref());
}

/// Per-surface Liquid Glass tint strengths synced from
/// `/org/ringo/shell/extensions/liquid-glass/` and `/org/ringo/shell/extensions/desktop/glass-tint`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiquidGlassSettings {
    pub shared_tint: f64,
    pub top_bar_tint: f64,
    pub dock_tint: f64,
    pub desktop_widget_tint: f64,
    pub quick_settings_tint: f64,
    pub notification_tint: f64,
    pub panel_menu_tint: f64,
    pub menu_tint: f64,
    pub osd_tint: f64,
}

impl Default for LiquidGlassSettings {
    fn default() -> Self {
        Self::uniform(0.61)
    }
}

impl LiquidGlassSettings {
    pub fn uniform(tint: f64) -> Self {
        let t = tint.clamp(0.0, 1.0);
        Self {
            shared_tint: t,
            top_bar_tint: t,
            dock_tint: t,
            desktop_widget_tint: t,
            quick_settings_tint: t,
            notification_tint: t,
            panel_menu_tint: t,
            menu_tint: t,
            osd_tint: t,
        }
    }
}

/// Optional Matugen wallpaper-derived palette overrides when `accent-color-choice == "multicolor"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatugenSurfaceTokens {
    pub active: bool,
    pub primary: Option<String>,
    pub on_primary: Option<String>,
    pub surface: Option<String>,
    pub surface_container: Option<String>,
    pub dark_primary: Option<String>,
    pub dark_on_primary: Option<String>,
}

/// Full Tile Assistant configuration matching `/org/ringo/shell/extensions/tiling/`
/// (`org.ringo.shell.extensions.tiling.gschema.xml` & `desktop/ringo/ui/dconf-settings.nix`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TilingSettings {
    pub window_gap: i32,
    pub single_screen_gap: i32,
    pub screen_top_gap: i32,
    pub screen_left_gap: i32,
    pub screen_right_gap: i32,
    pub screen_bottom_gap: i32,
    pub maximize_with_gap: bool,
    pub enable_tiling_popup: bool,
    pub tiling_popup_all_workspace: bool,
    pub enable_raise_tile_group: bool,
    pub disable_tile_groups: bool,
    /// 0: Disabled, 1: Focus, 2: TilingState, 3: TilingStateWindows, 4: FavoriteLayout
    pub dynamic_keybinding_behavior: i32,
    pub enable_layout_picker: bool,
    pub vertical_preview_area: i32,
    pub horizontal_preview_area: i32,
    pub toggle_maximize_tophalf_timer_ms: u64,
    pub enable_hold_maximize_inverse_landscape: bool,
    pub enable_hold_maximize_inverse_portrait: bool,
    pub monitor_switch_grace_period: bool,
    /// 0: EdgeTiling, 1: AdaptiveTiling, 2: FavoriteLayout, 3: IgnoreTA
    pub default_move_mode: i32,
    /// 0: Disabled, 1: Ctrl, 2: Alt, 3: RMB, 4: Meta
    pub move_adaptive_tiling_mod: i32,
    pub move_favorite_layout_mod: i32,
    pub ignore_ta_mod: i32,
    pub enable_tile_animations: bool,
    pub enable_untile_animations: bool,
    pub tiling_window_mode: bool,
    /// 0: Disabled, 1: AnimatedOutline, 2: AnimatedUpscale, 3: StaticOutline
    pub focus_hint: i32,
    pub focus_hint_color: String,
    pub focus_hint_outline_size: i32,
    pub focus_hint_outline_border_radius: i32,
    /// 0: SolidBackground, 1: Border
    pub focus_hint_outline_style: i32,
    pub key_tile_left_half: Vec<String>,
    pub key_tile_right_half: Vec<String>,
    pub key_tile_top_half: Vec<String>,
    pub key_tile_bottom_half: Vec<String>,
    pub key_tile_topleft_quarter: Vec<String>,
    pub key_tile_topright_quarter: Vec<String>,
    pub key_tile_bottomleft_quarter: Vec<String>,
    pub key_tile_bottomright_quarter: Vec<String>,
    pub key_tile_maximize: Vec<String>,
    pub key_tile_maximize_vertically: Vec<String>,
    pub key_tile_maximize_horizontally: Vec<String>,
    pub key_restore_window: Vec<String>,
    pub key_center_window: Vec<String>,
    pub key_auto_tile: Vec<String>,
    pub key_toggle_tiling_popup: Vec<String>,
}

impl Default for TilingSettings {
    fn default() -> Self {
        Self {
            window_gap: 8,
            single_screen_gap: 8,
            screen_top_gap: 8,
            screen_left_gap: 8,
            screen_right_gap: 8,
            screen_bottom_gap: 8,
            maximize_with_gap: true,
            enable_tiling_popup: true,
            tiling_popup_all_workspace: false,
            enable_raise_tile_group: true,
            disable_tile_groups: false,
            dynamic_keybinding_behavior: 0,
            enable_layout_picker: false,
            vertical_preview_area: 15,
            horizontal_preview_area: 15,
            toggle_maximize_tophalf_timer_ms: 600,
            enable_hold_maximize_inverse_landscape: false,
            enable_hold_maximize_inverse_portrait: false,
            monitor_switch_grace_period: true,
            default_move_mode: 0,
            move_adaptive_tiling_mod: 1, // Ctrl
            move_favorite_layout_mod: 2, // Alt
            ignore_ta_mod: 0,
            enable_tile_animations: true,
            enable_untile_animations: true,
            tiling_window_mode: false,
            focus_hint: 0,
            focus_hint_color: "rgb(111,131,150)".to_string(),
            focus_hint_outline_size: 8,
            focus_hint_outline_border_radius: 8,
            focus_hint_outline_style: 0,
            key_tile_left_half: vec!["<Super><Alt>Left".into(), "<Super>KP_4".into()],
            key_tile_right_half: vec!["<Super><Alt>Right".into(), "<Super>KP_6".into()],
            key_tile_top_half: vec!["<Super><Alt>Up".into(), "<Super>KP_8".into()],
            key_tile_bottom_half: vec!["<Super><Alt>Down".into(), "<Super>KP_2".into()],
            key_tile_topleft_quarter: vec!["<Super>KP_7".into()],
            key_tile_topright_quarter: vec!["<Super>KP_9".into()],
            key_tile_bottomleft_quarter: vec!["<Super>KP_1".into()],
            key_tile_bottomright_quarter: vec!["<Super>KP_3".into()],
            key_tile_maximize: vec!["<Super><Alt>f".into(), "<Super>KP_5".into()],
            key_tile_maximize_vertically: Vec::new(),
            key_tile_maximize_horizontally: Vec::new(),
            key_restore_window: vec!["<Super>KP_0".into()],
            key_center_window: Vec::new(),
            key_auto_tile: Vec::new(),
            key_toggle_tiling_popup: Vec::new(),
        }
    }
}

impl TilingSettings {
    pub fn use_individual_gaps(&self) -> bool {
        self.screen_top_gap > 0
            || self.screen_left_gap > 0
            || self.screen_right_gap > 0
            || self.screen_bottom_gap > 0
    }

    pub fn effective_screen_gaps(&self) -> (i32, i32, i32, i32) {
        if self.use_individual_gaps() {
            (
                self.screen_left_gap.max(0),
                self.screen_right_gap.max(0),
                self.screen_top_gap.max(0),
                self.screen_bottom_gap.max(0),
            )
        } else {
            let g = self.single_screen_gap.max(0);
            (g, g, g, g)
        }
    }

    pub fn even_window_gap(&self) -> i32 {
        let g = self.window_gap.clamp(0, 64);
        if g % 2 == 0 { g } else { g + 1 }
    }
}

/// Parses `#RRGGBB`, `rgb(r,g,b)`, or `rgba(r,g,b,a)` into `[r, g, b]`.
pub fn parse_css_rgb(spec: &str) -> Option<[u8; 3]> {
    let trimmed = spec.trim();
    if let Some(rgb) = ringo_common::color::parse_hex_rgb(trimmed) {
        return Some(rgb);
    }
    let inner = trimmed
        .strip_prefix("rgb(")
        .or_else(|| trimmed.strip_prefix("rgba("))?
        .strip_suffix(')')?;
    let mut parts = inner.split(',').map(|s| s.trim());
    let r = parts.next()?.parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
    let g = parts.next()?.parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
    let b = parts.next()?.parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8;
    Some([r, g, b])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TouchpadSettings {
    pub natural_scroll: bool,
    pub speed: f64,
    pub tap_to_click: bool,
    pub tap_and_drag: bool,
    pub click_method: String,
    pub two_finger_scrolling_enabled: bool,
    pub disable_while_typing: bool,
    pub send_events: String,
}

impl Default for TouchpadSettings {
    fn default() -> Self {
        Self {
            natural_scroll: true,
            speed: 0.0,
            tap_to_click: true,
            tap_and_drag: true,
            click_method: "fingers".to_string(),
            two_finger_scrolling_enabled: true,
            disable_while_typing: true,
            send_events: "enabled".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseSettings {
    pub natural_scroll: bool,
    pub speed: f64,
    pub left_handed: bool,
    pub middle_click_emulation: bool,
}

impl Default for MouseSettings {
    fn default() -> Self {
        Self {
            natural_scroll: false,
            speed: 0.0,
            left_handed: false,
            middle_click_emulation: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerButtonAction {
    Nothing,
    #[default]
    Suspend,
    Hibernate,
    Interactive,
}

impl PowerButtonAction {
    /// Parses a GSettings/dconf `org.gnome.settings-daemon.GsdPowerButtonActionType` value.
    pub fn parse(raw: &str) -> Option<Self> {
        match unquote_gvariant_str(raw).trim().to_ascii_lowercase().as_str() {
            "nothing" => Some(Self::Nothing),
            "suspend" => Some(Self::Suspend),
            "hibernate" => Some(Self::Hibernate),
            "interactive" => Some(Self::Interactive),
            _ => None,
        }
    }
}

/// Reads `/org/gnome/settings-daemon/plugins/power/power-button-action` directly from `dconf`.
///
/// Returns `Some(PowerButtonAction::default())` (`Suspend`, matching `org.gnome.settings-daemon.plugins.power`)
/// when the key is unset, and `None` when `dconf` fails or the stored value is unrecognized.
pub fn read_power_button_action() -> Option<PowerButtonAction> {
    let out = Command::new("dconf")
        .args(["read", "/org/gnome/settings-daemon/plugins/power/power-button-action"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(PowerButtonAction::default());
    }
    PowerButtonAction::parse(trimmed)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RingoSettingsSnapshot {
    pub appearance: AppearanceMode,
    pub appearance_auto: bool,
    pub glass_tint: f64,
    pub liquid_glass: LiquidGlassSettings,
    pub wallpaper_uri_light: String,
    pub wallpaper_uri_dark: String,
    pub picture_options: String,
    pub primary_color: String,
    pub xkb_layout: String,
    pub xkb_model: String,
    pub tiling_gap: i32,
    pub tiling: TilingSettings,
    pub dock_visible: bool,
    pub dock_fixed: bool,
    pub dock_autohide: bool,
    pub dock_icon_size: i32,
    pub dock_magnification: bool,
    pub dock_magnify: f64,
    pub favorite_apps: Vec<String>,
    pub enable_animations: bool,
    pub high_contrast: bool,
    pub widgets_subdue_when_focused: bool,
    pub blur_overview: bool,
    pub blur_sigma: i32,
    pub accent_native: String,
    pub multicolor_native: String,
    pub gtk_theme: String,
    pub icon_theme: String,
    pub app_icon_style: String,
    pub widget_style: String,
    pub accent_hex: String,
    pub accent_choice: String,
    pub manual_palette: String,
    pub matugen: MatugenSurfaceTokens,
    pub touchpad: TouchpadSettings,
    pub mouse: MouseSettings,
    pub power_button_action: PowerButtonAction,
}

impl Default for RingoSettingsSnapshot {
    fn default() -> Self {
        Self {
            appearance: AppearanceMode::Dark,
            appearance_auto: false,
            glass_tint: 0.61,
            liquid_glass: LiquidGlassSettings::default(),
            wallpaper_uri_light: String::new(),
            wallpaper_uri_dark: String::new(),
            picture_options: "zoom".to_string(),
            primary_color: String::new(),
            xkb_layout: "jp".to_string(),
            xkb_model: "jp106".to_string(),
            tiling_gap: 8,
            tiling: TilingSettings::default(),
            dock_visible: true,
            dock_fixed: true,
            dock_autohide: false,
            dock_icon_size: 48,
            dock_magnification: true,
            dock_magnify: 2.5,
            favorite_apps: Vec::new(),
            enable_animations: true,
            high_contrast: false,
            widgets_subdue_when_focused: true,
            blur_overview: true,
            blur_sigma: 42,
            accent_native: "purple".to_string(),
            multicolor_native: String::new(),
            gtk_theme: String::new(),
            icon_theme: String::new(),
            app_icon_style: ringo_common::icon_style::DEFAULT.to_string(),
            widget_style: ringo_common::widget_style::DEFAULT.to_string(),
            accent_hex: native_accent_hex("purple").to_string(),
            accent_choice: "multicolor".to_string(),
            manual_palette: String::new(),
            matugen: MatugenSurfaceTokens::default(),
            touchpad: TouchpadSettings::default(),
            mouse: MouseSettings::default(),
            power_button_action: PowerButtonAction::default(),
        }
    }
}

impl RingoSettingsSnapshot {
    /// Active wallpaper URI matching the current appearance mode.
    pub fn active_wallpaper_uri(&self) -> &str {
        match self.appearance {
            AppearanceMode::Dark if !self.wallpaper_uri_dark.is_empty() => &self.wallpaper_uri_dark,
            _ => &self.wallpaper_uri_light,
        }
    }

    /// Returns true when Matugen multicolor extraction is active for this snapshot.
    pub fn is_multicolor_active(&self) -> bool {
        is_multicolor_active(&self.accent_choice, &self.accent_native, &self.multicolor_native)
    }

    /// Returns true when manual palette mode is active for this snapshot.
    pub fn is_manual_active(&self) -> bool {
        is_manual_active(&self.accent_choice, &self.accent_native, &self.multicolor_native)
    }

    /// Returns true when either `multicolor` or `manual` dynamic palette mode is active.
    pub fn is_dynamic_accent_active(&self) -> bool {
        is_dynamic_accent_active(&self.accent_choice, &self.accent_native, &self.multicolor_native)
    }

    /// Canonical wallpaper fingerprint used to detect Matugen re-extraction triggers.
    pub fn wallpaper_key(&self) -> String {
        if self.picture_options == "none" {
            return format!("none|{}", self.primary_color);
        }
        let uri = self.active_wallpaper_uri();
        format!(
            "{}|{}|{}",
            self.picture_options,
            uri,
            wallpaper_file_mtime_key(uri)
        )
    }

    /// Returns `true` when the desktop widget design is set to `"pixel-art"`.
    pub fn is_pixel_art_widgets(&self) -> bool {
        ringo_common::widget_style::is_pixel_art(&self.widget_style)
    }

    /// Canonical appearance/accent/wallpaper/icon-style key matching `appearance-state.js`.
    pub fn appearance_key(&self) -> String {
        let base = if self.is_manual_active() {
            let v = match self.appearance {
                AppearanceMode::Dark => "dark",
                AppearanceMode::Light => "light",
            };
            format!("{v}:manual:{}", self.manual_palette)
        } else {
            let mc = self.is_multicolor_active();
            let wp = if mc { self.wallpaper_key() } else { String::new() };
            appearance_key(self.appearance, &self.accent_native, mc, &wp)
        };
        if ringo_common::icon_style::normalize(&self.app_icon_style)
            == ringo_common::icon_style::PIXEL_ART
        {
            format!("{base}:pixel-art")
        } else {
            base
        }
    }

    /// Effective Dock icon hover magnification scale (`1.0` when disabled, `1.0..=3.0` when enabled).
    pub fn effective_dock_magnify(&self) -> f64 {
        if self.dock_magnification && self.dock_magnify.is_finite() && self.dock_magnify > 1.001 {
            self.dock_magnify.clamp(1.0, 3.0)
        } else {
            1.0
        }
    }
}

/// Applies Dock auto-hide settings from `/org/ringo/shell/extensions/` dconf entries.
///
/// System Settings ("デスクトップと Dock" -> "Dock を自動的に表示/非表示") writes
/// `/org/ringo/shell/extensions/desktop/dock-autohide`. Whenever present, that key is
/// authoritative for both `dock_autohide` and `dock_fixed`; legacy `dock/dock-fixed`
/// is used only as fallback.
fn apply_dock_autohide_from_dconf(
    snap: &mut RingoSettingsSnapshot,
    ringo: &HashMap<String, String>,
) {
    if let Some(autohide) = parse_bool_opt(ringo, "desktop/dock-autohide") {
        snap.dock_autohide = autohide;
        snap.dock_fixed = !autohide;
        return;
    }
    if let Some(fixed) = parse_bool_opt(ringo, "dock/dock-fixed") {
        snap.dock_fixed = fixed;
        snap.dock_autohide = !fixed;
    }
}

/// Applies Dock magnification settings from `/org/ringo/shell/extensions/` dconf entries.
///
/// System Settings ("デスクトップと Dock" -> "アイコンの拡大倍率") writes
/// `/org/ringo/shell/extensions/desktop/dock-magnification-scale` in `[1.0, 3.0]` where `1.0`
/// disables magnification. Whenever present, that key is authoritative for both
/// `dock_magnification` and `dock_magnify`; legacy `dock/*` keys are used only as fallback.
fn apply_dock_magnification_from_dconf(
    snap: &mut RingoSettingsSnapshot,
    ringo: &HashMap<String, String>,
) {
    if let Some(m) = parse_f64_opt(ringo, "desktop/dock-magnification-scale") {
        let scale = m.clamp(1.0, 3.0);
        snap.dock_magnify = scale;
        snap.dock_magnification = scale > 1.001;
        return;
    }
    if let Some(b) = parse_bool_opt(ringo, "dock/dock-magnification") {
        snap.dock_magnification = b;
    }
    if let Some(m) = parse_f64_opt(ringo, "dock/magnification-size-factor") {
        snap.dock_magnify = m.clamp(1.0, 3.0);
    }
    if !snap.dock_magnification {
        snap.dock_magnify = 1.0;
    } else if snap.dock_magnify <= 1.001 {
        snap.dock_magnification = false;
        snap.dock_magnify = 1.0;
    }
}

fn apply_liquid_glass_from_dconf(
    snap: &mut RingoSettingsSnapshot,
    ringo: &HashMap<String, String>,
) {
    // Shared glass-tint: prefer menu-tint-strength (updated by Appearance slider) and
    // desktop/glass-tint before dock-tint-strength, so adjusting Dock transparency
    // independently only changes the Dock while Appearance updates all surfaces together.
    let shared_tint = parse_f64_opt(ringo, "liquid-glass/menu-tint-strength")
        .or_else(|| parse_f64_opt(ringo, "desktop/glass-tint"))
        .or_else(|| parse_f64_opt(ringo, "liquid-glass/dock-tint-strength"))
        .unwrap_or(0.61)
        .clamp(0.0, 1.0);
    snap.glass_tint = shared_tint;
    snap.liquid_glass = LiquidGlassSettings {
        shared_tint,
        top_bar_tint: parse_f64_opt(ringo, "liquid-glass/top-bar-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
        dock_tint: parse_f64_opt(ringo, "liquid-glass/dock-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
        desktop_widget_tint: parse_f64_opt(ringo, "liquid-glass/desktop-widget-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
        quick_settings_tint: parse_f64_opt(ringo, "liquid-glass/quick-settings-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
        notification_tint: parse_f64_opt(ringo, "liquid-glass/notification-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
        panel_menu_tint: parse_f64_opt(ringo, "liquid-glass/panel-menu-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
        menu_tint: parse_f64_opt(ringo, "liquid-glass/menu-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
        osd_tint: parse_f64_opt(ringo, "liquid-glass/osd-tint-strength")
            .unwrap_or(shared_tint)
            .clamp(0.0, 1.0),
    };
}

fn parse_dconf_dump(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut section = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = if sec == "/" { String::new() } else { sec.to_string() };
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let full_key = if section.is_empty() {
                k.trim().to_string()
            } else {
                format!("{}/{}", section, k.trim())
            };
            map.insert(full_key, v.trim().to_string());
        }
    }
    map
}

/// Parses `dconf dump <root>` INI output into a flat `section/key -> raw_value` map.
fn dconf_dump_map(root: &str) -> HashMap<String, String> {
    let Ok(out) = Command::new("dconf").args(["dump", root]).output() else {
        return HashMap::new();
    };
    if !out.status.success() {
        return HashMap::new();
    }
    let Ok(text) = String::from_utf8(out.stdout) else {
        return HashMap::new();
    };
    parse_dconf_dump(&text)
}

fn unquote_gvariant_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.replace("\\'", "'").replace("\\\\", "\\");
    }
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner.replace("\\\"", "\"").replace("\\\\", "\\");
    }
    trimmed.to_string()
}

fn parse_string_list(raw: &str) -> Vec<String> {
    let s = raw.trim();
    let Some(inner) = s.strip_prefix('[').and_then(|v| v.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for part in inner.split(',') {
        let p = unquote_gvariant_str(part);
        if !p.is_empty() {
            out.push(p);
        }
    }
    out
}

fn parse_f64_opt(map: &HashMap<String, String>, key: &str) -> Option<f64> {
    map.get(key)?.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_i32_opt(map: &HashMap<String, String>, key: &str) -> Option<i32> {
    map.get(key)?.trim().parse::<i32>().ok()
}

fn parse_bool_opt(map: &HashMap<String, String>, key: &str) -> Option<bool> {
    match map.get(key)?.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Extracts the first `('xkb', '<layout>')` entry from a GVariant input-sources string
/// and maps it to `(xkb_layout, xkb_model)`.
fn parse_xkb_source(raw: &str) -> Option<(&'static str, &'static str)> {
    let mut rest = raw;
    while let Some(open) = rest.find('(') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(')') else {
            break;
        };
        let tuple = &after_open[..close];
        rest = &after_open[close + 1..];
        let Some((src_type, layout)) = tuple.split_once(',') else {
            continue;
        };
        if unquote_gvariant_str(src_type.trim()) != "xkb" {
            continue;
        }
        let code = unquote_gvariant_str(layout.trim());
        let base = code.split('+').next().unwrap_or("");
        return match base {
            "us" => Some(("us", "pc105")),
            "jp" => Some(("jp", "jp106")),
            _ => None,
        };
    }
    None
}

fn apply_peripheral_settings(gnome: &HashMap<String, String>, snap: &mut RingoSettingsSnapshot) {
    if let Some(b) = parse_bool_opt(gnome, "desktop/peripherals/touchpad/natural-scroll") {
        snap.touchpad.natural_scroll = b;
    }
    if let Some(v) = parse_f64_opt(gnome, "desktop/peripherals/touchpad/speed") {
        snap.touchpad.speed = v.clamp(-1.0, 1.0);
    }
    if let Some(b) = parse_bool_opt(gnome, "desktop/peripherals/touchpad/tap-to-click") {
        snap.touchpad.tap_to_click = b;
    }
    if let Some(b) = parse_bool_opt(gnome, "desktop/peripherals/touchpad/tap-and-drag") {
        snap.touchpad.tap_and_drag = b;
    }
    if let Some(v) = gnome.get("desktop/peripherals/touchpad/click-method") {
        let s = unquote_gvariant_str(v);
        if !s.is_empty() {
            snap.touchpad.click_method = s;
        }
    }
    if let Some(b) =
        parse_bool_opt(gnome, "desktop/peripherals/touchpad/two-finger-scrolling-enabled")
    {
        snap.touchpad.two_finger_scrolling_enabled = b;
    }
    if let Some(b) = parse_bool_opt(gnome, "desktop/peripherals/touchpad/disable-while-typing") {
        snap.touchpad.disable_while_typing = b;
    }
    if let Some(v) = gnome.get("desktop/peripherals/touchpad/send-events") {
        let s = unquote_gvariant_str(v);
        if !s.is_empty() {
            snap.touchpad.send_events = s;
        }
    }

    if let Some(b) = parse_bool_opt(gnome, "desktop/peripherals/mouse/natural-scroll") {
        snap.mouse.natural_scroll = b;
    }
    if let Some(v) = parse_f64_opt(gnome, "desktop/peripherals/mouse/speed") {
        snap.mouse.speed = v.clamp(-1.0, 1.0);
    }
    if let Some(b) = parse_bool_opt(gnome, "desktop/peripherals/mouse/left-handed") {
        snap.mouse.left_handed = b;
    }
    if let Some(b) = parse_bool_opt(gnome, "desktop/peripherals/mouse/middle-click-emulation") {
        snap.mouse.middle_click_emulation = b;
    }
}

fn apply_power_settings(gnome: &HashMap<String, String>, snap: &mut RingoSettingsSnapshot) {
    if let Some(v) = gnome.get("settings-daemon/plugins/power/power-button-action") {
        if let Some(action) = PowerButtonAction::parse(v) {
            snap.power_button_action = action;
        }
    }
}

/// Loads the current Ringo configuration snapshot from `dconf` and `~/.local/state/ringo-appearance-apply/`.
pub fn read_ringo_settings() -> RingoSettingsSnapshot {
    let mut snap = RingoSettingsSnapshot::default();

    let gnome = dconf_dump_map("/org/gnome/");
    let ringo = dconf_dump_map("/org/ringo/shell/extensions/");

    if let Some(v) = gnome.get("desktop/interface/color-scheme") {
        snap.appearance = if unquote_gvariant_str(v) == "prefer-dark" {
            AppearanceMode::Dark
        } else {
            AppearanceMode::Light
        };
    }
    if let Some(v) = gnome.get("desktop/interface/accent-color") {
        snap.accent_native = normalize_accent(&unquote_gvariant_str(v)).to_string();
    }
    if let Some(v) = gnome.get("desktop/interface/gtk-theme") {
        snap.gtk_theme = unquote_gvariant_str(v);
    }
    if let Some(v) = gnome.get("desktop/interface/icon-theme") {
        snap.icon_theme = unquote_gvariant_str(v);
    }
    if let Some(b) = parse_bool_opt(&gnome, "desktop/interface/enable-animations") {
        snap.enable_animations = b;
    }
    if let Some(b) = parse_bool_opt(&gnome, "desktop/a11y/interface/high-contrast") {
        snap.high_contrast = b;
    }
    if let Some(v) = gnome.get("desktop/background/picture-uri") {
        snap.wallpaper_uri_light = unquote_gvariant_str(v);
    }
    if let Some(v) = gnome.get("desktop/background/picture-uri-dark") {
        snap.wallpaper_uri_dark = unquote_gvariant_str(v);
    }
    if let Some(v) = gnome.get("desktop/background/picture-options") {
        snap.picture_options = unquote_gvariant_str(v);
    }
    if let Some(v) = gnome.get("desktop/background/primary-color") {
        snap.primary_color = unquote_gvariant_str(v);
    }
    if let Some(v) = gnome.get("shell/favorite-apps") {
        snap.favorite_apps = parse_string_list(v);
    }
    if let Some(v) = gnome.get("desktop/input-sources/sources") {
        if let Some((layout, model)) = parse_xkb_source(v) {
            snap.xkb_layout = layout.to_string();
            snap.xkb_model = model.to_string();
        }
    }

    // Touchpad & Mouse libinput settings (`org.gnome.desktop.peripherals.{touchpad,mouse}`).
    apply_peripheral_settings(&gnome, &mut snap);
    // Power settings (`org.gnome.settings-daemon.plugins.power`).
    apply_power_settings(&gnome, &mut snap);

    if let Some(b) = parse_bool_opt(&ringo, "desktop/appearance-auto") {
        snap.appearance_auto = b;
    }
    if let Some(v) = ringo.get("desktop/accent-color-choice") {
        snap.accent_choice = unquote_gvariant_str(v);
    }
    if let Some(v) = ringo.get("desktop/multicolor-native-accent") {
        snap.multicolor_native = unquote_gvariant_str(v);
    }
    if let Some(v) = ringo.get("desktop/manual-accent-palette") {
        snap.manual_palette = unquote_gvariant_str(v);
    }
    if let Some(v) = ringo.get("desktop/app-icon-style") {
        snap.app_icon_style =
            ringo_common::icon_style::normalize(&unquote_gvariant_str(v)).to_string();
    }
    if let Some(v) = ringo.get("desktop/widget-style") {
        snap.widget_style =
            ringo_common::widget_style::normalize(&unquote_gvariant_str(v)).to_string();
    }

    apply_liquid_glass_from_dconf(&mut snap, &ringo);

    if let Some(g) = parse_i32_opt(&ringo, "tiling/window-gap") {
        let clamped = g.clamp(0, 64);
        snap.tiling_gap = clamped;
        snap.tiling.window_gap = clamped;
    }
    if let Some(g) = parse_i32_opt(&ringo, "tiling/single-screen-gap") {
        snap.tiling.single_screen_gap = g.clamp(0, 64);
    }
    if let Some(g) = parse_i32_opt(&ringo, "tiling/screen-top-gap") {
        snap.tiling.screen_top_gap = g.clamp(0, 64);
    }
    if let Some(g) = parse_i32_opt(&ringo, "tiling/screen-left-gap") {
        snap.tiling.screen_left_gap = g.clamp(0, 64);
    }
    if let Some(g) = parse_i32_opt(&ringo, "tiling/screen-right-gap") {
        snap.tiling.screen_right_gap = g.clamp(0, 64);
    }
    if let Some(g) = parse_i32_opt(&ringo, "tiling/screen-bottom-gap") {
        snap.tiling.screen_bottom_gap = g.clamp(0, 64);
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/maximize-with-gap") {
        snap.tiling.maximize_with_gap = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/enable-tiling-popup") {
        snap.tiling.enable_tiling_popup = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/tiling-popup-all-workspace") {
        snap.tiling.tiling_popup_all_workspace = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/enable-raise-tile-group") {
        snap.tiling.enable_raise_tile_group = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/disable-tile-groups") {
        snap.tiling.disable_tile_groups = b;
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/dynamic-keybinding-behavior") {
        snap.tiling.dynamic_keybinding_behavior = v.clamp(0, 4);
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/enable-layout-picker") {
        snap.tiling.enable_layout_picker = b;
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/vertical-preview-area") {
        snap.tiling.vertical_preview_area = v.clamp(4, 128);
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/horizontal-preview-area") {
        snap.tiling.horizontal_preview_area = v.clamp(4, 128);
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/toggle-maximize-tophalf-timer") {
        snap.tiling.toggle_maximize_tophalf_timer_ms = v.clamp(100, 5000) as u64;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/enable-hold-maximize-inverse-landscape") {
        snap.tiling.enable_hold_maximize_inverse_landscape = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/enable-hold-maximize-inverse-portrait") {
        snap.tiling.enable_hold_maximize_inverse_portrait = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/monitor-switch-grace-period") {
        snap.tiling.monitor_switch_grace_period = b;
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/default-move-mode") {
        snap.tiling.default_move_mode = v.clamp(0, 3);
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/move-adaptive-tiling-mod") {
        snap.tiling.move_adaptive_tiling_mod = v.clamp(0, 4);
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/move-favorite-layout-mod") {
        snap.tiling.move_favorite_layout_mod = v.clamp(0, 4);
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/ignore-ta-mod") {
        snap.tiling.ignore_ta_mod = v.clamp(0, 4);
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/enable-tile-animations") {
        snap.tiling.enable_tile_animations = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "tiling/enable-untile-animations") {
        snap.tiling.enable_untile_animations = b;
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/focus-hint") {
        snap.tiling.focus_hint = v.clamp(0, 3);
    }
    if let Some(v) = ringo.get("tiling/focus-hint-color") {
        let s = unquote_gvariant_str(v);
        if !s.is_empty() {
            snap.tiling.focus_hint_color = s;
        }
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/focus-hint-outline-size") {
        snap.tiling.focus_hint_outline_size = v.clamp(1, 32);
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/focus-hint-outline-border-radius") {
        snap.tiling.focus_hint_outline_border_radius = v.clamp(0, 32);
    }
    if let Some(v) = parse_i32_opt(&ringo, "tiling/focus-hint-outline-style") {
        snap.tiling.focus_hint_outline_style = v.clamp(0, 1);
    }
    if let Some(v) = ringo.get("tiling/tile-left-half") {
        snap.tiling.key_tile_left_half = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-right-half") {
        snap.tiling.key_tile_right_half = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-top-half") {
        snap.tiling.key_tile_top_half = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-bottom-half") {
        snap.tiling.key_tile_bottom_half = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-topleft-quarter") {
        snap.tiling.key_tile_topleft_quarter = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-topright-quarter") {
        snap.tiling.key_tile_topright_quarter = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-bottomleft-quarter") {
        snap.tiling.key_tile_bottomleft_quarter = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-bottomright-quarter") {
        snap.tiling.key_tile_bottomright_quarter = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-maximize") {
        snap.tiling.key_tile_maximize = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-maximize-vertically") {
        snap.tiling.key_tile_maximize_vertically = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/tile-maximize-horizontally") {
        snap.tiling.key_tile_maximize_horizontally = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/restore-window") {
        snap.tiling.key_restore_window = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/center-window") {
        snap.tiling.key_center_window = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/auto-tile") {
        snap.tiling.key_auto_tile = parse_string_list(v);
    }
    if let Some(v) = ringo.get("tiling/toggle-tiling-popup") {
        snap.tiling.key_toggle_tiling_popup = parse_string_list(v);
    }
    if let Some(b) = parse_bool_opt(&ringo, "desktop/widgets/subdue-when-focused") {
        snap.widgets_subdue_when_focused = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "desktop/dock-visible") {
        snap.dock_visible = b;
    }
    if let Some(b) = parse_bool_opt(&ringo, "desktop/tiling-window-mode") {
        snap.tiling.tiling_window_mode = b;
    }
    apply_dock_autohide_from_dconf(&mut snap, &ringo);
    if let Some(v) = ringo.get("dock/dash-max-icon-size") {
        if let Ok(sz) = v.parse::<i32>() {
            snap.dock_icon_size = sz.clamp(24, 96);
        }
    }
    apply_dock_magnification_from_dconf(&mut snap, &ringo);
    if let Some(b) = parse_bool_opt(&ringo, "blur/overview/blur") {
        snap.blur_overview = b;
    }
    if let Some(v) = ringo
        .get("blur/applications/sigma")
        .or_else(|| ringo.get("blur/overview/sigma"))
        .or_else(|| ringo.get("blur/panel/sigma"))
    {
        if let Ok(s) = v.parse::<i32>() {
            snap.blur_sigma = s.clamp(0, 120);
        }
    }

    // Keep schemas import referenced for contract clarity.
    let _ = schemas::DESKTOP_DCONF_PATH;

    // Accent color & Matugen wallpaper surface tokens from ringo-appearance-apply state.
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
    {
        refresh_accent_from_state_dir(&mut snap, &state_home);
    } else {
        resolve_accent_from_state(&mut snap, None, None);
    }

    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_rgb_focus_hint_colors() {
        assert_eq!(parse_css_rgb("rgb(111,131,150)"), Some([111, 131, 150]));
        assert_eq!(parse_css_rgb("rgba(10, 132, 255, 0.8)"), Some([10, 132, 255]));
        assert_eq!(parse_css_rgb("#0a84ff"), Some([10, 132, 255]));
    }

    #[test]
    fn tiling_settings_defaults_match_ringo_dconf() {
        let s = TilingSettings::default();
        assert_eq!(s.window_gap, 8);
        assert_eq!(s.effective_screen_gaps(), (8, 8, 8, 8));
        assert!(s.maximize_with_gap);
        assert!(s.enable_tiling_popup);
        assert!(s.enable_raise_tile_group);
        assert!(!s.enable_layout_picker);
        assert!(!s.tiling_window_mode);
        assert_eq!(s.toggle_maximize_tophalf_timer_ms, 600);
    }

    #[test]
    fn tiling_window_mode_parses_from_desktop_dconf() {
        let mut dconf = HashMap::new();
        dconf.insert("desktop/tiling-window-mode".to_string(), "true".to_string());
        assert_eq!(parse_bool_opt(&dconf, "desktop/tiling-window-mode"), Some(true));
        dconf.insert("desktop/tiling-window-mode".to_string(), "false".to_string());
        assert_eq!(parse_bool_opt(&dconf, "desktop/tiling-window-mode"), Some(false));
    }

    #[test]
    fn dock_magnification_syncs_authoritatively_with_system_settings_scale() {
        // Default matches org.ringo.shell.extensions.desktop schema (2.5).
        let mut snap = RingoSettingsSnapshot::default();
        assert!(snap.dock_magnification);
        assert!((snap.effective_dock_magnify() - 2.5).abs() < 1e-9);

        // System Settings scale=1.00 must disable magnification even if legacy dock/* keys say true/2.5.
        let mut dconf = HashMap::new();
        dconf.insert("desktop/dock-magnification-scale".to_string(), "1.0".to_string());
        dconf.insert("dock/dock-magnification".to_string(), "true".to_string());
        dconf.insert("dock/magnification-size-factor".to_string(), "2.5".to_string());
        apply_dock_magnification_from_dconf(&mut snap, &dconf);
        assert!(!snap.dock_magnification);
        assert!((snap.dock_magnify - 1.0).abs() < 1e-9);
        assert!((snap.effective_dock_magnify() - 1.0).abs() < 1e-9);

        // System Settings scale=3.00 must NOT be clamped at 2.5 and must override legacy false.
        dconf.insert("desktop/dock-magnification-scale".to_string(), "3.0".to_string());
        dconf.insert("dock/dock-magnification".to_string(), "false".to_string());
        apply_dock_magnification_from_dconf(&mut snap, &dconf);
        assert!(snap.dock_magnification);
        assert!((snap.dock_magnify - 3.0).abs() < 1e-9);
        assert!((snap.effective_dock_magnify() - 3.0).abs() < 1e-9);

        // Out-of-range values clamp cleanly to [1.0, 3.0].
        dconf.insert("desktop/dock-magnification-scale".to_string(), "4.5".to_string());
        apply_dock_magnification_from_dconf(&mut snap, &dconf);
        assert!((snap.effective_dock_magnify() - 3.0).abs() < 1e-9);

        // Legacy fallback works when desktop/dock-magnification-scale is absent.
        let mut snap_legacy = RingoSettingsSnapshot::default();
        let mut legacy = HashMap::new();
        legacy.insert("dock/dock-magnification".to_string(), "false".to_string());
        legacy.insert("dock/magnification-size-factor".to_string(), "2.2".to_string());
        apply_dock_magnification_from_dconf(&mut snap_legacy, &legacy);
        assert!(!snap_legacy.dock_magnification);
        assert!((snap_legacy.effective_dock_magnify() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn dock_autohide_syncs_authoritatively_with_system_settings() {
        let mut snap = RingoSettingsSnapshot::default();
        let mut dconf = HashMap::new();
        // System Settings autohide=true overrides legacy dock/dock-fixed=true.
        dconf.insert("desktop/dock-autohide".to_string(), "true".to_string());
        dconf.insert("dock/dock-fixed".to_string(), "true".to_string());
        apply_dock_autohide_from_dconf(&mut snap, &dconf);
        assert!(snap.dock_autohide);
        assert!(!snap.dock_fixed);

        // System Settings autohide=false overrides legacy dock/dock-fixed=false.
        dconf.insert("desktop/dock-autohide".to_string(), "false".to_string());
        dconf.insert("dock/dock-fixed".to_string(), "false".to_string());
        apply_dock_autohide_from_dconf(&mut snap, &dconf);
        assert!(!snap.dock_autohide);
        assert!(snap.dock_fixed);

        // Legacy fallback works when desktop/dock-autohide is absent.
        let mut snap_legacy = RingoSettingsSnapshot::default();
        let mut legacy = HashMap::new();
        legacy.insert("dock/dock-fixed".to_string(), "false".to_string());
        apply_dock_autohide_from_dconf(&mut snap_legacy, &legacy);
        assert!(snap_legacy.dock_autohide);
        assert!(!snap_legacy.dock_fixed);

        legacy.insert("dock/dock-fixed".to_string(), "true".to_string());
        apply_dock_autohide_from_dconf(&mut snap_legacy, &legacy);
        assert!(!snap_legacy.dock_autohide);
        assert!(snap_legacy.dock_fixed);
    }

    #[test]
    fn normalize_and_multicolor_active_handle_external_override() {
        assert_eq!(normalize_accent("PURPLE"), "purple");
        assert_eq!(normalize_accent("slate"), "slate");
        assert_eq!(normalize_accent("unknown"), "blue");
        assert_eq!(native_accent_hex("purple"), "#9141ac");
        assert_eq!(native_accent_hex("unknown"), "#3584e4");

        assert!(is_multicolor_active("multicolor", "red", ""));
        assert!(is_multicolor_active("multicolor", "red", "red"));
        assert!(!is_multicolor_active("multicolor", "purple", "red"));
        assert!(!is_multicolor_active("purple", "purple", ""));
        assert!(!is_multicolor_active("blue", "blue", "blue"));

        assert!(is_manual_active("manual", "red", ""));
        assert!(is_manual_active("manual", "red", "red"));
        assert!(!is_manual_active("manual", "purple", "red"));
        assert!(is_dynamic_accent_active("manual", "red", "red"));
        assert!(is_dynamic_accent_active("multicolor", "red", "red"));
        assert!(!is_dynamic_accent_active("purple", "purple", ""));
    }

    #[test]
    fn resolve_accent_ignores_stale_state_and_selects_matugen_mode_tokens() {
        // Stale multicolor accent.json must be ignored when fixed purple is chosen.
        let mut snap_fixed = RingoSettingsSnapshot {
            appearance: AppearanceMode::Dark,
            accent_choice: "purple".to_string(),
            accent_native: "purple".to_string(),
            ..Default::default()
        };
        resolve_accent_from_state(
            &mut snap_fixed,
            None,
            Some(r##"{"version":1,"native":"red","color":"#ffb3ae","mode":"multicolor"}"##),
        );
        assert!(!snap_fixed.matugen.active);
        assert_eq!(snap_fixed.accent_hex, "#9141ac");

        // Stale fixed accent.json for another accent must be ignored.
        resolve_accent_from_state(
            &mut snap_fixed,
            None,
            Some(r##"{"version":1,"native":"green","color":"#3a944a"}"##),
        );
        assert_eq!(snap_fixed.accent_hex, "#9141ac");

        // Matching fixed accent.json is accepted.
        resolve_accent_from_state(
            &mut snap_fixed,
            None,
            Some(r##"{"version":1,"native":"purple","color":"#9c44bb"}"##),
        );
        assert_eq!(snap_fixed.accent_hex, "#9c44bb");

        // Active multicolor in Light mode uses light primary & keeps dark_primary for Notch.
        let pal = ringo_common::matugen::MatugenPaletteFile {
            active: true,
            light: Some(ringo_common::matugen::MatugenModeTokens {
                primary: Some("#904a47".into()),
                on_primary: Some("#ffffff".into()),
                primary_container: None,
                surface: Some("#fff8f7".into()),
                surface_container: Some("#fceae8".into()),
            }),
            dark: Some(ringo_common::matugen::MatugenModeTokens {
                primary: Some("#ffb3ae".into()),
                on_primary: Some("#571d1c".into()),
                primary_container: None,
                surface: Some("#1a1111".into()),
                surface_container: Some("#271d1d".into()),
            }),
        };
        let mut snap_mc = RingoSettingsSnapshot {
            appearance: AppearanceMode::Light,
            accent_choice: "multicolor".to_string(),
            accent_native: "red".to_string(),
            multicolor_native: "red".to_string(),
            ..Default::default()
        };
        resolve_accent_from_state(&mut snap_mc, Some(pal.clone()), None);
        assert!(snap_mc.matugen.active);
        assert_eq!(snap_mc.accent_hex, "#904a47");
        assert_eq!(snap_mc.matugen.dark_primary.as_deref(), Some("#ffb3ae"));

        // Switching to Dark selects dark primary.
        snap_mc.appearance = AppearanceMode::Dark;
        resolve_accent_from_state(&mut snap_mc, Some(pal), None);
        assert_eq!(snap_mc.accent_hex, "#ffb3ae");

        // External override disables multicolor even if accent_choice is still "multicolor".
        snap_mc.accent_native = "blue".to_string();
        resolve_accent_from_state(&mut snap_mc, None, None);
        assert!(!snap_mc.matugen.active);
        assert_eq!(snap_mc.accent_hex, "#3584e4");
    }

    #[test]
    fn appearance_key_tracks_mode_accent_and_wallpaper_changes() {
        let mut s = RingoSettingsSnapshot {
            appearance: AppearanceMode::Light,
            accent_choice: "blue".to_string(),
            accent_native: "blue".to_string(),
            app_icon_style: "default".to_string(),
            ..Default::default()
        };
        assert_eq!(s.appearance_key(), "light:blue");
        s.accent_native = "purple".to_string();
        assert_eq!(s.appearance_key(), "light:purple");
        s.appearance = AppearanceMode::Dark;
        assert_eq!(s.appearance_key(), "dark:purple");

        s.accent_choice = "multicolor".to_string();
        s.multicolor_native = "purple".to_string();
        s.wallpaper_uri_dark = "file:///tmp/a.png".to_string();
        let k1 = s.appearance_key();
        assert!(k1.starts_with("dark:multicolor:zoom|file:///tmp/a.png|"));
        s.wallpaper_uri_dark = "file:///tmp/b.png".to_string();
        assert_ne!(k1, s.appearance_key());

        s.picture_options = "none".to_string();
        s.primary_color = "#112233".to_string();
        assert_eq!(s.appearance_key(), "dark:multicolor:none|#112233");

        s.accent_choice = "manual".to_string();
        s.multicolor_native = "purple".to_string();
        s.manual_palette = r##"{"theme":"tokyonight"}"##.to_string();
        let m1 = s.appearance_key();
        assert!(m1.starts_with("dark:manual:"));
        s.manual_palette = r##"{"theme":"catppuccin"}"##.to_string();
        assert_ne!(m1, s.appearance_key());

        s.app_icon_style = "pixel-art".to_string();
        let m_px = s.appearance_key();
        assert!(m_px.ends_with(":pixel-art"));
        assert_ne!(m_px, s.appearance_key().trim_end_matches(":pixel-art"));

        // Fixed accent ignores stale manual accent.json too.
        let mut snap_fixed = RingoSettingsSnapshot {
            appearance: AppearanceMode::Dark,
            accent_choice: "blue".to_string(),
            accent_native: "blue".to_string(),
            ..Default::default()
        };
        resolve_accent_from_state(
            &mut snap_fixed,
            None,
            Some(r##"{"version":1,"native":"blue","color":"#7aa2f7","mode":"manual"}"##),
        );
        assert_eq!(snap_fixed.accent_hex, "#3584e4");
    }

    #[test]
    fn parse_xkb_source_reads_first_xkb_tuple() {
        assert_eq!(parse_xkb_source("[('xkb', 'jp')]"), Some(("jp", "jp106")));
        assert_eq!(parse_xkb_source("[('xkb', 'us')]"), Some(("us", "pc105")));
        assert_eq!(
            parse_xkb_source("[('xkb', 'us'), ('xkb', 'jp')]"),
            Some(("us", "pc105"))
        );
        assert_eq!(
            parse_xkb_source("[('xkb', 'jp'), ('xkb', 'us')]"),
            Some(("jp", "jp106"))
        );
        assert_eq!(parse_xkb_source("[('xkb', 'us+intl')]"), Some(("us", "pc105")));
        assert_eq!(parse_xkb_source("[('ibus', 'mozc-jp'), ('xkb', 'us')]"), Some(("us", "pc105")));
        assert_eq!(parse_xkb_source("@a(ss) []"), None);
        assert_eq!(parse_xkb_source("[('xkb', 'de')]"), None);
        assert_eq!(parse_xkb_source(""), None);
    }

    #[test]
    fn parses_touchpad_and_mouse_peripheral_settings() {
        let gnome = parse_dconf_dump(
            "[desktop/peripherals/touchpad]\n\
             natural-scroll=false\n\
             speed=0.35\n\
             tap-to-click=false\n\
             tap-and-drag=false\n\
             click-method='areas'\n\
             two-finger-scrolling-enabled=false\n\
             disable-while-typing=false\n\
             send-events='disabled-on-external-mouse'\n\
             \n\
             [desktop/peripherals/mouse]\n\
             natural-scroll=true\n\
             speed=-0.25\n\
             left-handed=true\n\
             middle-click-emulation=true\n",
        );
        let mut snap = RingoSettingsSnapshot::default();
        apply_peripheral_settings(&gnome, &mut snap);
        assert!(!snap.touchpad.natural_scroll);
        assert!((snap.touchpad.speed - 0.35).abs() < 1e-6);
        assert!(!snap.touchpad.tap_to_click);
        assert!(!snap.touchpad.tap_and_drag);
        assert_eq!(snap.touchpad.click_method, "areas");
        assert!(!snap.touchpad.two_finger_scrolling_enabled);
        assert!(!snap.touchpad.disable_while_typing);
        assert_eq!(snap.touchpad.send_events, "disabled-on-external-mouse");

        assert!(snap.mouse.natural_scroll);
        assert!((snap.mouse.speed - (-0.25)).abs() < 1e-6);
        assert!(snap.mouse.left_handed);
        assert!(snap.mouse.middle_click_emulation);

        // Verify defaults when keys are omitted (matches gsettings-desktop-schemas & Ringo defaults).
        let mut def = RingoSettingsSnapshot::default();
        apply_peripheral_settings(&HashMap::new(), &mut def);
        assert_eq!(def.appearance, AppearanceMode::Dark);
        assert!((def.glass_tint - 0.61).abs() < 1e-6);
        assert!((def.liquid_glass.dock_tint - 0.61).abs() < 1e-6);
        assert!(def.touchpad.natural_scroll);
        assert!(def.touchpad.tap_to_click);
        assert!(def.touchpad.two_finger_scrolling_enabled);
        assert!(!def.mouse.natural_scroll);
    }

    #[test]
    fn liquid_glass_dock_tint_adjusts_independently_and_in_sync() {
        // Default when dconf has no overrides is 61% (0.61).
        let mut snap = RingoSettingsSnapshot::default();
        apply_liquid_glass_from_dconf(&mut snap, &HashMap::new());
        assert!((snap.glass_tint - 0.61).abs() < 1e-9);
        assert!((snap.liquid_glass.dock_tint - 0.61).abs() < 1e-9);
        assert!((snap.liquid_glass.top_bar_tint - 0.61).abs() < 1e-9);

        // Adjusting dock-tint-strength alone changes only dock_tint when menu/glass-tint are present.
        let mut dconf = HashMap::new();
        dconf.insert("desktop/glass-tint".to_string(), "0.5".to_string());
        dconf.insert("liquid-glass/menu-tint-strength".to_string(), "0.5".to_string());
        dconf.insert("liquid-glass/dock-tint-strength".to_string(), "0.15".to_string());
        apply_liquid_glass_from_dconf(&mut snap, &dconf);
        assert!((snap.glass_tint - 0.5).abs() < 1e-9);
        assert!((snap.liquid_glass.shared_tint - 0.5).abs() < 1e-9);
        assert!((snap.liquid_glass.top_bar_tint - 0.5).abs() < 1e-9);
        assert!((snap.liquid_glass.dock_tint - 0.15).abs() < 1e-9);

        // Updating Appearance slider writes all surfaces together including dock-tint-strength.
        dconf.insert("desktop/glass-tint".to_string(), "0.85".to_string());
        dconf.insert("liquid-glass/menu-tint-strength".to_string(), "0.85".to_string());
        dconf.insert("liquid-glass/dock-tint-strength".to_string(), "0.85".to_string());
        dconf.insert("liquid-glass/top-bar-tint-strength".to_string(), "0.85".to_string());
        apply_liquid_glass_from_dconf(&mut snap, &dconf);
        assert!((snap.glass_tint - 0.85).abs() < 1e-9);
        assert!((snap.liquid_glass.dock_tint - 0.85).abs() < 1e-9);
        assert!((snap.liquid_glass.top_bar_tint - 0.85).abs() < 1e-9);
    }

    #[test]
    fn parses_power_button_action_settings() {
        assert_eq!(PowerButtonAction::default(), PowerButtonAction::Suspend);
        assert_eq!(PowerButtonAction::parse("'nothing'"), Some(PowerButtonAction::Nothing));
        assert_eq!(PowerButtonAction::parse("suspend"), Some(PowerButtonAction::Suspend));
        assert_eq!(PowerButtonAction::parse("'HIBERNATE'"), Some(PowerButtonAction::Hibernate));
        assert_eq!(
            PowerButtonAction::parse("'interactive'"),
            Some(PowerButtonAction::Interactive)
        );
        assert_eq!(PowerButtonAction::parse("'unknown'"), None);
        assert_eq!(PowerButtonAction::parse(""), None);

        let gnome = parse_dconf_dump(
            "[settings-daemon/plugins/power]\n\
             idle-dim=false\n\
             power-button-action='interactive'\n",
        );
        let mut snap = RingoSettingsSnapshot::default();
        assert_eq!(snap.power_button_action, PowerButtonAction::Suspend);
        apply_power_settings(&gnome, &mut snap);
        assert_eq!(snap.power_button_action, PowerButtonAction::Interactive);

        let mut unchanged = RingoSettingsSnapshot::default();
        apply_power_settings(&HashMap::new(), &mut unchanged);
        assert_eq!(unchanged.power_button_action, PowerButtonAction::Suspend);
    }

    #[test]
    fn widget_style_defaults_and_does_not_alter_appearance_key() {
        let mut snap = RingoSettingsSnapshot::default();
        assert_eq!(snap.app_icon_style, "default");
        assert_eq!(snap.widget_style, "default");
        assert!(!snap.is_pixel_art_widgets());

        let base_key = snap.appearance_key();
        snap.widget_style = "pixel-art".to_string();
        assert!(snap.is_pixel_art_widgets());
        assert_eq!(snap.appearance_key(), base_key);

        let dconf = parse_dconf_dump("[desktop]\nwidget-style='PIXEL-ART'\n");
        let norm = ringo_common::widget_style::normalize(&unquote_gvariant_str(
            dconf.get("desktop/widget-style").unwrap(),
        ));
        assert_eq!(norm, "pixel-art");
    }
}
