//! Synthesizes WCAG-contrast-checked OpenCode Desktop & CLI/TUI color themes
//! from the active Ringo appearance (Light/Dark, fixed 9 accents, Matugen
//! wallpaper multicolor extraction, or 100 manual themes), writes a unified
//! `~/.config/opencode/themes/ringo.json`, merges settings cleanly into
//! `~/.config/opencode/cli.json`, and live-reloads running OpenCode TUI
//! processes via `SIGUSR2`.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde_json::{Map, Value};

use crate::accent_io::{Manifest, atomic_text};
use crate::before_light::host_config_home;
use crate::console_theme::{build_ansi16, ensure_min_contrast};
use crate::matugen::{MatugenExtraction, Rgb};
use crate::vscodium_theme::strip_jsonc;
use crate::{ApplyResult, log_msg};

const FALLBACK_ACCENT_HEX: &str = "#3584e4";
pub const RINGO_THEME_ID: &str = "ringo";
pub const RINGO_THEME_NAME: &str = "Ringo";
pub const CLI_SCHEMA_URL: &str = "https://opencode.ai/v2/cli.json";

const MANAGED_OR_DEFAULT_THEMES: &[&str] = &[
    RINGO_THEME_ID,
    "opencode",
    "opencode-classic",
    "opencode2",
    "system",
];

const NON_TUI_SUBCOMMANDS: &[&str] = &[
    "serve",
    "service",
    "acp",
    "run",
    "api",
    "debug",
    "auth",
    "mcp",
    "plugin",
    "models",
    "stats",
    "upgrade",
    "update",
    "uninstall",
    "session",
    "reload",
    "machine",
    "pair",
];

const CLI_VALUE_FLAGS: &[&str] = &[
    "--server",
    "--session",
    "-s",
    "--prompt",
    "-p",
    "--completions",
    "--log-level",
];

#[derive(Clone, Debug, PartialEq)]
pub struct OpencodePalette {
    pub dark: bool,
    pub bg: Rgb,
    pub bg_elevated: Rgb,
    pub bg_element: Rgb,
    pub border: Rgb,
    pub border_active: Rgb,
    pub border_subtle: Rgb,
    pub fg: Rgb,
    pub fg_muted: Rgb,
    pub fg_dim: Rgb,
    pub accent: Rgb,
    pub accent_fg: Rgb,
    pub secondary: Rgb,
    pub tertiary: Rgb,
    pub success: Rgb,
    pub warning: Rgb,
    pub error: Rgb,
    pub syntax_comment: Rgb,
    pub syntax_keyword: Rgb,
    pub syntax_function: Rgb,
    pub syntax_variable: Rgb,
    pub syntax_string: Rgb,
    pub syntax_number: Rgb,
    pub syntax_type: Rgb,
    pub syntax_operator: Rgb,
    pub syntax_punctuation: Rgb,
    pub diff_added: Rgb,
    pub diff_removed: Rgb,
    pub diff_highlight_added: Rgb,
    pub diff_highlight_removed: Rgb,
    pub diff_added_bg: Rgb,
    pub diff_removed_bg: Rgb,
    pub diff_added_line_bg: Rgb,
    pub diff_removed_line_bg: Rgb,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpencodeThemeBundle {
    pub label: String,
    pub light: OpencodePalette,
    pub dark: OpencodePalette,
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

struct PaletteInputs {
    dark: bool,
    bg: Rgb,
    bg_elevated: Rgb,
    bg_element: Rgb,
    border: Rgb,
    fg_raw: Rgb,
    fg_muted_raw: Rgb,
    fg_dim_raw: Rgb,
    accent_raw: Rgb,
    on_primary_raw: Option<Rgb>,
    secondary_raw: Rgb,
    tertiary_raw: Rgb,
    error_raw: Rgb,
    ansi16: [Rgb; 16],
    min_fg_contrast: f64,
}

fn ensure_contrast_on_both(color: Rgb, bg: Rgb, bg_elevated: Rgb, min_ratio: f64, lighten: bool) -> Rgb {
    let c1 = ensure_min_contrast(color, bg, min_ratio, lighten);
    ensure_min_contrast(c1, bg_elevated, min_ratio, lighten)
}

fn synthesize_palette(inp: PaletteInputs) -> OpencodePalette {
    let dark = inp.dark;
    let bg = inp.bg;
    let bg_elevated = inp.bg_elevated;
    let bg_element = inp.bg_element;

    let accent = ensure_min_contrast(inp.accent_raw, bg, 3.2, dark);
    let accent_fg = match inp.on_primary_raw {
        Some(on_p) if on_p.contrast_ratio(accent) >= 4.5 => on_p,
        _ => best_contrasting_fg(accent),
    };
    let fg = ensure_contrast_on_both(inp.fg_raw, bg, bg_elevated, inp.min_fg_contrast, dark);
    let fg_muted = ensure_contrast_on_both(inp.fg_muted_raw, bg, bg_elevated, 4.5, dark);
    let fg_dim = ensure_contrast_on_both(inp.fg_dim_raw, bg, bg_elevated, 3.2, dark);

    let secondary = ensure_contrast_on_both(inp.secondary_raw, bg, bg_elevated, 4.5, dark);
    let tertiary = ensure_contrast_on_both(inp.tertiary_raw, bg, bg_elevated, 4.5, dark);
    let success = ensure_contrast_on_both(inp.ansi16[10], bg, bg_elevated, 4.5, dark);
    let warning = ensure_contrast_on_both(inp.ansi16[11], bg, bg_elevated, 4.5, dark);
    let error = ensure_contrast_on_both(inp.error_raw, bg, bg_elevated, 4.5, dark);

    let syntax_comment = fg_dim;
    let syntax_keyword = ensure_contrast_on_both(accent, bg, bg_elevated, 4.5, dark);
    let syntax_function = tertiary;
    let syntax_type = secondary;
    let syntax_string = success;
    let syntax_number = warning;
    let syntax_variable = fg;
    let syntax_operator = ensure_contrast_on_both(inp.ansi16[14], bg, bg_elevated, 4.5, dark);
    let syntax_punctuation = fg_muted;

    let (bg_mix, line_mix, hl_mix) = if dark {
        (0.14, 0.20, 0.22)
    } else {
        (0.10, 0.15, 0.18)
    };
    let diff_added_bg = bg.blend(success, bg_mix);
    let diff_removed_bg = bg.blend(error, bg_mix);
    let diff_added_line_bg = bg.blend(success, line_mix);
    let diff_removed_line_bg = bg.blend(error, line_mix);

    let diff_added = ensure_contrast_on_both(success, bg, diff_added_bg, 4.5, dark);
    let diff_removed = ensure_contrast_on_both(error, bg, diff_removed_bg, 4.5, dark);
    let diff_highlight_added = ensure_min_contrast(
        if dark {
            diff_added.mix_white(hl_mix)
        } else {
            diff_added.mix_black(hl_mix)
        },
        diff_added_bg,
        4.5,
        dark,
    );
    let diff_highlight_removed = ensure_min_contrast(
        if dark {
            diff_removed.mix_white(hl_mix)
        } else {
            diff_removed.mix_black(hl_mix)
        },
        diff_removed_bg,
        4.5,
        dark,
    );

    OpencodePalette {
        dark,
        bg,
        bg_elevated,
        bg_element,
        border: inp.border,
        border_active: accent,
        border_subtle: bg.blend(inp.border, 0.65),
        fg,
        fg_muted,
        fg_dim,
        accent,
        accent_fg,
        secondary,
        tertiary,
        success,
        warning,
        error,
        syntax_comment,
        syntax_keyword,
        syntax_function,
        syntax_variable,
        syntax_string,
        syntax_number,
        syntax_type,
        syntax_operator,
        syntax_punctuation,
        diff_added,
        diff_removed,
        diff_highlight_added,
        diff_highlight_removed,
        diff_added_bg,
        diff_removed_bg,
        diff_added_line_bg,
        diff_removed_line_bg,
    }
}

/// Synthesizes dark + light OpenCode palettes from one of the 9 fixed Ringo accents.
pub fn build_fixed_bundle(
    native: &str,
    light_accent_hex: &str,
    dark_accent_hex: &str,
) -> OpencodeThemeBundle {
    let fallback = Rgb::from_hex(FALLBACK_ACCENT_HEX).unwrap();
    let dark_accent_raw = Rgb::from_hex(dark_accent_hex).unwrap_or(fallback);
    let light_accent_raw = Rgb::from_hex(light_accent_hex).unwrap_or(fallback);

    let dark_bg = Rgb { r: 0x16, g: 0x17, b: 0x1c }.blend(dark_accent_raw, 0.08);
    let dark_elevated = dark_bg.mix_white(0.05);
    let dark_element = dark_bg.mix_white(0.10);
    let dark_border = dark_bg.mix_white(0.15);
    let dark_fg_raw = Rgb { r: 0xf4, g: 0xf5, b: 0xf8 }.blend(dark_accent_raw.mix_white(0.85), 0.15);
    let dark_ansi = build_ansi16(dark_bg, dark_fg_raw, dark_accent_raw, true, None, None, None);
    let dark = synthesize_palette(PaletteInputs {
        dark: true,
        bg: dark_bg,
        bg_elevated: dark_elevated,
        bg_element: dark_element,
        border: dark_border,
        fg_raw: dark_fg_raw,
        fg_muted_raw: dark_bg.blend(dark_fg_raw, 0.68),
        fg_dim_raw: dark_bg.blend(dark_fg_raw, 0.44),
        accent_raw: dark_accent_raw,
        on_primary_raw: None,
        secondary_raw: Rgb { r: 0xc8, g: 0x8d, b: 0xf2 }.blend(dark_accent_raw, 0.15),
        tertiary_raw: Rgb { r: 0x5c, g: 0xd4, b: 0xff }.blend(dark_accent_raw, 0.12),
        error_raw: Rgb { r: 0xf1, g: 0x6b, b: 0x7a },
        ansi16: dark_ansi,
        min_fg_contrast: 12.0,
    });

    let light_bg = Rgb { r: 0xfb, g: 0xfb, b: 0xfd }.blend(light_accent_raw.mix_white(0.70), 0.12);
    let light_elevated = light_bg.mix_black(0.045);
    let light_element = light_bg.mix_black(0.08);
    let light_border = light_bg.mix_black(0.16);
    let light_fg_raw = Rgb { r: 0x1a, g: 0x1b, b: 0x20 }.blend(dark_accent_raw.mix_black(0.70), 0.12);
    let light_ansi = build_ansi16(light_bg, light_fg_raw, light_accent_raw, false, None, None, None);
    let light = synthesize_palette(PaletteInputs {
        dark: false,
        bg: light_bg,
        bg_elevated: light_elevated,
        bg_element: light_element,
        border: light_border,
        fg_raw: light_fg_raw,
        fg_muted_raw: light_bg.blend(light_fg_raw, 0.72),
        fg_dim_raw: light_bg.blend(light_fg_raw, 0.48),
        accent_raw: light_accent_raw,
        on_primary_raw: None,
        secondary_raw: Rgb { r: 0x7d, g: 0x38, b: 0x99 }.blend(light_accent_raw, 0.15),
        tertiary_raw: Rgb { r: 0x0b, g: 0x6d, b: 0x88 }.blend(light_accent_raw, 0.12),
        error_raw: Rgb { r: 0xc0, g: 0x1c, b: 0x28 },
        ansi16: light_ansi,
        min_fg_contrast: 12.0,
    });

    OpencodeThemeBundle {
        label: format!("Ringo Accent ({native})"),
        light,
        dark,
    }
}

fn ensure_light_surface(raw: Rgb, accent: Rgb) -> (Rgb, bool) {
    if raw.luminance() >= 0.65 {
        return (raw, false);
    }
    if raw.luminance() < 0.45 {
        let synth = Rgb { r: 0xf8, g: 0xf9, b: 0xfc }.blend(accent.mix_white(0.75), 0.10);
        return (synth, true);
    }
    for step in 1..=20 {
        let candidate = raw.mix_white((step as f64) * 0.05);
        if candidate.luminance() >= 0.65 {
            return (candidate, false);
        }
    }
    (Rgb { r: 0xf8, g: 0xf9, b: 0xfc }, true)
}

/// Synthesizes dark + light OpenCode palettes from a Matugen or manual extraction.
pub fn build_dynamic_bundle(extraction: &MatugenExtraction, label: &str) -> OpencodeThemeBundle {
    let fallback = Rgb::from_hex(FALLBACK_ACCENT_HEX).unwrap();

    // ---- Dark variant -------------------------------------------------------
    let dark_accent_raw = Rgb::from_hex(&extraction.dark.primary).unwrap_or(fallback);
    let raw_dark_bg =
        Rgb::from_hex(&extraction.dark.surface).unwrap_or(Rgb { r: 0x16, g: 0x17, b: 0x1c });
    let dark_bg = if raw_dark_bg.luminance() > 0.08 {
        match Rgb::from_hex(&extraction.dark.surface_container_lowest) {
            Some(low) if low.luminance() <= 0.08 => low,
            _ => {
                let mut darkened = raw_dark_bg.mix_black(0.70);
                if darkened.luminance() > 0.08 {
                    darkened = Rgb { r: 0x16, g: 0x17, b: 0x1c }.blend(dark_accent_raw, 0.08);
                }
                darkened
            }
        }
    } else {
        raw_dark_bg
    };
    let dark_elevated_raw = Rgb::from_hex(&extraction.dark.surface_container_low)
        .filter(|c| c.luminance() <= 0.14)
        .unwrap_or_else(|| dark_bg.mix_white(0.05));
    let dark_elevated = if dark_elevated_raw == dark_bg {
        dark_bg.mix_white(0.05)
    } else {
        dark_elevated_raw
    };
    let dark_element = Rgb::from_hex(&extraction.dark.surface_container_high)
        .filter(|c| c.luminance() <= 0.18 && *c != dark_elevated)
        .unwrap_or_else(|| dark_bg.mix_white(0.10));
    let dark_border = Rgb::from_hex(&extraction.dark.outline_variant)
        .filter(|c| c.luminance() <= 0.28)
        .unwrap_or_else(|| dark_bg.mix_white(0.15));
    let dark_fg_raw =
        Rgb::from_hex(&extraction.dark.on_surface).unwrap_or(Rgb { r: 0xf4, g: 0xf5, b: 0xf8 });
    let dark_fg_muted_raw = Rgb::from_hex(&extraction.dark.on_surface_variant)
        .unwrap_or_else(|| dark_bg.blend(dark_fg_raw, 0.68));
    let dark_fg_dim_raw = Rgb::from_hex(&extraction.dark.outline)
        .unwrap_or_else(|| dark_bg.blend(dark_fg_raw, 0.44));
    let dark_ansi = build_ansi16(
        dark_bg,
        dark_fg_raw,
        dark_accent_raw,
        true,
        Rgb::from_hex(&extraction.dark.surface_container_high).filter(|c| c.luminance() <= 0.20),
        Rgb::from_hex(&extraction.dark.outline),
        Rgb::from_hex(&extraction.dark.on_surface_variant),
    );
    let dark = synthesize_palette(PaletteInputs {
        dark: true,
        bg: dark_bg,
        bg_elevated: dark_elevated,
        bg_element: dark_element,
        border: dark_border,
        fg_raw: dark_fg_raw,
        fg_muted_raw: dark_fg_muted_raw,
        fg_dim_raw: dark_fg_dim_raw,
        accent_raw: dark_accent_raw,
        on_primary_raw: Rgb::from_hex(&extraction.dark.on_primary),
        secondary_raw: Rgb::from_hex(&extraction.dark.secondary)
            .unwrap_or_else(|| dark_accent_raw.mix_white(0.25)),
        tertiary_raw: Rgb::from_hex(&extraction.dark.tertiary)
            .unwrap_or(Rgb { r: 0x5c, g: 0xd4, b: 0xff }),
        error_raw: Rgb::from_hex(&extraction.dark.error)
            .unwrap_or(Rgb { r: 0xf1, g: 0x6b, b: 0x7a }),
        ansi16: dark_ansi,
        min_fg_contrast: 10.0,
    });

    // ---- Light variant ------------------------------------------------------
    let light_accent_raw = Rgb::from_hex(&extraction.light.primary).unwrap_or(fallback);
    let raw_light_bg =
        Rgb::from_hex(&extraction.light.surface).unwrap_or(Rgb { r: 0xfb, g: 0xfb, b: 0xfd });
    let (light_bg, synthesized_light) = ensure_light_surface(raw_light_bg, light_accent_raw);

    let (
        light_elevated,
        light_element,
        light_border,
        light_fg_raw,
        light_fg_muted_raw,
        light_fg_dim_raw,
        light_on_primary_raw,
        light_ansi,
    ) = if synthesized_light {
        let elev = light_bg.mix_black(0.045);
        let elem = light_bg.mix_black(0.08);
        let bord = light_bg.mix_black(0.16);
        let fg_r =
            Rgb { r: 0x1a, g: 0x1b, b: 0x20 }.blend(light_accent_raw.mix_black(0.70), 0.12);
        let muted_r = light_bg.blend(fg_r, 0.72);
        let dim_r = light_bg.blend(fg_r, 0.48);
        let ansi = build_ansi16(light_bg, fg_r, light_accent_raw, false, None, None, None);
        (elev, elem, bord, fg_r, muted_r, dim_r, None, ansi)
    } else {
        let elev_raw = Rgb::from_hex(&extraction.light.surface_container_low)
            .filter(|c| c.luminance() >= 0.55)
            .unwrap_or_else(|| light_bg.mix_black(0.045));
        let elev = if elev_raw == light_bg {
            light_bg.mix_black(0.045)
        } else {
            elev_raw
        };
        let elem = Rgb::from_hex(&extraction.light.surface_container_high)
            .filter(|c| c.luminance() >= 0.45 && *c != elev)
            .unwrap_or_else(|| light_bg.mix_black(0.08));
        let bord = Rgb::from_hex(&extraction.light.outline_variant)
            .filter(|c| c.luminance() >= 0.25)
            .unwrap_or_else(|| light_bg.mix_black(0.16));
        let fg_r = Rgb::from_hex(&extraction.light.on_surface)
            .filter(|c| c.luminance() < 0.35)
            .unwrap_or(Rgb { r: 0x1a, g: 0x1b, b: 0x20 });
        let muted_r = Rgb::from_hex(&extraction.light.on_surface_variant)
            .filter(|c| c.luminance() < 0.45)
            .unwrap_or_else(|| light_bg.blend(fg_r, 0.72));
        let dim_r = Rgb::from_hex(&extraction.light.outline)
            .filter(|c| c.luminance() < 0.55)
            .unwrap_or_else(|| light_bg.blend(fg_r, 0.48));
        let on_p = Rgb::from_hex(&extraction.light.on_primary);
        let ansi = build_ansi16(
            light_bg,
            fg_r,
            light_accent_raw,
            false,
            Some(fg_r),
            Rgb::from_hex(&extraction.light.outline),
            Rgb::from_hex(&extraction.light.surface_container_high),
        );
        (elev, elem, bord, fg_r, muted_r, dim_r, on_p, ansi)
    };

    let light = synthesize_palette(PaletteInputs {
        dark: false,
        bg: light_bg,
        bg_elevated: light_elevated,
        bg_element: light_element,
        border: light_border,
        fg_raw: light_fg_raw,
        fg_muted_raw: light_fg_muted_raw,
        fg_dim_raw: light_fg_dim_raw,
        accent_raw: light_accent_raw,
        on_primary_raw: light_on_primary_raw,
        secondary_raw: Rgb::from_hex(&extraction.light.secondary)
            .unwrap_or(Rgb { r: 0x7d, g: 0x38, b: 0x99 }),
        tertiary_raw: Rgb::from_hex(&extraction.light.tertiary)
            .unwrap_or(Rgb { r: 0x0b, g: 0x6d, b: 0x88 }),
        error_raw: Rgb::from_hex(&extraction.light.error)
            .unwrap_or(Rgb { r: 0xc0, g: 0x1c, b: 0x28 }),
        ansi16: light_ansi,
        min_fg_contrast: 10.0,
    });

    OpencodeThemeBundle {
        label: format!("Ringo {label}"),
        light,
        dark,
    }
}

fn render_desktop_variant(p: &OpencodePalette) -> Value {
    let syntax_primitive = ensure_min_contrast(p.accent, p.bg, 4.5, p.dark);
    serde_json::json!({
        "palette": {
            "neutral": p.bg.hex(),
            "ink": p.fg.hex(),
            "primary": p.accent.hex(),
            "accent": p.secondary.hex(),
            "interactive": p.accent.hex(),
            "success": p.success.hex(),
            "warning": p.warning.hex(),
            "error": p.error.hex(),
            "info": p.tertiary.hex(),
            "diffAdd": p.diff_added.hex(),
            "diffDelete": p.diff_removed.hex(),
        },
        "overrides": {
            "syntax-comment": p.syntax_comment.hex(),
            "syntax-keyword": p.syntax_keyword.hex(),
            "syntax-primitive": syntax_primitive.hex(),
            "syntax-property": p.tertiary.hex(),
            "syntax-constant": p.syntax_number.hex(),
            "syntax-string": p.syntax_string.hex(),
            "syntax-type": p.syntax_type.hex(),
            "syntax-info": p.tertiary.hex(),
        },
    })
}

/// Renders the unified OpenCode Desktop + CLI/TUI theme document (`ringo.json`).
/// Deliberately omits `$schema` so neither Desktop nor TUI schema validators warn.
pub fn render_theme_json(bundle: &OpencodeThemeBundle) -> Value {
    let d = &bundle.dark;
    let l = &bundle.light;
    let pair = |dc: Rgb, lc: Rgb| -> Value {
        serde_json::json!({
            "dark": dc.hex(),
            "light": lc.hex(),
        })
    };

    let mut tui_theme = Map::new();
    let entries: [(&str, Rgb, Rgb); 52] = [
        ("primary", d.accent, l.accent),
        ("secondary", d.secondary, l.secondary),
        ("accent", d.tertiary, l.tertiary),
        ("error", d.error, l.error),
        ("warning", d.warning, l.warning),
        ("success", d.success, l.success),
        ("info", d.tertiary, l.tertiary),
        ("text", d.fg, l.fg),
        ("textMuted", d.fg_muted, l.fg_muted),
        ("selectedListItemText", d.accent_fg, l.accent_fg),
        ("background", d.bg, l.bg),
        ("backgroundPanel", d.bg_elevated, l.bg_elevated),
        ("backgroundElement", d.bg_element, l.bg_element),
        ("backgroundMenu", d.bg_elevated, l.bg_elevated),
        ("border", d.border, l.border),
        ("borderActive", d.border_active, l.border_active),
        ("borderSubtle", d.border_subtle, l.border_subtle),
        ("diffAdded", d.diff_added, l.diff_added),
        ("diffRemoved", d.diff_removed, l.diff_removed),
        ("diffContext", d.fg_muted, l.fg_muted),
        ("diffHunkHeader", d.tertiary, l.tertiary),
        ("diffHighlightAdded", d.diff_highlight_added, l.diff_highlight_added),
        ("diffHighlightRemoved", d.diff_highlight_removed, l.diff_highlight_removed),
        ("diffAddedBg", d.diff_added_bg, l.diff_added_bg),
        ("diffRemovedBg", d.diff_removed_bg, l.diff_removed_bg),
        ("diffContextBg", d.bg_elevated, l.bg_elevated),
        ("diffLineNumber", d.fg_dim, l.fg_dim),
        ("diffAddedLineNumberBg", d.diff_added_line_bg, l.diff_added_line_bg),
        ("diffRemovedLineNumberBg", d.diff_removed_line_bg, l.diff_removed_line_bg),
        ("markdownText", d.fg, l.fg),
        ("markdownHeading", d.secondary, l.secondary),
        ("markdownLink", d.syntax_keyword, l.syntax_keyword),
        ("markdownLinkText", d.tertiary, l.tertiary),
        ("markdownCode", d.syntax_string, l.syntax_string),
        ("markdownBlockQuote", d.warning, l.warning),
        ("markdownEmph", d.warning, l.warning),
        ("markdownStrong", d.syntax_keyword, l.syntax_keyword),
        ("markdownHorizontalRule", d.border, l.border),
        ("markdownListItem", d.syntax_keyword, l.syntax_keyword),
        ("markdownListEnumeration", d.tertiary, l.tertiary),
        ("markdownImage", d.syntax_keyword, l.syntax_keyword),
        ("markdownImageText", d.tertiary, l.tertiary),
        ("markdownCodeBlock", d.fg, l.fg),
        ("syntaxComment", d.syntax_comment, l.syntax_comment),
        ("syntaxKeyword", d.syntax_keyword, l.syntax_keyword),
        ("syntaxFunction", d.syntax_function, l.syntax_function),
        ("syntaxVariable", d.syntax_variable, l.syntax_variable),
        ("syntaxString", d.syntax_string, l.syntax_string),
        ("syntaxNumber", d.syntax_number, l.syntax_number),
        ("syntaxType", d.syntax_type, l.syntax_type),
        ("syntaxOperator", d.syntax_operator, l.syntax_operator),
        ("syntaxPunctuation", d.syntax_punctuation, l.syntax_punctuation),
    ];
    for (key, dc, lc) in entries {
        tui_theme.insert(key.to_string(), pair(dc, lc));
    }

    serde_json::json!({
        "id": RINGO_THEME_ID,
        "name": RINGO_THEME_NAME,
        "light": render_desktop_variant(l),
        "dark": render_desktop_variant(d),
        "defs": {},
        "theme": Value::Object(tui_theme),
    })
}

fn is_symlink_path(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn is_managed_or_unset_theme(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty() || MANAGED_OR_DEFAULT_THEMES.contains(&s.as_str()),
        _ => false,
    }
}

fn sync_cli_json_at(cfg_home: &Path, cli_path: &Path, mode: &str, result: &mut ApplyResult) {
    let existing_raw = match fs::read_to_string(cli_path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            log_msg(&format!("opencode {}: {e}", cli_path.display()));
            result.problems += 1;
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
                        "opencode {}: top-level JSON is not an object, preserving file",
                        cli_path.display()
                    ));
                    return;
                }
                Err(e) => {
                    log_msg(&format!(
                        "opencode {}: invalid JSONC ({e}), preserving file",
                        cli_path.display()
                    ));
                    return;
                }
            }
        }
    };

    let mut modified = false;
    let schema_missing = match root_obj.get("$schema") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    };
    if schema_missing {
        root_obj.insert(
            "$schema".to_string(),
            Value::String(CLI_SCHEMA_URL.to_string()),
        );
        modified = true;
    }

    let orig_theme = root_obj.get("theme").cloned();
    let mut theme_obj = match orig_theme.as_ref() {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => {
            log_msg(&format!(
                "opencode {}: \"theme\" is not an object, preserving file",
                cli_path.display()
            ));
            return;
        }
    };

    if is_managed_or_unset_theme(theme_obj.get("name")) {
        theme_obj.insert(
            "name".to_string(),
            Value::String(RINGO_THEME_ID.to_string()),
        );
    }

    if theme_obj.get("name").and_then(Value::as_str) == Some(RINGO_THEME_ID) {
        let normalized_mode = if mode == "light" { "light" } else { "dark" };
        theme_obj.insert(
            "mode".to_string(),
            Value::String(normalized_mode.to_string()),
        );
    }

    let next_theme = Value::Object(theme_obj);
    if orig_theme.as_ref() != Some(&next_theme) {
        root_obj.insert("theme".to_string(), next_theme);
        modified = true;
    }

    if !modified && existing_raw.is_some() {
        return;
    }

    let mut rendered = match serde_json::to_string_pretty(&Value::Object(root_obj)) {
        Ok(s) => s,
        Err(e) => {
            log_msg(&format!("opencode cli.json serialize: {e}"));
            result.problems += 1;
            return;
        }
    };
    rendered.push('\n');

    if existing_raw.as_deref() == Some(rendered.as_str()) {
        return;
    }

    match atomic_text(cli_path, &rendered, cfg_home) {
        Ok(true) => {
            result.changed.push(cli_path.to_path_buf());
            result.kinds.insert("opencode");
            result.host_opencode_changed = true;
        }
        Ok(false) => {}
        Err(e) => {
            log_msg(&format!("opencode {}: {e}", cli_path.display()));
            result.problems += 1;
        }
    }
}

pub fn sync_opencode_theme_at(
    cfg_home: &Path,
    mode: &str,
    bundle: &OpencodeThemeBundle,
    result: &mut ApplyResult,
) {
    let opencode_dir = cfg_home.join("opencode");
    let themes_dir = opencode_dir.join("themes");
    let theme_path = themes_dir.join("ringo.json");
    let cli_path = opencode_dir.join("cli.json");

    for p in [&opencode_dir, &themes_dir, &theme_path, &cli_path] {
        if is_symlink_path(p) {
            return;
        }
    }

    let theme_val = render_theme_json(bundle);
    let mut theme_str = match serde_json::to_string_pretty(&theme_val) {
        Ok(s) => s,
        Err(e) => {
            log_msg(&format!("opencode theme serialize: {e}"));
            result.problems += 1;
            return;
        }
    };
    theme_str.push('\n');

    match atomic_text(&theme_path, &theme_str, cfg_home) {
        Ok(true) => {
            result.changed.push(theme_path);
            result.kinds.insert("opencode");
            result.host_opencode_changed = true;
        }
        Ok(false) => {}
        Err(e) => {
            log_msg(&format!("opencode {}: {e}", theme_path.display()));
            result.problems += 1;
        }
    }

    sync_cli_json_at(cfg_home, &cli_path, mode, result);
}

pub fn sync_opencode_theme(mode: &str, bundle: &OpencodeThemeBundle, result: &mut ApplyResult) {
    let cfg_home = host_config_home();
    sync_opencode_theme_at(&cfg_home, mode, bundle, result);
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
    sync_opencode_theme(mode, &bundle, result);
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
    sync_opencode_theme(mode, &bundle, result);
}

fn is_opencode_tui_exe(exe_path: &Path) -> bool {
    exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|base| base == "opencode" || base == ".opencode-wrapped")
}

fn is_opencode_tui_cmdline(cmdline_bytes: &[u8]) -> bool {
    let mut parts = cmdline_bytes.split(|&b| b == 0);
    // Skip argv[0]
    let Some(_) = parts.next() else {
        return false;
    };
    let mut expect_value = false;
    let mut first_positional: Option<&str> = None;
    for raw in parts {
        if raw.is_empty() {
            continue;
        }
        let Ok(arg) = std::str::from_utf8(raw) else {
            continue;
        };
        if expect_value {
            expect_value = false;
            continue;
        }
        if arg == "--" {
            continue;
        }
        if arg.starts_with('-') {
            if !arg.contains('=') && CLI_VALUE_FLAGS.contains(&arg) {
                expect_value = true;
            }
            continue;
        }
        first_positional = Some(arg);
        break;
    }
    match first_positional {
        Some(sub) => !NON_TUI_SUBCOMMANDS.contains(&sub),
        None => true,
    }
}

fn status_catches_sigusr2(status_text: &str) -> bool {
    let bit = (libc::SIGUSR2 - 1) as u32;
    if bit >= 64 {
        return false;
    }
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("SigCgt:") {
            if let Ok(mask) = u64::from_str_radix(rest.trim(), 16) {
                return (mask & (1u64 << bit)) != 0;
            }
        }
    }
    false
}

fn is_opencode_tui_process(proc_dir: &Path) -> bool {
    let Ok(exe) = fs::read_link(proc_dir.join("exe")) else {
        return false;
    };
    if !is_opencode_tui_exe(&exe) {
        return false;
    }
    let Ok(cmdline) = fs::read(proc_dir.join("cmdline")) else {
        return false;
    };
    if !is_opencode_tui_cmdline(&cmdline) {
        return false;
    }
    let Ok(status) = fs::read_to_string(proc_dir.join("status")) else {
        return false;
    };
    status_catches_sigusr2(&status)
}

/// Safely sends `SIGUSR2` (OpenCode TUI's live theme reload signal) only to
/// interactive OpenCode CLI/TUI processes owned by the current user that have
/// explicitly installed a `SIGUSR2` handler.
pub fn reload_running_opencode() {
    let self_pid = std::process::id();
    let uid = unsafe { libc::getuid() };
    let Ok(entries) = fs::read_dir(Path::new("/proc")) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(pid_str) = file_name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == self_pid || pid > (i32::MAX as u32) {
            continue;
        }
        let proc_dir = entry.path();
        let Ok(meta) = fs::metadata(&proc_dir) else {
            continue;
        };
        if meta.uid() != uid {
            continue;
        }
        if is_opencode_tui_process(&proc_dir) {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGUSR2);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accent_io::ACCENT_NAMES;
    use crate::matugen::MatugenModeTokens;
    use std::collections::{BTreeMap, BTreeSet};

    const REQUIRED_V1_KEYS: [&str; 49] = [
        "primary",
        "secondary",
        "accent",
        "error",
        "warning",
        "success",
        "info",
        "text",
        "textMuted",
        "background",
        "backgroundPanel",
        "backgroundElement",
        "border",
        "borderActive",
        "diffAdded",
        "diffRemoved",
        "diffContext",
        "diffHunkHeader",
        "diffHighlightAdded",
        "diffHighlightRemoved",
        "diffAddedBg",
        "diffRemovedBg",
        "diffContextBg",
        "diffLineNumber",
        "diffAddedLineNumberBg",
        "diffRemovedLineNumberBg",
        "markdownText",
        "markdownHeading",
        "markdownLink",
        "markdownLinkText",
        "markdownCode",
        "markdownBlockQuote",
        "markdownEmph",
        "markdownStrong",
        "markdownHorizontalRule",
        "markdownListItem",
        "markdownListEnumeration",
        "markdownImage",
        "markdownImageText",
        "markdownCodeBlock",
        "syntaxComment",
        "syntaxKeyword",
        "syntaxFunction",
        "syntaxVariable",
        "syntaxString",
        "syntaxNumber",
        "syntaxType",
        "syntaxOperator",
        "syntaxPunctuation",
    ];

    fn assert_opencode_contrast(p: &OpencodePalette, min_fg: f64, label: &str) {
        if p.dark {
            assert!(
                p.bg.luminance() <= 0.08,
                "{label}: dark bg lum {:.4} > 0.08",
                p.bg.luminance()
            );
        } else {
            assert!(
                p.bg.luminance() >= 0.65,
                "{label}: light bg lum {:.4} < 0.65",
                p.bg.luminance()
            );
        }
        assert!(
            p.fg.contrast_ratio(p.bg) >= min_fg,
            "{label}: fg/bg contrast {:.2} < {min_fg:.2}",
            p.fg.contrast_ratio(p.bg)
        );
        assert!(
            p.accent_fg.contrast_ratio(p.accent) >= 4.5,
            "{label}: accent_fg/accent contrast {:.2} < 4.5",
            p.accent_fg.contrast_ratio(p.accent)
        );
        assert!(
            p.fg_muted.contrast_ratio(p.bg_elevated) >= 4.5,
            "{label}: fg_muted/bg_elevated contrast {:.2} < 4.5",
            p.fg_muted.contrast_ratio(p.bg_elevated)
        );
        assert!(
            p.syntax_comment.contrast_ratio(p.bg) >= 3.2,
            "{label}: syntax_comment contrast {:.2} < 3.2",
            p.syntax_comment.contrast_ratio(p.bg)
        );
        for (name, c) in [
            ("syntax_keyword", p.syntax_keyword),
            ("syntax_function", p.syntax_function),
            ("syntax_variable", p.syntax_variable),
            ("syntax_string", p.syntax_string),
            ("syntax_number", p.syntax_number),
            ("syntax_type", p.syntax_type),
            ("syntax_operator", p.syntax_operator),
            ("syntax_punctuation", p.syntax_punctuation),
        ] {
            let r_bg = c.contrast_ratio(p.bg);
            let r_el = c.contrast_ratio(p.bg_elevated);
            assert!(r_bg >= 4.5, "{label}: {name}/bg contrast {r_bg:.2} < 4.5");
            assert!(r_el >= 4.5, "{label}: {name}/elev contrast {r_el:.2} < 4.5");
        }
        assert!(p.diff_added.contrast_ratio(p.diff_added_bg) >= 4.5);
        assert!(p.diff_removed.contrast_ratio(p.diff_removed_bg) >= 4.5);
    }

    fn assert_valid_dual_json(doc: &Value) {
        let obj = doc.as_object().unwrap();
        assert!(!obj.contains_key("$schema"));
        assert_eq!(obj["id"], "ringo");
        assert_eq!(obj["name"], "Ringo");

        for mode in ["light", "dark"] {
            let pal = obj[mode]["palette"].as_object().unwrap();
            for req in [
                "neutral",
                "ink",
                "primary",
                "accent",
                "interactive",
                "success",
                "warning",
                "error",
                "info",
                "diffAdd",
                "diffDelete",
            ] {
                let s = pal[req].as_str().unwrap();
                assert!(Rgb::from_hex(s).is_some(), "{mode}.palette.{req}={s}");
            }
            assert_eq!(pal["interactive"], pal["primary"]);
            assert!(obj[mode]["overrides"].as_object().unwrap().len() >= 8);
        }

        let theme = obj["theme"].as_object().unwrap();
        assert_eq!(theme.len(), 52);
        for k in REQUIRED_V1_KEYS {
            assert!(theme.contains_key(k), "missing V1 key {k}");
        }
        for k in ["selectedListItemText", "borderSubtle", "backgroundMenu"] {
            assert!(theme.contains_key(k), "missing optional V1 key {k}");
        }
        for (k, v) in theme {
            let d = v["dark"].as_str().unwrap();
            let l = v["light"].as_str().unwrap();
            assert_eq!(d.len(), 7, "{k}.dark={d}");
            assert_eq!(l.len(), 7, "{k}.light={l}");
            assert!(Rgb::from_hex(d).is_some());
            assert!(Rgb::from_hex(l).is_some());
        }
    }

    #[test]
    fn fixed_accents_produce_distinct_accessible_opencode_themes() {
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
            assert_opencode_contrast(&b.dark, 12.0, &format!("{native}/dark"));
            assert_opencode_contrast(&b.light, 12.0, &format!("{native}/light"));
            assert_valid_dual_json(&render_theme_json(&b));
        }
    }

    #[test]
    fn dynamic_bundles_handle_multicolor_and_dark_light_manual_surfaces() {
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
        // Dark-only manual theme supplying bright surface in dark and dark surface in light
        let dark_only_manual = MatugenExtraction {
            source_color: "#7aa2f7".into(),
            light: make_tokens("#7aa2f7", "#1a1b26", "#c0caf5", "#12131a", "#24283b", "#565f89", "#a9b1d6"),
            dark: make_tokens("#7aa2f7", "#d0d5e0", "#c0caf5", "#12131a", "#24283b", "#565f89", "#a9b1d6"),
            base16_light: BTreeMap::new(),
            base16_dark: BTreeMap::new(),
        };

        let mc = build_dynamic_bundle(&matugen_ex, "Multicolor");
        let mn = build_dynamic_bundle(&dark_only_manual, "Manual");
        assert_opencode_contrast(&mc.dark, 10.0, "multicolor/dark");
        assert_opencode_contrast(&mc.light, 10.0, "multicolor/light");
        assert_opencode_contrast(&mn.dark, 10.0, "manual/dark");
        assert_opencode_contrast(&mn.light, 10.0, "manual/light");
        assert_valid_dual_json(&render_theme_json(&mc));
        assert_valid_dual_json(&render_theme_json(&mn));
    }

    #[test]
    fn sync_writes_theme_and_cli_json_preserves_custom_theme_and_rejects_symlinks() {
        let td = tempfile::tempdir().unwrap();
        let cfg_home = td.path().join("config");
        fs::create_dir_all(&cfg_home).unwrap();
        let bundle = build_fixed_bundle("teal", "#5fb0be", "#2190a4");

        // 1. Fresh install creates themes/ringo.json and cli.json
        let mut r1 = ApplyResult::default();
        sync_opencode_theme_at(&cfg_home, "dark", &bundle, &mut r1);
        assert_eq!(r1.problems, 0);
        assert!(r1.host_opencode_changed);
        assert!(r1.kinds.contains("opencode"));
        assert_eq!(r1.changed.len(), 2);

        let cli_path = cfg_home.join("opencode/cli.json");
        let theme_path = cfg_home.join("opencode/themes/ringo.json");
        let cli1: Value = serde_json::from_str(&fs::read_to_string(&cli_path).unwrap()).unwrap();
        assert_eq!(cli1["$schema"], CLI_SCHEMA_URL);
        assert_eq!(cli1["theme"]["name"], "ringo");
        assert_eq!(cli1["theme"]["mode"], "dark");
        let theme1: Value = serde_json::from_str(&fs::read_to_string(&theme_path).unwrap()).unwrap();
        assert_valid_dual_json(&theme1);

        // 2. Repeat call is a strict no-op
        let mut r2 = ApplyResult::default();
        sync_opencode_theme_at(&cfg_home, "dark", &bundle, &mut r2);
        assert_eq!(r2.problems, 0);
        assert!(!r2.host_opencode_changed);
        assert!(r2.changed.is_empty());

        // 3. Switch to light updates cli.json mode while ringo.json remains valid
        let mut r3 = ApplyResult::default();
        sync_opencode_theme_at(&cfg_home, "light", &bundle, &mut r3);
        assert!(r3.host_opencode_changed);
        assert_eq!(r3.changed.len(), 1);
        let cli3: Value = serde_json::from_str(&fs::read_to_string(&cli_path).unwrap()).unwrap();
        assert_eq!(cli3["theme"]["name"], "ringo");
        assert_eq!(cli3["theme"]["mode"], "light");

        // 4. Custom user theme & JSONC comments in cli.json are preserved untouched
        let custom_cli = "{\n  // user theme\n  \"$schema\": \"https://opencode.ai/v2/cli.json\",\n  \"theme\": { \"name\": \"tokyonight\", \"mode\": \"dark\" },\n  \"keybinds\": { \"leader\": \"ctrl+a\" },\n}\n";
        fs::write(&cli_path, custom_cli).unwrap();
        let mut r4 = ApplyResult::default();
        sync_opencode_theme_at(&cfg_home, "light", &bundle, &mut r4);
        assert_eq!(r4.problems, 0);
        assert!(!r4.host_opencode_changed);
        assert_eq!(fs::read_to_string(&cli_path).unwrap(), custom_cli);

        // 5. Symlink refusal
        let target_escape = td.path().join("outside.json");
        fs::write(&target_escape, "{}").unwrap();
        let sym_cfg = td.path().join("sym_cfg");
        fs::create_dir_all(sym_cfg.join("opencode/themes")).unwrap();
        std::os::unix::fs::symlink(&target_escape, sym_cfg.join("opencode/cli.json")).unwrap();
        let mut r5 = ApplyResult::default();
        sync_opencode_theme_at(&sym_cfg, "dark", &bundle, &mut r5);
        assert!(r5.changed.is_empty());
        assert_eq!(fs::read_to_string(&target_escape).unwrap(), "{}");
    }

    #[test]
    fn process_filter_only_matches_tui_with_sigusr2_caught() {
        assert!(is_opencode_tui_exe(Path::new("/nix/store/x-opencode/bin/opencode")));
        assert!(is_opencode_tui_exe(Path::new("/nix/store/x-opencode/bin/.opencode-wrapped")));
        assert!(!is_opencode_tui_exe(Path::new("/nix/store/x-opencode-desktop/bin/opencode-desktop")));
        assert!(!is_opencode_tui_exe(Path::new("/home/u/.local/share/rune/opencode-cli")));

        assert!(is_opencode_tui_cmdline(b"opencode\0"));
        assert!(is_opencode_tui_cmdline(b"opencode\0--continue\0/etc/nixos\0"));
        assert!(is_opencode_tui_cmdline(b"opencode\0--session\0ses_123\0mini\0"));
        assert!(!is_opencode_tui_cmdline(b"opencode\0serve\0--service\0"));
        assert!(!is_opencode_tui_cmdline(b"opencode\0--log-level\0debug\0acp\0"));
        assert!(!is_opencode_tui_cmdline(b"opencode\0run\0hello\0"));

        let usr2_bit = 1u64 << ((libc::SIGUSR2 - 1) as u32);
        let status_caught = format!("Name:\topencode\nSigCgt:\t{:016x}\n", usr2_bit | 0x2);
        let status_uncaught = "Name:\topencode\nSigCgt:\t0000000000000002\n";
        assert!(status_catches_sigusr2(&status_caught));
        assert!(!status_catches_sigusr2(status_uncaught));
    }
}
