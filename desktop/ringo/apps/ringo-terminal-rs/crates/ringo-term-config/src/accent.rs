//! WCAG-contrast-checked Ringo Accent Color & Palette synthesizer.
//!
//! Reads `~/.local/state/ringo-appearance-apply/{accent.json,matugen-palette.json}`
//! via `ringo_common::state` and supports all 3 Ringo accent modes:
//! fixed 9 colors, Matugen multicolor wallpaper palettes, and manual/Neovim themes.

use std::path::Path;

use ringo_common::state as ringo_state;
use ringo_vt::Rgb;
use serde::Deserialize;

const FALLBACK_ACCENT_HEX: &str = "#3584e4";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalPalette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor_color: Rgb,
    pub cursor_text: Rgb,
    pub selection_background: Rgb,
    pub selection_foreground: Rgb,
    pub palette: [Rgb; 16],
    pub accent_bg: Rgb,
    pub accent_fg: Rgb,
    pub split_divider: Rgb,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccentPaletteBundle {
    pub label: String,
    pub mode: String,
    pub light_accent: Rgb,
    pub dark_accent: Rgb,
    pub light: TerminalPalette,
    pub dark: TerminalPalette,
}

impl AccentPaletteBundle {
    pub fn for_mode(&self, dark: bool) -> &TerminalPalette {
        if dark { &self.dark } else { &self.light }
    }
}

#[derive(Debug, Deserialize)]
struct AccentStateJson {
    #[serde(default)]
    native: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    light: Option<String>,
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FullMatugenModeTokens {
    #[serde(default)]
    primary: Option<String>,
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    surface_container_lowest: Option<String>,
    #[serde(default)]
    surface_container_high: Option<String>,
    #[serde(default)]
    on_surface: Option<String>,
    #[serde(default)]
    on_surface_variant: Option<String>,
    #[serde(default)]
    outline: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FullMatugenPaletteFile {
    #[serde(default)]
    active: bool,
    #[serde(default)]
    light: Option<FullMatugenModeTokens>,
    #[serde(default)]
    dark: Option<FullMatugenModeTokens>,
}

fn ensure_min_contrast(color: Rgb, bg: Rgb, min_ratio: f64, lighten: bool) -> Rgb {
    if color.contrast_ratio(bg) >= min_ratio {
        return color;
    }
    for step in 1..=20 {
        let t = (step as f64) * 0.05;
        let candidate = if lighten {
            color.mix_white(t)
        } else {
            color.mix_black(t)
        };
        if candidate.contrast_ratio(bg) >= min_ratio {
            return candidate;
        }
    }
    if lighten {
        Rgb::new(255, 255, 255)
    } else {
        Rgb::new(0, 0, 0)
    }
}

fn contrasting_accent_fg(accent: Rgb) -> Rgb {
    if accent.luminance() > 0.36 {
        Rgb::new(0x1c, 0x1c, 0x1e)
    } else {
        Rgb::new(0xff, 0xff, 0xff)
    }
}

pub fn fixed_accent_pair(native: &str) -> (&'static str, &'static str, &'static str) {
    match native.trim().to_ascii_lowercase().as_str() {
        "purple" => ("purple", "#b076c3", "#9141ac"),
        "pink" => ("pink", "#e18db6", "#d56199"),
        "red" => ("red", "#ed6877", "#e62d42"),
        "orange" => ("orange", "#f28947", "#ed5b00"),
        "yellow" => ("yellow", "#d7a947", "#c88800"),
        "green" => ("green", "#71b27d", "#3a944a"),
        "teal" => ("teal", "#5fb0be", "#2190a4"),
        "slate" => ("slate", "#97a6b3", "#6f8396"),
        _ => ("blue", "#6ea6ec", "#3584e4"),
    }
}

fn build_ansi16(
    bg: Rgb,
    fg: Rgb,
    accent: Rgb,
    dark: bool,
    black_override: Option<Rgb>,
    bright_black_override: Option<Rgb>,
    white_override: Option<Rgb>,
) -> [Rgb; 16] {
    let hex = |s: &str| Rgb::parse(s).unwrap();
    if dark {
        let base_normal = [
            hex("#c01c28"),
            hex("#2ec27e"),
            hex("#f5c211"),
            hex("#1e78e4"),
            hex("#9841bb"),
            hex("#0ab9dc"),
        ];
        let base_bright = [
            hex("#ed333b"),
            hex("#57e389"),
            hex("#f8e45c"),
            hex("#51a1ff"),
            hex("#c061cb"),
            hex("#4fd2fd"),
        ];

        let black = black_override.unwrap_or_else(|| bg.mix_white(0.08));
        let white = ensure_min_contrast(
            white_override.unwrap_or_else(|| fg.blend(bg, 0.18)),
            bg,
            7.0,
            true,
        );
        let bright_black = ensure_min_contrast(
            bright_black_override.unwrap_or_else(|| bg.blend(fg, 0.44)),
            bg,
            3.5,
            true,
        );

        let mut colours = [Rgb::new(0, 0, 0); 16];
        colours[0] = black;
        for (i, base) in base_normal.iter().enumerate() {
            colours[1 + i] = ensure_min_contrast(base.blend(accent, 0.10), bg, 4.5, true);
        }
        colours[7] = white;
        colours[8] = bright_black;
        for (i, base) in base_bright.iter().enumerate() {
            colours[9 + i] = ensure_min_contrast(base.blend(accent, 0.10), bg, 5.5, true);
        }
        colours[15] = fg;
        colours
    } else {
        let base_normal = [
            hex("#c01c28"),
            hex("#1b7f4c"),
            hex("#9a6700"),
            hex("#1a5fb4"),
            hex("#813d9c"),
            hex("#0b7a94"),
        ];
        let base_bright = [
            hex("#a51d2d"),
            hex("#26a269"),
            hex("#8a5a00"),
            hex("#1c71d8"),
            hex("#9141ac"),
            hex("#0e7490"),
        ];

        let black = black_override.unwrap_or(fg);
        let white = white_override.unwrap_or_else(|| bg.blend(fg, 0.14));
        let bright_black = ensure_min_contrast(
            bright_black_override.unwrap_or_else(|| bg.blend(fg, 0.48)),
            bg,
            3.5,
            false,
        );

        let mut colours = [Rgb::new(0, 0, 0); 16];
        colours[0] = black;
        for (i, base) in base_normal.iter().enumerate() {
            colours[1 + i] = ensure_min_contrast(base.blend(accent, 0.10), bg, 4.5, false);
        }
        colours[7] = white;
        colours[8] = bright_black;
        for (i, base) in base_bright.iter().enumerate() {
            colours[9 + i] = ensure_min_contrast(base.blend(accent, 0.10), bg, 4.5, false);
        }
        colours[15] = Rgb::new(0xff, 0xff, 0xff);
        colours
    }
}

/// Builds dark + light palettes from one of Ringo's 9 fixed accent colors.
pub fn build_fixed_bundle(
    native: &str,
    light_accent_hex: &str,
    dark_accent_hex: &str,
) -> AccentPaletteBundle {
    let fallback = Rgb::parse(FALLBACK_ACCENT_HEX).unwrap();
    let dark_accent = Rgb::parse(dark_accent_hex).unwrap_or(fallback);
    let light_accent = Rgb::parse(light_accent_hex).unwrap_or(fallback);
    let dark_on = contrasting_accent_fg(dark_accent);
    let light_on = contrasting_accent_fg(light_accent);

    let dark_bg = Rgb::new(0x16, 0x17, 0x1c).blend(dark_accent, 0.08);
    let dark_fg = ensure_min_contrast(
        Rgb::new(0xf4, 0xf5, 0xf8).blend(dark_accent.mix_white(0.85), 0.15),
        dark_bg,
        12.0,
        true,
    );
    let dark = TerminalPalette {
        foreground: dark_fg,
        background: dark_bg,
        cursor_color: dark_accent,
        cursor_text: dark_on,
        selection_background: dark_accent,
        selection_foreground: dark_on,
        palette: build_ansi16(dark_bg, dark_fg, dark_accent, true, None, None, None),
        accent_bg: dark_accent,
        accent_fg: dark_on,
        split_divider: dark_bg.mix_white(0.14).blend(dark_accent, 0.18),
    };

    let light_bg = Rgb::new(0xfb, 0xfb, 0xfd).blend(light_accent.mix_white(0.70), 0.12);
    let light_fg = ensure_min_contrast(
        Rgb::new(0x1a, 0x1b, 0x20).blend(dark_accent.mix_black(0.70), 0.12),
        light_bg,
        12.0,
        false,
    );
    let light = TerminalPalette {
        foreground: light_fg,
        background: light_bg,
        cursor_color: light_accent,
        cursor_text: light_on,
        selection_background: light_accent,
        selection_foreground: light_on,
        palette: build_ansi16(light_bg, light_fg, light_accent, false, None, None, None),
        accent_bg: light_accent,
        accent_fg: light_on,
        split_divider: light_bg.mix_black(0.12).blend(light_accent, 0.16),
    };

    AccentPaletteBundle {
        label: format!("Ringo Accent ({native})"),
        mode: "fixed".to_string(),
        light_accent,
        dark_accent,
        light,
        dark,
    }
}

/// Builds dark + light palettes from a Matugen multicolor or manual/Neovim palette.
pub fn build_dynamic_bundle(
    light_tokens: &DynamicTokens,
    dark_tokens: &DynamicTokens,
    mode_label: &str,
) -> AccentPaletteBundle {
    let fallback = Rgb::parse(FALLBACK_ACCENT_HEX).unwrap();

    let dark_accent = Rgb::parse(&dark_tokens.primary).unwrap_or(fallback);
    let dark_on = contrasting_accent_fg(dark_accent);
    let raw_dark_bg = Rgb::parse(&dark_tokens.surface).unwrap_or(Rgb::new(0x16, 0x17, 0x1c));
    let dark_bg = if raw_dark_bg.luminance() > 0.08 {
        match dark_tokens
            .surface_container_lowest
            .as_deref()
            .and_then(Rgb::parse)
        {
            Some(low) if low.luminance() <= 0.08 => low,
            _ => raw_dark_bg.mix_black(0.70),
        }
    } else {
        raw_dark_bg
    };
    let dark_fg = ensure_min_contrast(
        dark_tokens
            .on_surface
            .as_deref()
            .and_then(Rgb::parse)
            .unwrap_or(Rgb::new(0xf4, 0xf5, 0xf8)),
        dark_bg,
        10.0,
        true,
    );
    let dark = TerminalPalette {
        foreground: dark_fg,
        background: dark_bg,
        cursor_color: dark_accent,
        cursor_text: dark_on,
        selection_background: dark_accent,
        selection_foreground: dark_on,
        palette: build_ansi16(
            dark_bg,
            dark_fg,
            dark_accent,
            true,
            dark_tokens.surface_container_high.as_deref().and_then(Rgb::parse),
            dark_tokens.outline.as_deref().and_then(Rgb::parse),
            dark_tokens.on_surface_variant.as_deref().and_then(Rgb::parse),
        ),
        accent_bg: dark_accent,
        accent_fg: dark_on,
        split_divider: dark_bg.mix_white(0.14).blend(dark_accent, 0.22),
    };

    let light_accent = Rgb::parse(&light_tokens.primary).unwrap_or(fallback);
    let light_on = contrasting_accent_fg(light_accent);
    let light_bg = Rgb::parse(&light_tokens.surface).unwrap_or(Rgb::new(0xfb, 0xfb, 0xfd));
    let light_is_dark = light_bg.luminance() < 0.5;
    let light_fg = ensure_min_contrast(
        light_tokens
            .on_surface
            .as_deref()
            .and_then(Rgb::parse)
            .unwrap_or(Rgb::new(0x1a, 0x1b, 0x20)),
        light_bg,
        10.0,
        light_is_dark,
    );
    let light = TerminalPalette {
        foreground: light_fg,
        background: light_bg,
        cursor_color: light_accent,
        cursor_text: light_on,
        selection_background: light_accent,
        selection_foreground: light_on,
        palette: build_ansi16(
            light_bg,
            light_fg,
            light_accent,
            light_is_dark,
            Some(light_fg),
            light_tokens.outline.as_deref().and_then(Rgb::parse),
            light_tokens.surface_container_high.as_deref().and_then(Rgb::parse),
        ),
        accent_bg: light_accent,
        accent_fg: light_on,
        split_divider: light_bg.mix_black(0.12).blend(light_accent, 0.20),
    };

    let pretty = if mode_label == "manual" {
        "Manual"
    } else {
        "Multicolor"
    };
    AccentPaletteBundle {
        label: format!("Ringo {pretty}"),
        mode: mode_label.to_string(),
        light_accent,
        dark_accent,
        light,
        dark,
    }
}

#[derive(Clone, Debug, Default)]
pub struct DynamicTokens {
    pub primary: String,
    pub surface: String,
    pub surface_container_lowest: Option<String>,
    pub surface_container_high: Option<String>,
    pub on_surface: Option<String>,
    pub on_surface_variant: Option<String>,
    pub outline: Option<String>,
}

/// Loads the active Ringo accent palette bundle from `state_home`.
pub fn load_active_accent_bundle(
    state_home: &Path,
    fallback_native: Option<&str>,
) -> AccentPaletteBundle {
    let accent_path = ringo_state::accent_state_path(state_home);
    let matugen_path = ringo_state::matugen_palette_path(state_home);

    let accent_state: Option<AccentStateJson> = std::fs::read_to_string(&accent_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let matugen_state: Option<FullMatugenPaletteFile> = std::fs::read_to_string(&matugen_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let mode = accent_state
        .as_ref()
        .and_then(|a| a.mode.as_deref())
        .unwrap_or("fixed");

    if let Some(mp) = matugen_state.filter(|m| m.active) {
        if mode == "manual" || mode == "multicolor" || mp.light.is_some() || mp.dark.is_some() {
            let l = mp.light.unwrap_or(FullMatugenModeTokens {
                primary: None,
                surface: None,
                surface_container_lowest: None,
                surface_container_high: None,
                on_surface: None,
                on_surface_variant: None,
                outline: None,
            });
            let d = mp.dark.unwrap_or(FullMatugenModeTokens {
                primary: None,
                surface: None,
                surface_container_lowest: None,
                surface_container_high: None,
                on_surface: None,
                on_surface_variant: None,
                outline: None,
            });
            let label = if mode == "manual" { "manual" } else { "multicolor" };
            return build_dynamic_bundle(
                &DynamicTokens {
                    primary: l.primary.unwrap_or_else(|| FALLBACK_ACCENT_HEX.to_string()),
                    surface: l.surface.unwrap_or_else(|| "#fbfbfd".to_string()),
                    surface_container_lowest: l.surface_container_lowest,
                    surface_container_high: l.surface_container_high,
                    on_surface: l.on_surface,
                    on_surface_variant: l.on_surface_variant,
                    outline: l.outline,
                },
                &DynamicTokens {
                    primary: d.primary.unwrap_or_else(|| FALLBACK_ACCENT_HEX.to_string()),
                    surface: d.surface.unwrap_or_else(|| "#16171c".to_string()),
                    surface_container_lowest: d.surface_container_lowest,
                    surface_container_high: d.surface_container_high,
                    on_surface: d.on_surface,
                    on_surface_variant: d.on_surface_variant,
                    outline: d.outline,
                },
                label,
            );
        }
    }

    if let Some(a) = accent_state {
        let native = a
            .native
            .as_deref()
            .or(fallback_native)
            .unwrap_or("blue");
        let (_, default_light, default_dark) = fixed_accent_pair(native);
        let light_hex = a.light.as_deref().unwrap_or(default_light);
        let dark_hex = a.color.as_deref().unwrap_or(default_dark);
        return build_fixed_bundle(native, light_hex, dark_hex);
    }

    let (norm, light_hex, dark_hex) = fixed_accent_pair(fallback_native.unwrap_or("blue"));
    build_fixed_bundle(norm, light_hex, dark_hex)
}

pub fn render_theme_file(p: &TerminalPalette, comment: &str) -> String {
    let mut out = format!(
        "# {comment} (managed by ringo-appearance-apply)\n\
         background = {}\n\
         foreground = {}\n\
         cursor-color = {}\n\
         cursor-text = {}\n\
         selection-background = {}\n\
         selection-foreground = {}\n",
        p.background.hex(),
        p.foreground.hex(),
        p.cursor_color.hex(),
        p.cursor_text.hex(),
        p.selection_background.hex(),
        p.selection_foreground.hex(),
    );
    for (idx, c) in p.palette.iter().enumerate() {
        out.push_str(&format!("palette = {idx}={}\n", c.hex()));
    }
    out
}

pub fn render_gtk_css(bundle: &AccentPaletteBundle) -> String {
    let light_bg = bundle.light_accent.hex();
    let light_fg = contrasting_accent_fg(bundle.light_accent).hex();
    let dark_bg = bundle.dark_accent.hex();
    let dark_fg = contrasting_accent_fg(bundle.dark_accent).hex();
    let light_div = bundle.light.split_divider.hex();
    let dark_div = bundle.dark.split_divider.hex();

    format!(
        "/* {} (ringo-terminal accent CSS) */\n\
         @define-color accent_bg_color {light_bg};\n\
         @define-color accent_fg_color {light_fg};\n\
         @define-color accent_color {light_bg};\n\
         :root {{\n\
           --accent-bg-color: {light_bg};\n\
           --accent-fg-color: {light_fg};\n\
           --accent-color: {light_bg};\n\
           --ringo-term-accent: {light_bg};\n\
           --ringo-term-accent-fg: {light_fg};\n\
           --ringo-term-divider: {light_div};\n\
         }}\n\
         @media (prefers-color-scheme: dark) {{\n\
           @define-color accent_bg_color {dark_bg};\n\
           @define-color accent_fg_color {dark_fg};\n\
           @define-color accent_color {dark_bg};\n\
           :root {{\n\
             --accent-bg-color: {dark_bg};\n\
             --accent-fg-color: {dark_fg};\n\
             --accent-color: {dark_bg};\n\
             --ringo-term-accent: {dark_bg};\n\
             --ringo-term-accent-fg: {dark_fg};\n\
             --ringo-term-divider: {dark_div};\n\
           }}\n\
         }}\n",
        bundle.label
    )
}

pub fn render_accent_conf(gtk_css_path: &Path) -> String {
    format!(
        "# Managed by ringo-appearance-apply (do not edit manually).\n\
         theme = light:ringo-accent-light,dark:ringo-accent-dark\n\
         window-theme = ghostty\n\
         gtk-custom-css = ?{}\n",
        gtk_css_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_contrast(p: &TerminalPalette, min_fg: f64, label: &str) {
        let fg = p.foreground.contrast_ratio(p.background);
        assert!(fg >= min_fg, "{label}: fg/bg {fg:.2} < {min_fg:.2}");
        for idx in 1..=6 {
            let r = p.palette[idx].contrast_ratio(p.background);
            assert!(r >= 4.5, "{label}: ANSI {idx} {r:.2} < 4.5");
        }
        assert!(
            p.palette[8].contrast_ratio(p.background) >= 3.5,
            "{label}: ANSI 8 contrast low"
        );
        for idx in 9..=14 {
            let r = p.palette[idx].contrast_ratio(p.background);
            assert!(r >= 4.5, "{label}: ANSI {idx} {r:.2} < 4.5");
        }
    }

    #[test]
    fn all_fixed_accents_meet_wcag_contrast() {
        for native in [
            "blue", "purple", "pink", "red", "orange", "yellow", "green", "teal", "slate",
        ] {
            let (norm, l, d) = fixed_accent_pair(native);
            let b = build_fixed_bundle(norm, l, d);
            assert_contrast(&b.dark, 12.0, &format!("{native}/dark"));
            assert_contrast(&b.light, 12.0, &format!("{native}/light"));
        }
    }

    #[test]
    fn dynamic_manual_bright_dark_surface_is_clamped_dark() {
        let light = DynamicTokens {
            primary: "#2e7de9".into(),
            surface: "#e1e2e7".into(),
            on_surface: Some("#3760bf".into()),
            ..Default::default()
        };
        let dark = DynamicTokens {
            primary: "#7aa2f7".into(),
            surface: "#d0d5e0".into(),
            surface_container_lowest: Some("#12131a".into()),
            on_surface: Some("#c0caf5".into()),
            ..Default::default()
        };
        let b = build_dynamic_bundle(&light, &dark, "manual");
        assert!(b.dark.background.luminance() <= 0.08);
        assert_contrast(&b.dark, 10.0, "manual/dark");
        assert_contrast(&b.light, 10.0, "manual/light");
    }
}
