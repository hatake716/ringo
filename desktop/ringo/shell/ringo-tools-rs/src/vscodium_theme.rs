//! Synthesizes WCAG-contrast-checked VSCodium color & syntax themes from the
//! active Ringo appearance (Light/Dark, fixed 9 accents, Matugen wallpaper
//! multicolor extraction, or 100 manual themes) and merges them cleanly into
//! `~/.config/VSCodium/User/settings.json`.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value};

use crate::accent_io::{Manifest, atomic_text};
use crate::before_light::host_config_home;
use crate::console_theme::{build_ansi16, ensure_min_contrast};
use crate::matugen::{MatugenExtraction, Rgb};
use crate::{ApplyResult, log_msg};

const FALLBACK_ACCENT_HEX: &str = "#3584e4";
pub const RINGO_DARK_THEME_ID: &str = "Ringo Dark";
pub const RINGO_LIGHT_THEME_ID: &str = "Ringo Light";
const DEFAULT_PRODUCT_ICON_THEME: &str = "jetbrains-product-icon-theme";

const MANAGED_OR_DEFAULT_THEMES: &[&str] = &[
    RINGO_DARK_THEME_ID,
    RINGO_LIGHT_THEME_ID,
    "Dark 2026",
    "Light 2026",
    "Default Dark Modern",
    "Dark Modern",
    "Default Light Modern",
    "Light Modern",
    "Default Dark+",
    "Dark+",
    "Default Light+",
    "Light+",
    "Visual Studio Dark",
    "Visual Studio Light",
];

#[derive(Clone, Debug, PartialEq)]
pub struct VscodiumPalette {
    pub dark: bool,
    pub bg: Rgb,
    pub bg_elevated: Rgb,
    pub bg_chrome: Rgb,
    pub bg_hover: Rgb,
    pub bg_input: Rgb,
    pub border: Rgb,
    pub border_subtle: Rgb,
    pub fg: Rgb,
    pub fg_muted: Rgb,
    pub fg_dim: Rgb,
    pub accent: Rgb,
    pub accent_fg: Rgb,
    pub accent_hover: Rgb,
    pub secondary: Rgb,
    pub tertiary: Rgb,
    pub error: Rgb,
    pub ansi16: [Rgb; 16],
}

#[derive(Clone, Debug, PartialEq)]
pub struct VscodiumThemeBundle {
    pub label: String,
    pub light: VscodiumPalette,
    pub dark: VscodiumPalette,
}

fn best_contrasting_fg(bg: Rgb) -> Rgb {
    let white = Rgb { r: 255, g: 255, b: 255 };
    if white.contrast_ratio(bg) >= 4.5 {
        return white;
    }
    let dark = Rgb { r: 0x14, g: 0x15, b: 0x1a };
    if dark.contrast_ratio(bg) >= 4.5 {
        return dark;
    }
    Rgb { r: 0, g: 0, b: 0 }
}

fn hex_rgba(c: Rgb, alpha: u8) -> String {
    format!("#{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, alpha)
}

/// Synthesizes dark + light VSCodium palettes from one of the 9 fixed Ringo accents.
pub fn build_fixed_bundle(
    native: &str,
    light_accent_hex: &str,
    dark_accent_hex: &str,
) -> VscodiumThemeBundle {
    let fallback = Rgb::from_hex(FALLBACK_ACCENT_HEX).unwrap();
    let dark_accent = Rgb::from_hex(dark_accent_hex).unwrap_or(fallback);
    let light_accent_raw = Rgb::from_hex(light_accent_hex).unwrap_or(fallback);

    let dark_bg = Rgb { r: 0x16, g: 0x17, b: 0x1c }.blend(dark_accent, 0.08);
    let dark_elevated = dark_bg.mix_white(0.05);
    let dark_chrome = dark_bg.mix_black(0.18);
    let dark_hover = dark_bg.mix_white(0.10);
    let dark_input = dark_bg.mix_black(0.12);
    let dark_border = dark_bg.mix_white(0.14);
    let dark_border_subtle = dark_bg.mix_white(0.09);
    let dark_fg = ensure_min_contrast(
        Rgb { r: 0xf4, g: 0xf5, b: 0xf8 }.blend(dark_accent.mix_white(0.85), 0.15),
        dark_bg,
        12.0,
        true,
    );
    let dark_fg_muted = ensure_min_contrast(dark_bg.blend(dark_fg, 0.68), dark_elevated, 4.5, true);
    let dark_fg_dim = ensure_min_contrast(dark_bg.blend(dark_fg, 0.44), dark_bg, 3.2, true);
    let dark_accent_fg = best_contrasting_fg(dark_accent);
    let dark_secondary = ensure_min_contrast(
        Rgb { r: 0xc8, g: 0x8d, b: 0xf2 }.blend(dark_accent, 0.15),
        dark_bg,
        4.5,
        true,
    );
    let dark_tertiary = ensure_min_contrast(
        Rgb { r: 0x5c, g: 0xd4, b: 0xff }.blend(dark_accent, 0.12),
        dark_bg,
        4.5,
        true,
    );
    let dark_error = ensure_min_contrast(Rgb { r: 0xf1, g: 0x6b, b: 0x7a }, dark_bg, 4.5, true);

    let dark = VscodiumPalette {
        dark: true,
        bg: dark_bg,
        bg_elevated: dark_elevated,
        bg_chrome: dark_chrome,
        bg_hover: dark_hover,
        bg_input: dark_input,
        border: dark_border,
        border_subtle: dark_border_subtle,
        fg: dark_fg,
        fg_muted: dark_fg_muted,
        fg_dim: dark_fg_dim,
        accent: dark_accent,
        accent_fg: dark_accent_fg,
        accent_hover: dark_accent.mix_white(0.14),
        secondary: dark_secondary,
        tertiary: dark_tertiary,
        error: dark_error,
        ansi16: build_ansi16(dark_bg, dark_fg, dark_accent, true, None, None, None),
    };

    let light_bg = Rgb { r: 0xfb, g: 0xfb, b: 0xfd }.blend(light_accent_raw.mix_white(0.70), 0.12);
    let light_accent = ensure_min_contrast(light_accent_raw, light_bg, 3.2, false);
    let light_elevated = light_bg.mix_black(0.045);
    let light_chrome = light_bg.mix_black(0.075);
    let light_hover = light_bg.mix_black(0.07);
    let light_input = Rgb { r: 0xff, g: 0xff, b: 0xff };
    let light_border = light_bg.mix_black(0.15);
    let light_border_subtle = light_bg.mix_black(0.10);
    let light_fg = ensure_min_contrast(
        Rgb { r: 0x1a, g: 0x1b, b: 0x20 }.blend(dark_accent.mix_black(0.70), 0.12),
        light_bg,
        12.0,
        false,
    );
    let light_fg_muted = ensure_min_contrast(light_bg.blend(light_fg, 0.72), light_elevated, 4.5, false);
    let light_fg_dim = ensure_min_contrast(light_bg.blend(light_fg, 0.48), light_bg, 3.2, false);
    let light_accent_fg = best_contrasting_fg(light_accent);
    let light_secondary = ensure_min_contrast(
        Rgb { r: 0x7d, g: 0x38, b: 0x99 }.blend(light_accent, 0.15),
        light_bg,
        4.5,
        false,
    );
    let light_tertiary = ensure_min_contrast(
        Rgb { r: 0x0b, g: 0x6d, b: 0x88 }.blend(light_accent, 0.12),
        light_bg,
        4.5,
        false,
    );
    let light_error = ensure_min_contrast(Rgb { r: 0xc0, g: 0x1c, b: 0x28 }, light_bg, 4.5, false);

    let light = VscodiumPalette {
        dark: false,
        bg: light_bg,
        bg_elevated: light_elevated,
        bg_chrome: light_chrome,
        bg_hover: light_hover,
        bg_input: light_input,
        border: light_border,
        border_subtle: light_border_subtle,
        fg: light_fg,
        fg_muted: light_fg_muted,
        fg_dim: light_fg_dim,
        accent: light_accent,
        accent_fg: light_accent_fg,
        accent_hover: light_accent.mix_black(0.14),
        secondary: light_secondary,
        tertiary: light_tertiary,
        error: light_error,
        ansi16: build_ansi16(light_bg, light_fg, light_accent, false, None, None, None),
    };

    VscodiumThemeBundle {
        label: format!("Ringo Accent ({native})"),
        light,
        dark,
    }
}

/// Synthesizes dark + light VSCodium palettes from a Matugen or manual theme extraction.
pub fn build_dynamic_bundle(extraction: &MatugenExtraction, label: &str) -> VscodiumThemeBundle {
    let fallback = Rgb::from_hex(FALLBACK_ACCENT_HEX).unwrap();

    // ---- Dark variant -------------------------------------------------------
    let dark_accent_raw = Rgb::from_hex(&extraction.dark.primary).unwrap_or(fallback);
    let raw_dark_bg =
        Rgb::from_hex(&extraction.dark.surface).unwrap_or(Rgb { r: 0x16, g: 0x17, b: 0x1c });
    let dark_bg = if raw_dark_bg.luminance() > 0.08 {
        match Rgb::from_hex(&extraction.dark.surface_container_lowest) {
            Some(low) if low.luminance() <= 0.08 => low,
            _ => raw_dark_bg.mix_black(0.70),
        }
    } else {
        raw_dark_bg
    };
    let dark_accent = ensure_min_contrast(dark_accent_raw, dark_bg, 3.2, true);
    let dark_fg = ensure_min_contrast(
        Rgb::from_hex(&extraction.dark.on_surface).unwrap_or(Rgb { r: 0xf4, g: 0xf5, b: 0xf8 }),
        dark_bg,
        10.0,
        true,
    );
    let dark_elevated_raw = Rgb::from_hex(&extraction.dark.surface_container_low)
        .filter(|c| c.luminance() <= 0.14)
        .unwrap_or_else(|| dark_bg.mix_white(0.05));
    let dark_elevated = if dark_elevated_raw == dark_bg {
        dark_bg.mix_white(0.05)
    } else {
        dark_elevated_raw
    };
    let dark_chrome = Rgb::from_hex(&extraction.dark.surface_container_lowest)
        .filter(|c| c.luminance() <= 0.08)
        .unwrap_or_else(|| dark_bg.mix_black(0.18));
    let dark_hover = Rgb::from_hex(&extraction.dark.surface_container_high)
        .filter(|c| c.luminance() <= 0.18)
        .unwrap_or_else(|| dark_bg.mix_white(0.10));
    let dark_input = dark_chrome;
    let dark_border = Rgb::from_hex(&extraction.dark.outline_variant)
        .filter(|c| c.luminance() <= 0.28)
        .unwrap_or_else(|| dark_bg.mix_white(0.14));
    let dark_border_subtle = dark_bg.blend(dark_border, 0.65);
    let dark_fg_muted = ensure_min_contrast(
        Rgb::from_hex(&extraction.dark.on_surface_variant)
            .unwrap_or_else(|| dark_bg.blend(dark_fg, 0.68)),
        dark_elevated,
        4.5,
        true,
    );
    let dark_fg_dim = ensure_min_contrast(
        Rgb::from_hex(&extraction.dark.outline)
            .unwrap_or_else(|| dark_bg.blend(dark_fg, 0.44)),
        dark_bg,
        3.2,
        true,
    );
    let dark_on_primary_raw = Rgb::from_hex(&extraction.dark.on_primary)
        .unwrap_or_else(|| best_contrasting_fg(dark_accent));
    let dark_accent_fg = if dark_on_primary_raw.contrast_ratio(dark_accent) >= 4.5 {
        dark_on_primary_raw
    } else {
        best_contrasting_fg(dark_accent)
    };
    let dark_secondary = ensure_min_contrast(
        Rgb::from_hex(&extraction.dark.secondary)
            .unwrap_or_else(|| dark_accent.mix_white(0.25)),
        dark_bg,
        4.5,
        true,
    );
    let dark_tertiary = ensure_min_contrast(
        Rgb::from_hex(&extraction.dark.tertiary)
            .unwrap_or_else(|| Rgb { r: 0x5c, g: 0xd4, b: 0xff }),
        dark_bg,
        4.5,
        true,
    );
    let dark_error = ensure_min_contrast(
        Rgb::from_hex(&extraction.dark.error).unwrap_or(Rgb { r: 0xf1, g: 0x6b, b: 0x7a }),
        dark_bg,
        4.5,
        true,
    );
    let dark_ansi = build_ansi16(
        dark_bg,
        dark_fg,
        dark_accent,
        true,
        Rgb::from_hex(&extraction.dark.surface_container_high).filter(|c| c.luminance() <= 0.20),
        Rgb::from_hex(&extraction.dark.outline),
        Rgb::from_hex(&extraction.dark.on_surface_variant),
    );

    let dark = VscodiumPalette {
        dark: true,
        bg: dark_bg,
        bg_elevated: dark_elevated,
        bg_chrome: dark_chrome,
        bg_hover: dark_hover,
        bg_input: dark_input,
        border: dark_border,
        border_subtle: dark_border_subtle,
        fg: dark_fg,
        fg_muted: dark_fg_muted,
        fg_dim: dark_fg_dim,
        accent: dark_accent,
        accent_fg: dark_accent_fg,
        accent_hover: dark_accent.mix_white(0.12),
        secondary: dark_secondary,
        tertiary: dark_tertiary,
        error: dark_error,
        ansi16: dark_ansi,
    };

    // ---- Light variant ------------------------------------------------------
    let light_bg =
        Rgb::from_hex(&extraction.light.surface).unwrap_or(Rgb { r: 0xfb, g: 0xfb, b: 0xfd });
    let light_is_dark = light_bg.luminance() < 0.5;
    let light_accent_raw = Rgb::from_hex(&extraction.light.primary).unwrap_or(fallback);
    let light_accent = ensure_min_contrast(light_accent_raw, light_bg, 3.2, light_is_dark);
    let light_fg = ensure_min_contrast(
        Rgb::from_hex(&extraction.light.on_surface).unwrap_or(Rgb { r: 0x1a, g: 0x1b, b: 0x20 }),
        light_bg,
        10.0,
        light_is_dark,
    );
    let light_elevated_raw = Rgb::from_hex(&extraction.light.surface_container_low)
        .unwrap_or_else(|| light_bg.mix_black(0.045));
    let light_elevated = if light_elevated_raw == light_bg {
        light_bg.mix_black(0.045)
    } else {
        light_elevated_raw
    };
    let light_chrome = Rgb::from_hex(&extraction.light.surface_container)
        .unwrap_or_else(|| light_bg.mix_black(0.075));
    let light_hover = Rgb::from_hex(&extraction.light.surface_container_high)
        .unwrap_or_else(|| light_bg.mix_black(0.07));
    let light_input = Rgb::from_hex(&extraction.light.surface_container_lowest)
        .unwrap_or(Rgb { r: 0xff, g: 0xff, b: 0xff });
    let light_border = Rgb::from_hex(&extraction.light.outline_variant)
        .unwrap_or_else(|| light_bg.mix_black(0.15));
    let light_border_subtle = light_bg.blend(light_border, 0.70);
    let light_fg_muted = ensure_min_contrast(
        Rgb::from_hex(&extraction.light.on_surface_variant)
            .unwrap_or_else(|| light_bg.blend(light_fg, 0.72)),
        light_elevated,
        4.5,
        light_is_dark,
    );
    let light_fg_dim = ensure_min_contrast(
        Rgb::from_hex(&extraction.light.outline)
            .unwrap_or_else(|| light_bg.blend(light_fg, 0.48)),
        light_bg,
        3.2,
        light_is_dark,
    );
    let light_on_primary_raw = Rgb::from_hex(&extraction.light.on_primary)
        .unwrap_or_else(|| best_contrasting_fg(light_accent));
    let light_accent_fg = if light_on_primary_raw.contrast_ratio(light_accent) >= 4.5 {
        light_on_primary_raw
    } else {
        best_contrasting_fg(light_accent)
    };
    let light_secondary = ensure_min_contrast(
        Rgb::from_hex(&extraction.light.secondary)
            .unwrap_or_else(|| Rgb { r: 0x7d, g: 0x38, b: 0x99 }),
        light_bg,
        4.5,
        light_is_dark,
    );
    let light_tertiary = ensure_min_contrast(
        Rgb::from_hex(&extraction.light.tertiary)
            .unwrap_or_else(|| Rgb { r: 0x0b, g: 0x6d, b: 0x88 }),
        light_bg,
        4.5,
        light_is_dark,
    );
    let light_error = ensure_min_contrast(
        Rgb::from_hex(&extraction.light.error).unwrap_or(Rgb { r: 0xc0, g: 0x1c, b: 0x28 }),
        light_bg,
        4.5,
        light_is_dark,
    );
    let light_ansi = build_ansi16(
        light_bg,
        light_fg,
        light_accent,
        light_is_dark,
        Some(light_fg),
        Rgb::from_hex(&extraction.light.outline),
        Rgb::from_hex(&extraction.light.surface_container_high),
    );

    let light = VscodiumPalette {
        dark: light_is_dark,
        bg: light_bg,
        bg_elevated: light_elevated,
        bg_chrome: light_chrome,
        bg_hover: light_hover,
        bg_input: light_input,
        border: light_border,
        border_subtle: light_border_subtle,
        fg: light_fg,
        fg_muted: light_fg_muted,
        fg_dim: light_fg_dim,
        accent: light_accent,
        accent_fg: light_accent_fg,
        accent_hover: if light_is_dark {
            light_accent.mix_white(0.12)
        } else {
            light_accent.mix_black(0.12)
        },
        secondary: light_secondary,
        tertiary: light_tertiary,
        error: light_error,
        ansi16: light_ansi,
    };

    VscodiumThemeBundle {
        label: format!("Ringo {label}"),
        light,
        dark,
    }
}

pub fn render_color_customizations(p: &VscodiumPalette) -> Map<String, Value> {
    let mut m = Map::new();
    let mut put = |k: &str, v: String| {
        m.insert(k.to_string(), Value::String(v));
    };

    let highlight_fg = ensure_min_contrast(p.accent, p.bg_elevated, 4.5, p.dark);
    let line_hl = if p.dark {
        hex_rgba(Rgb { r: 255, g: 255, b: 255 }, 0x0c)
    } else {
        hex_rgba(Rgb { r: 0, g: 0, b: 0 }, 0x08)
    };
    let scroll_bg = if p.dark {
        hex_rgba(Rgb { r: 255, g: 255, b: 255 }, 0x20)
    } else {
        hex_rgba(Rgb { r: 0, g: 0, b: 0 }, 0x1c)
    };
    let scroll_hover = if p.dark {
        hex_rgba(Rgb { r: 255, g: 255, b: 255 }, 0x38)
    } else {
        hex_rgba(Rgb { r: 0, g: 0, b: 0 }, 0x33)
    };

    put("focusBorder", p.accent.hex());
    put("foreground", p.fg.hex());
    put("descriptionForeground", p.fg_muted.hex());
    put("errorForeground", p.error.hex());
    put("selection.background", hex_rgba(p.accent, 0x55));
    put("widget.border", p.border.hex());
    put("sash.hoverBorder", p.accent.hex());
    put("icon.foreground", p.fg_muted.hex());

    put("titleBar.activeBackground", p.bg_chrome.hex());
    put("titleBar.activeForeground", p.fg.hex());
    put("titleBar.inactiveBackground", p.bg_chrome.hex());
    put("titleBar.inactiveForeground", p.fg_dim.hex());
    put("titleBar.border", p.border_subtle.hex());

    put("activityBar.background", p.bg_chrome.hex());
    put("activityBar.foreground", p.fg.hex());
    put("activityBar.inactiveForeground", p.fg_dim.hex());
    put("activityBar.activeBorder", p.accent.hex());
    put("activityBar.border", p.border_subtle.hex());
    put("activityBarBadge.background", p.accent.hex());
    put("activityBarBadge.foreground", p.accent_fg.hex());

    put("sideBar.background", p.bg_elevated.hex());
    put("sideBar.foreground", p.fg.hex());
    put("sideBar.border", p.border_subtle.hex());
    put("sideBarTitle.foreground", p.fg.hex());
    put("sideBarSectionHeader.background", p.bg_hover.hex());
    put("sideBarSectionHeader.foreground", p.fg.hex());
    put("sideBarSectionHeader.border", p.border_subtle.hex());

    put("editorGroup.border", p.border_subtle.hex());
    put("editorGroupHeader.tabsBackground", p.bg_chrome.hex());
    put("editorGroupHeader.tabsBorder", p.border_subtle.hex());

    put("tab.activeBackground", p.bg.hex());
    put("tab.activeForeground", p.fg.hex());
    put("tab.activeBorderTop", p.accent.hex());
    put("tab.inactiveBackground", p.bg_chrome.hex());
    put("tab.inactiveForeground", p.fg_muted.hex());
    put("tab.hoverBackground", p.bg_hover.hex());
    put("tab.border", p.border_subtle.hex());

    put("editor.background", p.bg.hex());
    put("editor.foreground", p.fg.hex());
    put("editorLineNumber.foreground", p.fg_dim.hex());
    put("editorLineNumber.activeForeground", p.fg.hex());
    put("editorCursor.foreground", p.accent.hex());
    put("editor.lineHighlightBackground", line_hl);
    put("editor.selectionBackground", hex_rgba(p.accent, 0x48));
    put("editor.inactiveSelectionBackground", hex_rgba(p.accent, 0x26));
    put("editor.selectionHighlightBackground", hex_rgba(p.accent, 0x2e));
    put("editor.findMatchBackground", hex_rgba(p.accent, 0x66));
    put("editor.findMatchHighlightBackground", hex_rgba(p.accent, 0x33));
    put("editorIndentGuide.background1", p.border_subtle.hex());
    put("editorIndentGuide.activeBackground1", p.fg_dim.hex());
    put("editorBracketMatch.background", hex_rgba(p.accent, 0x28));
    put("editorBracketMatch.border", p.accent.hex());

    put("editorWidget.background", p.bg_elevated.hex());
    put("editorWidget.foreground", p.fg.hex());
    put("editorWidget.border", p.border.hex());
    put("editorSuggestWidget.background", p.bg_elevated.hex());
    put("editorSuggestWidget.border", p.border.hex());
    put("editorSuggestWidget.selectedBackground", p.accent.hex());
    put("editorSuggestWidget.highlightForeground", highlight_fg.hex());
    put("editorHoverWidget.background", p.bg_elevated.hex());
    put("editorHoverWidget.border", p.border.hex());

    put("statusBar.background", p.bg_chrome.hex());
    put("statusBar.foreground", p.fg.hex());
    put("statusBar.border", p.border_subtle.hex());
    put("statusBar.noFolderBackground", p.bg_chrome.hex());
    put("statusBar.debuggingBackground", p.accent.hex());
    put("statusBar.debuggingForeground", p.accent_fg.hex());
    put("statusBarItem.remoteBackground", p.accent.hex());
    put("statusBarItem.remoteForeground", p.accent_fg.hex());
    put("statusBarItem.hoverBackground", p.bg_hover.hex());

    put("panel.background", p.bg.hex());
    put("panel.border", p.border_subtle.hex());
    put("panelTitle.activeBorder", p.accent.hex());
    put("panelTitle.activeForeground", p.fg.hex());
    put("panelTitle.inactiveForeground", p.fg_muted.hex());

    put("button.background", p.accent.hex());
    put("button.foreground", p.accent_fg.hex());
    put("button.hoverBackground", p.accent_hover.hex());
    put("button.secondaryBackground", p.bg_hover.hex());
    put("button.secondaryForeground", p.fg.hex());
    put("badge.background", p.accent.hex());
    put("badge.foreground", p.accent_fg.hex());

    put("input.background", p.bg_input.hex());
    put("input.foreground", p.fg.hex());
    put("input.border", p.border.hex());
    put("input.placeholderForeground", p.fg_dim.hex());
    put("dropdown.background", p.bg_input.hex());
    put("dropdown.foreground", p.fg.hex());
    put("dropdown.border", p.border.hex());

    put("list.activeSelectionBackground", p.accent.hex());
    put("list.activeSelectionForeground", p.accent_fg.hex());
    put("list.inactiveSelectionBackground", p.bg_hover.hex());
    put("list.hoverBackground", p.bg_hover.hex());
    put("list.highlightForeground", highlight_fg.hex());
    put("list.focusOutline", p.accent.hex());

    put("menu.background", p.bg_elevated.hex());
    put("menu.foreground", p.fg.hex());
    put("menu.selectionBackground", p.accent.hex());
    put("menu.selectionForeground", p.accent_fg.hex());
    put("menu.border", p.border.hex());
    put("menu.separatorBackground", p.border_subtle.hex());

    put("quickInput.background", p.bg_elevated.hex());
    put("quickInput.foreground", p.fg.hex());
    put("quickInputList.focusBackground", p.accent.hex());
    put("quickInputList.focusForeground", p.accent_fg.hex());

    put("progressBar.background", p.accent.hex());
    put("scrollbarSlider.background", scroll_bg);
    put("scrollbarSlider.hoverBackground", scroll_hover);
    put("scrollbarSlider.activeBackground", hex_rgba(p.accent, 0xaa));

    put("gitDecoration.modifiedResourceForeground", p.ansi16[12].hex());
    put("gitDecoration.untrackedResourceForeground", p.ansi16[10].hex());
    put("gitDecoration.deletedResourceForeground", p.ansi16[9].hex());
    put("gitDecoration.ignoredResourceForeground", p.fg_dim.hex());

    put("terminal.background", p.bg.hex());
    put("terminal.foreground", p.fg.hex());
    put("terminalCursor.foreground", p.accent.hex());
    put("terminal.selectionBackground", hex_rgba(p.accent, 0x55));

    const ANSI_KEYS: [&str; 16] = [
        "terminal.ansiBlack",
        "terminal.ansiRed",
        "terminal.ansiGreen",
        "terminal.ansiYellow",
        "terminal.ansiBlue",
        "terminal.ansiMagenta",
        "terminal.ansiCyan",
        "terminal.ansiWhite",
        "terminal.ansiBrightBlack",
        "terminal.ansiBrightRed",
        "terminal.ansiBrightGreen",
        "terminal.ansiBrightYellow",
        "terminal.ansiBrightBlue",
        "terminal.ansiBrightMagenta",
        "terminal.ansiBrightCyan",
        "terminal.ansiBrightWhite",
    ];
    for (key, c) in ANSI_KEYS.iter().zip(p.ansi16.iter()) {
        put(key, c.hex());
    }

    m
}

pub fn render_token_customizations(p: &VscodiumPalette) -> Map<String, Value> {
    let mut m = Map::new();
    let comments = ensure_min_contrast(p.fg_dim, p.bg, 3.2, p.dark);
    let keywords = ensure_min_contrast(p.accent, p.bg, 4.5, p.dark);
    let strings = ensure_min_contrast(p.ansi16[10], p.bg, 4.5, p.dark);
    let functions = ensure_min_contrast(p.tertiary, p.bg, 4.5, p.dark);
    let types = ensure_min_contrast(p.secondary, p.bg, 4.5, p.dark);
    let numbers = ensure_min_contrast(p.ansi16[11], p.bg, 4.5, p.dark);
    let variables = p.fg;

    m.insert("comments".to_string(), Value::String(comments.hex()));
    m.insert("keywords".to_string(), Value::String(keywords.hex()));
    m.insert("strings".to_string(), Value::String(strings.hex()));
    m.insert("functions".to_string(), Value::String(functions.hex()));
    m.insert("types".to_string(), Value::String(types.hex()));
    m.insert("numbers".to_string(), Value::String(numbers.hex()));
    m.insert("variables".to_string(), Value::String(variables.hex()));
    m
}

/// Strips UTF-8 BOM, `//` and `/* */` comments outside string literals, and
/// trailing commas before `]` or `}` so JSONC `settings.json` files parse cleanly.
pub fn strip_jsonc(input: &str) -> String {
    let s = input.strip_prefix('\u{feff}').unwrap_or(input);
    let bytes = s.as_bytes();
    let mut no_comments = String::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            let ch = s[i..].chars().next().unwrap();
            no_comments.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }

        if b == b'"' {
            in_string = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }

        let ch = s[i..].chars().next().unwrap();
        no_comments.push(ch);
        i += ch.len_utf8();
    }

    // Second pass: drop trailing commas immediately followed by optional whitespace + `}` or `]`.
    let nb = no_comments.as_bytes();
    let mut out = String::with_capacity(nb.len());
    let mut j = 0;
    in_string = false;
    escaped = false;
    while j < nb.len() {
        let ch = no_comments[j..].chars().next().unwrap();
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            j += ch.len_utf8();
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push('"');
            j += 1;
            continue;
        }
        if ch == ',' {
            let mut k = j + 1;
            while k < nb.len() && nb[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nb.len() && (nb[k] == b'}' || nb[k] == b']') {
                j += 1;
                continue;
            }
        }
        out.push(ch);
        j += ch.len_utf8();
    }
    out
}

fn is_managed_or_unset_theme(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty() || MANAGED_OR_DEFAULT_THEMES.contains(&s.as_str()),
        _ => false,
    }
}

pub fn sync_vscodium_theme_at(
    cfg_home: &Path,
    mode: &str,
    bundle: &VscodiumThemeBundle,
    result: &mut ApplyResult,
) {
    let vsc_dir = cfg_home.join("VSCodium");
    let user_dir = vsc_dir.join("User");
    for p in [&vsc_dir, &user_dir] {
        if fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            return;
        }
    }
    let settings_path = user_dir.join("settings.json");
    if fs::symlink_metadata(&settings_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }

    let existing_raw = match fs::read_to_string(&settings_path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            log_msg(&format!("vscodium {}: {e}", settings_path.display()));
            return;
        }
    };

    let mut root_obj: Map<String, Value> = match existing_raw.as_deref() {
        None => Map::new(),
        Some(raw) if raw.trim().is_empty() => Map::new(),
        Some(raw) => {
            let clean = strip_jsonc(raw);
            match serde_json::from_str::<Value>(&clean) {
                Ok(Value::Object(obj)) => obj,
                Ok(_) => {
                    log_msg(&format!(
                        "vscodium {}: top-level JSON is not an object, preserving file",
                        settings_path.display()
                    ));
                    return;
                }
                Err(e) => {
                    log_msg(&format!(
                        "vscodium {}: invalid JSONC ({e}), preserving file",
                        settings_path.display()
                    ));
                    return;
                }
            }
        }
    };

    let active_theme = if mode == "light" {
        RINGO_LIGHT_THEME_ID
    } else {
        RINGO_DARK_THEME_ID
    };

    if is_managed_or_unset_theme(root_obj.get("workbench.colorTheme")) {
        root_obj.insert(
            "workbench.colorTheme".to_string(),
            Value::String(active_theme.to_string()),
        );
    }
    if is_managed_or_unset_theme(root_obj.get("workbench.preferredDarkColorTheme")) {
        root_obj.insert(
            "workbench.preferredDarkColorTheme".to_string(),
            Value::String(RINGO_DARK_THEME_ID.to_string()),
        );
    }
    if is_managed_or_unset_theme(root_obj.get("workbench.preferredLightColorTheme")) {
        root_obj.insert(
            "workbench.preferredLightColorTheme".to_string(),
            Value::String(RINGO_LIGHT_THEME_ID.to_string()),
        );
    }
    let unset_product_icon = match root_obj.get("workbench.productIconTheme") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    };
    if unset_product_icon {
        root_obj.insert(
            "workbench.productIconTheme".to_string(),
            Value::String(DEFAULT_PRODUCT_ICON_THEME.to_string()),
        );
    }

    let mut color_cust = match root_obj.get("workbench.colorCustomizations") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    color_cust.insert(
        format!("[{RINGO_DARK_THEME_ID}]"),
        Value::Object(render_color_customizations(&bundle.dark)),
    );
    color_cust.insert(
        format!("[{RINGO_LIGHT_THEME_ID}]"),
        Value::Object(render_color_customizations(&bundle.light)),
    );
    root_obj.insert(
        "workbench.colorCustomizations".to_string(),
        Value::Object(color_cust),
    );

    let mut token_cust = match root_obj.get("editor.tokenColorCustomizations") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    token_cust.insert(
        format!("[{RINGO_DARK_THEME_ID}]"),
        Value::Object(render_token_customizations(&bundle.dark)),
    );
    token_cust.insert(
        format!("[{RINGO_LIGHT_THEME_ID}]"),
        Value::Object(render_token_customizations(&bundle.light)),
    );
    root_obj.insert(
        "editor.tokenColorCustomizations".to_string(),
        Value::Object(token_cust),
    );

    let mut rendered = match serde_json::to_string_pretty(&Value::Object(root_obj)) {
        Ok(s) => s,
        Err(e) => {
            log_msg(&format!("vscodium serialize: {e}"));
            return;
        }
    };
    rendered.push('\n');

    if existing_raw.as_deref() == Some(rendered.as_str()) {
        return;
    }

    match atomic_text(&settings_path, &rendered, cfg_home) {
        Ok(true) => {
            result.changed.push(settings_path);
            result.kinds.insert("vscodium");
        }
        Ok(false) => {}
        Err(e) => {
            log_msg(&format!("vscodium {}: {e}", settings_path.display()));
            result.problems += 1;
        }
    }
}

pub fn sync_vscodium_theme(mode: &str, bundle: &VscodiumThemeBundle, result: &mut ApplyResult) {
    let cfg_home = host_config_home();
    sync_vscodium_theme_at(&cfg_home, mode, bundle, result);
}

pub fn sync_fixed_accent(
    manifest: &Manifest,
    native: &str,
    mode: &str,
    result: &mut ApplyResult,
) {
    let Ok(light_e) = manifest.entry(native, "light") else {
        return;
    };
    let Ok(dark_e) = manifest.entry(native, "dark") else {
        return;
    };
    let bundle = build_fixed_bundle(native, &light_e.background, &dark_e.background);
    sync_vscodium_theme(mode, &bundle, result);
}

pub fn sync_dynamic_palette(
    extraction: &MatugenExtraction,
    choice: &str,
    mode: &str,
    result: &mut ApplyResult,
) {
    let label = if choice == "manual" {
        "Manual"
    } else {
        "Multicolor"
    };
    let bundle = build_dynamic_bundle(extraction, label);
    sync_vscodium_theme(mode, &bundle, result);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accent_io::ACCENT_NAMES;
    use crate::matugen::MatugenModeTokens;
    use std::collections::{BTreeMap, BTreeSet};

    fn assert_vsc_contrast(p: &VscodiumPalette, min_fg: f64, label: &str) {
        let fg_ratio = p.fg.contrast_ratio(p.bg);
        assert!(
            fg_ratio >= min_fg,
            "{label}: fg/bg contrast {fg_ratio:.2} < {min_fg:.2}"
        );
        let accent_fg_ratio = p.accent_fg.contrast_ratio(p.accent);
        assert!(
            accent_fg_ratio >= 4.5,
            "{label}: accent_fg/accent contrast {accent_fg_ratio:.2} < 4.5"
        );
        let muted_ratio = p.fg_muted.contrast_ratio(p.bg_elevated);
        assert!(
            muted_ratio >= 4.5,
            "{label}: fg_muted/bg_elevated contrast {muted_ratio:.2} < 4.5"
        );
        let tok = render_token_customizations(p);
        for k in ["keywords", "strings", "functions", "types", "numbers"] {
            let hex = tok[k].as_str().unwrap();
            let c = Rgb::from_hex(hex).unwrap();
            let r = c.contrast_ratio(p.bg);
            assert!(r >= 4.5, "{label}: token {k} contrast {r:.2} < 4.5");
        }
    }

    #[test]
    fn fixed_accents_produce_distinct_accessible_vscodium_themes() {
        let samples = [
            ("blue", "#6ea6ec", "#3584e4"),
            ("purple", "#b076c3", "#9141ac"),
            ("pink", "#e18db6", "#d56199"),
            ("red", "#ed6877", "#e62d42"),
            ("orange", "#f28947", "#ed5b00"),
            ("yellow", "#d7a947", "#c88800"),
            ("green", "#71b27d", "#3a944a"),
            ("teal", "#5fb0be", "#2190a4"),
            ("slate", "#97a6b3", "#6f8396"),
        ];
        assert_eq!(samples.len(), ACCENT_NAMES.len());

        let mut dark_accents = BTreeSet::new();
        for (native, light_hex, dark_hex) in samples {
            let b = build_fixed_bundle(native, light_hex, dark_hex);
            assert!(dark_accents.insert(b.dark.accent.hex()), "dup {native}");
            assert_vsc_contrast(&b.dark, 12.0, &format!("{native}/dark"));
            assert_vsc_contrast(&b.light, 12.0, &format!("{native}/light"));
            let dark_map = render_color_customizations(&b.dark);
            assert_eq!(dark_map["editor.background"], b.dark.bg.hex());
            assert_eq!(dark_map["terminal.ansiBlue"], b.dark.ansi16[4].hex());
        }
    }

    #[test]
    fn dynamic_bundles_handle_multicolor_and_bright_manual_dark_surface() {
        let make_tokens = |primary: &str, surface: &str, on_surface: &str, lowest: &str, high: &str, outline: &str, on_var: &str| {
            MatugenModeTokens {
                primary: primary.into(),
                on_primary: "#ffffff".into(),
                primary_container: primary.into(),
                on_primary_container: on_surface.into(),
                secondary: "#bb9af7".into(),
                on_secondary: "#ffffff".into(),
                secondary_container: high.into(),
                on_secondary_container: on_surface.into(),
                tertiary: "#7dcfff".into(),
                on_tertiary: "#ffffff".into(),
                tertiary_container: high.into(),
                on_tertiary_container: on_surface.into(),
                error: "#ba1a1a".into(),
                on_error: "#ffffff".into(),
                error_container: "#ffdad6".into(),
                on_error_container: "#410002".into(),
                background: surface.into(),
                on_background: on_surface.into(),
                surface: surface.into(),
                surface_dim: surface.into(),
                surface_bright: high.into(),
                surface_container_lowest: lowest.into(),
                surface_container_low: surface.into(),
                surface_container: high.into(),
                surface_container_high: high.into(),
                surface_container_highest: high.into(),
                on_surface: on_surface.into(),
                on_surface_variant: on_var.into(),
                outline: outline.into(),
                outline_variant: outline.into(),
                inverse_surface: on_surface.into(),
                inverse_on_surface: surface.into(),
                inverse_primary: primary.into(),
                source_color: primary.into(),
            }
        };

        let matugen_ex = MatugenExtraction {
            source_color: "#8b2e2a".into(),
            light: make_tokens("#904a45", "#fff8f7", "#231918", "#ffffff", "#f6e4e2", "#857371", "#534342"),
            dark: make_tokens("#ffb3ac", "#1a1110", "#f1dedc", "#140c0b", "#322827", "#a08c8a", "#d8c2bf"),
            base16_light: BTreeMap::new(),
            base16_dark: BTreeMap::new(),
        };
        let manual_ex = MatugenExtraction {
            source_color: "#7aa2f7".into(),
            light: make_tokens("#2e7de9", "#e1e2e7", "#3760bf", "#ffffff", "#d5d6db", "#8990b3", "#6172b0"),
            dark: make_tokens("#7aa2f7", "#d0d5e0", "#c0caf5", "#12131a", "#24283b", "#565f89", "#a9b1d6"),
            base16_light: BTreeMap::new(),
            base16_dark: BTreeMap::new(),
        };

        let mc = build_dynamic_bundle(&matugen_ex, "Multicolor");
        let mn = build_dynamic_bundle(&manual_ex, "Manual");
        assert!(mn.dark.bg.luminance() <= 0.08);
        assert_vsc_contrast(&mc.dark, 10.0, "multicolor/dark");
        assert_vsc_contrast(&mc.light, 10.0, "multicolor/light");
        assert_vsc_contrast(&mn.dark, 10.0, "manual/dark");
        assert_vsc_contrast(&mn.light, 10.0, "manual/light");
    }

    #[test]
    fn strip_jsonc_handles_comments_urls_and_trailing_commas() {
        let src = "\u{feff}{\n\
            // line comment\n\
            \"url\": \"https://example.com/a/*b*/\", /* inline comment */\n\
            \"arr\": [1, 2,],\n\
            /* multi\nline */\n\
            \"workbench.colorTheme\": \"Dark 2026\",\n\
        }\n";
        let clean = strip_jsonc(src);
        let parsed: Value = serde_json::from_str(&clean).unwrap();
        assert_eq!(parsed["url"], "https://example.com/a/*b*/");
        assert_eq!(parsed["arr"], serde_json::json!([1, 2]));
        assert_eq!(parsed["workbench.colorTheme"], "Dark 2026");
    }

    #[test]
    fn sync_merges_settings_respects_custom_theme_and_noops_on_repeat() {
        let td = tempfile::tempdir().unwrap();
        let cfg_home = td.path().join("config");
        fs::create_dir_all(&cfg_home).unwrap();
        let bundle = build_fixed_bundle("teal", "#5fb0be", "#2190a4");

        // 1. Fresh install creates settings.json with Ringo Dark + jetbrains-product-icon-theme
        let mut r1 = ApplyResult::default();
        sync_vscodium_theme_at(&cfg_home, "dark", &bundle, &mut r1);
        assert_eq!(r1.problems, 0);
        assert_eq!(r1.changed.len(), 1);
        assert!(r1.kinds.contains("vscodium"));
        let settings_path = cfg_home.join("VSCodium/User/settings.json");
        let parsed1: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(parsed1["workbench.colorTheme"], "Ringo Dark");
        assert_eq!(parsed1["workbench.preferredDarkColorTheme"], "Ringo Dark");
        assert_eq!(parsed1["workbench.preferredLightColorTheme"], "Ringo Light");
        assert_eq!(parsed1["workbench.productIconTheme"], "jetbrains-product-icon-theme");
        assert!(parsed1["workbench.colorCustomizations"]["[Ringo Dark]"].is_object());
        assert!(parsed1["workbench.colorCustomizations"]["[Ringo Light]"].is_object());
        assert!(parsed1["editor.tokenColorCustomizations"]["[Ringo Dark]"].is_object());

        // 2. Repeat call is a strict no-op
        let mut r2 = ApplyResult::default();
        sync_vscodium_theme_at(&cfg_home, "dark", &bundle, &mut r2);
        assert_eq!(r2.problems, 0);
        assert!(r2.changed.is_empty());

        // 3. Switch to light updates workbench.colorTheme to Ringo Light
        let mut r3 = ApplyResult::default();
        sync_vscodium_theme_at(&cfg_home, "light", &bundle, &mut r3);
        assert_eq!(r3.changed.len(), 1);
        let parsed3: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(parsed3["workbench.colorTheme"], "Ringo Light");

        // 4. Custom user theme & custom customizations in JSONC are preserved
        fs::write(
            &settings_path,
            "{\n  // user config\n  \"workbench.colorTheme\": \"Dracula\",\n  \"editor.fontSize\": 14,\n  \"workbench.colorCustomizations\": {\n    \"[Dracula]\": { \"editor.background\": \"#000000\" },\n  },\n}\n",
        )
        .unwrap();
        let mut r4 = ApplyResult::default();
        sync_vscodium_theme_at(&cfg_home, "dark", &bundle, &mut r4);
        assert_eq!(r4.problems, 0);
        let parsed4: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(parsed4["workbench.colorTheme"], "Dracula");
        assert_eq!(parsed4["editor.fontSize"], 14);
        assert_eq!(
            parsed4["workbench.colorCustomizations"]["[Dracula]"]["editor.background"],
            "#000000"
        );
        assert!(parsed4["workbench.colorCustomizations"]["[Ringo Dark]"].is_object());
    }
}
