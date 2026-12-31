//! Synthesizes WCAG-contrast-checked `ringo-terminal` (Ghostty-compatible)
//! terminal color themes, GTK4 accent CSS, and `ringo-accent.conf` from the
//! active Ringo accent color (fixed 9 colors, Matugen multicolor wallpaper
//! palette, or manual custom palette), and live-reloads running `ringo-terminal`
//! instances via `SIGUSR2`.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::accent_io::{Manifest, atomic_text};
use crate::before_light::host_config_home;
use crate::matugen::{MatugenExtraction, Rgb};
use crate::{ApplyResult, log_msg};

const FALLBACK_ACCENT_HEX: &str = "#3584e4";
const RINGO_ACCENT_CONF_NAME: &str = "ringo-accent.conf";
const RINGO_DARK_THEME_NAME: &str = "ringo-accent-dark";
const RINGO_LIGHT_THEME_NAME: &str = "ringo-accent-light";
const RINGO_GTK_CSS_NAME: &str = "ringo-gtk.css";

#[derive(Clone, Debug, PartialEq)]
pub struct GhosttyPalette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor_color: Rgb,
    pub cursor_text: Rgb,
    pub selection_background: Rgb,
    pub selection_foreground: Rgb,
    pub colours: [Rgb; 16],
}

#[derive(Clone, Debug, PartialEq)]
pub struct GhosttyThemeBundle {
    pub label: String,
    pub light_accent: Rgb,
    pub dark_accent: Rgb,
    pub light: GhosttyPalette,
    pub dark: GhosttyPalette,
}

pub(crate) fn ensure_min_contrast(color: Rgb, bg: Rgb, min_ratio: f64, lighten: bool) -> Rgb {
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
        Rgb { r: 255, g: 255, b: 255 }
    } else {
        Rgb { r: 0, g: 0, b: 0 }
    }
}

pub(crate) fn contrasting_accent_fg(accent: Rgb) -> Rgb {
    if accent.luminance() > 0.36 {
        Rgb { r: 0x1c, g: 0x1c, b: 0x1e }
    } else {
        Rgb { r: 0xff, g: 0xff, b: 0xff }
    }
}

pub(crate) fn build_ansi16(
    bg: Rgb,
    fg: Rgb,
    accent: Rgb,
    dark: bool,
    black_override: Option<Rgb>,
    bright_black_override: Option<Rgb>,
    white_override: Option<Rgb>,
) -> [Rgb; 16] {
    let hex = |s: &str| Rgb::from_hex(s).unwrap();
    if dark {
        let base_normal = [
            hex("#c01c28"), // Red
            hex("#2ec27e"), // Green
            hex("#f5c211"), // Yellow
            hex("#1e78e4"), // Blue
            hex("#9841bb"), // Magenta
            hex("#0ab9dc"), // Cyan
        ];
        let base_bright = [
            hex("#ed333b"), // Bright Red
            hex("#57e389"), // Bright Green
            hex("#f8e45c"), // Bright Yellow
            hex("#51a1ff"), // Bright Blue
            hex("#c061cb"), // Bright Magenta
            hex("#4fd2fd"), // Bright Cyan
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

        let mut colours = [Rgb { r: 0, g: 0, b: 0 }; 16];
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
            hex("#c01c28"), // Red
            hex("#1b7f4c"), // Green
            hex("#9a6700"), // Yellow
            hex("#1a5fb4"), // Blue
            hex("#813d9c"), // Magenta
            hex("#0b7a94"), // Cyan
        ];
        let base_bright = [
            hex("#a51d2d"), // Bright Red
            hex("#26a269"), // Bright Green
            hex("#8a5a00"), // Bright Yellow
            hex("#1c71d8"), // Bright Blue
            hex("#9141ac"), // Bright Magenta
            hex("#0e7490"), // Bright Cyan
        ];

        let black = black_override.unwrap_or(fg);
        let white = white_override.unwrap_or_else(|| bg.blend(fg, 0.14));
        let bright_black = ensure_min_contrast(
            bright_black_override.unwrap_or_else(|| bg.blend(fg, 0.48)),
            bg,
            3.5,
            false,
        );

        let mut colours = [Rgb { r: 0, g: 0, b: 0 }; 16];
        colours[0] = black;
        for (i, base) in base_normal.iter().enumerate() {
            colours[1 + i] = ensure_min_contrast(base.blend(accent, 0.10), bg, 4.5, false);
        }
        colours[7] = white;
        colours[8] = bright_black;
        for (i, base) in base_bright.iter().enumerate() {
            colours[9 + i] = ensure_min_contrast(base.blend(accent, 0.10), bg, 4.5, false);
        }
        colours[15] = Rgb { r: 0xff, g: 0xff, b: 0xff };
        colours
    }
}

/// Synthesizes dark + light Ghostty palettes from one of the 9 fixed accent colors.
pub fn build_fixed_bundle(
    native: &str,
    light_accent_hex: &str,
    dark_accent_hex: &str,
) -> GhosttyThemeBundle {
    let fallback = Rgb::from_hex(FALLBACK_ACCENT_HEX).unwrap();
    let dark_accent = Rgb::from_hex(dark_accent_hex).unwrap_or(fallback);
    let light_accent = Rgb::from_hex(light_accent_hex).unwrap_or(fallback);
    let dark_on = contrasting_accent_fg(dark_accent);
    let light_on = contrasting_accent_fg(light_accent);

    let dark_bg = Rgb { r: 0x16, g: 0x17, b: 0x1c }.blend(dark_accent, 0.08);
    let dark_fg = ensure_min_contrast(
        Rgb { r: 0xf4, g: 0xf5, b: 0xf8 }.blend(dark_accent.mix_white(0.85), 0.15),
        dark_bg,
        12.0,
        true,
    );
    let dark = GhosttyPalette {
        foreground: dark_fg,
        background: dark_bg,
        cursor_color: dark_accent,
        cursor_text: dark_on,
        selection_background: dark_accent,
        selection_foreground: dark_on,
        colours: build_ansi16(dark_bg, dark_fg, dark_accent, true, None, None, None),
    };

    let light_bg = Rgb { r: 0xfb, g: 0xfb, b: 0xfd }.blend(light_accent.mix_white(0.70), 0.12);
    let light_fg = ensure_min_contrast(
        Rgb { r: 0x1a, g: 0x1b, b: 0x20 }.blend(dark_accent.mix_black(0.70), 0.12),
        light_bg,
        12.0,
        false,
    );
    let light = GhosttyPalette {
        foreground: light_fg,
        background: light_bg,
        cursor_color: light_accent,
        cursor_text: light_on,
        selection_background: light_accent,
        selection_foreground: light_on,
        colours: build_ansi16(light_bg, light_fg, light_accent, false, None, None, None),
    };

    GhosttyThemeBundle {
        label: format!("Ringo Accent ({native})"),
        light_accent,
        dark_accent,
        light,
        dark,
    }
}

/// Synthesizes dark + light Ghostty palettes from a Matugen or manual extraction.
pub fn build_dynamic_bundle(extraction: &MatugenExtraction, label: &str) -> GhosttyThemeBundle {
    let fallback = Rgb::from_hex(FALLBACK_ACCENT_HEX).unwrap();

    let dark_accent = Rgb::from_hex(&extraction.dark.primary).unwrap_or(fallback);
    let dark_on = contrasting_accent_fg(dark_accent);
    let raw_dark_bg = Rgb::from_hex(&extraction.dark.surface).unwrap_or(Rgb { r: 0x16, g: 0x17, b: 0x1c });
    let dark_bg = if raw_dark_bg.luminance() > 0.08 {
        match Rgb::from_hex(&extraction.dark.surface_container_lowest) {
            Some(low) if low.luminance() <= 0.08 => low,
            _ => raw_dark_bg.mix_black(0.70),
        }
    } else {
        raw_dark_bg
    };
    let dark_fg = ensure_min_contrast(
        Rgb::from_hex(&extraction.dark.on_surface).unwrap_or(Rgb { r: 0xf4, g: 0xf5, b: 0xf8 }),
        dark_bg,
        10.0,
        true,
    );
    let dark = GhosttyPalette {
        foreground: dark_fg,
        background: dark_bg,
        cursor_color: dark_accent,
        cursor_text: dark_on,
        selection_background: dark_accent,
        selection_foreground: dark_on,
        colours: build_ansi16(
            dark_bg,
            dark_fg,
            dark_accent,
            true,
            Rgb::from_hex(&extraction.dark.surface_container_high),
            Rgb::from_hex(&extraction.dark.outline),
            Rgb::from_hex(&extraction.dark.on_surface_variant),
        ),
    };

    let light_accent = Rgb::from_hex(&extraction.light.primary).unwrap_or(fallback);
    let light_on = contrasting_accent_fg(light_accent);
    let light_bg = Rgb::from_hex(&extraction.light.surface).unwrap_or(Rgb { r: 0xfb, g: 0xfb, b: 0xfd });
    let light_is_dark = light_bg.luminance() < 0.5;
    let light_fg = ensure_min_contrast(
        Rgb::from_hex(&extraction.light.on_surface).unwrap_or(Rgb { r: 0x1a, g: 0x1b, b: 0x20 }),
        light_bg,
        10.0,
        light_is_dark,
    );
    let light = GhosttyPalette {
        foreground: light_fg,
        background: light_bg,
        cursor_color: light_accent,
        cursor_text: light_on,
        selection_background: light_accent,
        selection_foreground: light_on,
        colours: build_ansi16(
            light_bg,
            light_fg,
            light_accent,
            light_is_dark,
            Some(light_fg),
            Rgb::from_hex(&extraction.light.outline),
            Rgb::from_hex(&extraction.light.surface_container_high),
        ),
    };

    GhosttyThemeBundle {
        label: format!("Ringo {label}"),
        light_accent,
        dark_accent,
        light,
        dark,
    }
}

pub fn render_theme_file(p: &GhosttyPalette, comment: &str) -> String {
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
    for (idx, c) in p.colours.iter().enumerate() {
        out.push_str(&format!("palette = {idx}={}\n", c.hex()));
    }
    out
}

pub fn render_gtk_css(bundle: &GhosttyThemeBundle) -> String {
    let light_bg = bundle.light_accent.hex();
    let light_fg = contrasting_accent_fg(bundle.light_accent).hex();
    let dark_bg = bundle.dark_accent.hex();
    let dark_fg = contrasting_accent_fg(bundle.dark_accent).hex();

    format!(
        "/* {} (managed by ringo-appearance-apply) */\n\
         @media (prefers-color-scheme: light) {{\n\
         \x20 @define-color accent_bg_color {light_bg};\n\
         \x20 @define-color accent_fg_color {light_fg};\n\
         \x20 @define-color accent_color {light_bg};\n\
         \x20 :root {{\n\
         \x20   --accent-bg-color: {light_bg};\n\
         \x20   --accent-fg-color: {light_fg};\n\
         \x20   --accent-color: {light_bg};\n\
         \x20   --macos-selection-bg-color: {light_bg};\n\
         \x20   --macos-selection-fg-color: {light_fg};\n\
         \x20 }}\n\
         }}\n\
         @media (prefers-color-scheme: dark) {{\n\
         \x20 @define-color accent_bg_color {dark_bg};\n\
         \x20 @define-color accent_fg_color {dark_fg};\n\
         \x20 @define-color accent_color {dark_bg};\n\
         \x20 :root {{\n\
         \x20   --accent-bg-color: {dark_bg};\n\
         \x20   --accent-fg-color: {dark_fg};\n\
         \x20   --accent-color: {dark_bg};\n\
         \x20   --macos-selection-bg-color: {dark_bg};\n\
         \x20   --macos-selection-fg-color: {dark_fg};\n\
         \x20 }}\n\
         }}\n",
        bundle.label
    )
}

pub fn render_accent_conf(gtk_css_path: &Path) -> String {
    format!(
        "# Managed by ringo-appearance-apply (do not edit manually).\n\
         theme = light:{RINGO_LIGHT_THEME_NAME},dark:{RINGO_DARK_THEME_NAME}\n\
         window-theme = ghostty\n\
         gtk-custom-css = ?{}\n",
        gtk_css_path.display()
    )
}

fn has_ringo_accent_include(text: &str) -> bool {
    text.lines().any(|raw| {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            return false;
        }
        let Some((key, val)) = line.split_once('=') else {
            return false;
        };
        if key.trim() != "config-file" {
            return false;
        }
        let v = val.trim().trim_matches('"');
        v == format!("?{RINGO_ACCENT_CONF_NAME}") || v == RINGO_ACCENT_CONF_NAME
    })
}

pub fn ensure_config_includes_ringo_accent(existing: Option<&str>) -> String {
    let Some(text) = existing else {
        return DEFAULT_RINGO_TERMINAL_CONFIG.to_string();
    };
    if has_ringo_accent_include(text) {
        return text.to_string();
    }
    let mut out = text.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "\n# Sync color theme with Ringo system accent color (managed).\n\
         config-file = ?{RINGO_ACCENT_CONF_NAME}\n"
    ));
    out
}

fn write_ghostty_file(target: &Path, content: &str, trusted_root: &Path, result: &mut ApplyResult) {
    match atomic_text(target, content, trusted_root) {
        Ok(true) => {
            result.changed.push(target.to_path_buf());
            result.kinds.insert("ghostty");
            result.host_ghostty_changed = true;
        }
        Ok(false) => {}
        Err(e) => {
            log_msg(&format!("ghostty {}: {e}", target.display()));
            result.problems += 1;
        }
    }
}

const DEFAULT_RINGO_TERMINAL_CONFIG: &str = "\
# ringo-terminal configuration (initialized from current Ghostty defaults).
# Leave `command` unset so fish runs interactiveShellInit (fastfetch).
maximize = false
clipboard-read = allow
window-subtitle = working-directory
window-inherit-working-directory = true
background-opacity = 0.92
font-size = 11
font-thicken = true
font-family = FiraMono Nerd Font Mono
font-family = Migu 1M
adjust-cell-height = 2
keybind = ctrl+h=goto_split:left
keybind = ctrl+l=goto_split:right
mouse-hide-while-typing = true
mouse-shift-capture = true
right-click-action = context-menu
macos-titlebar-style = tabs

# Sync color theme with Ringo system accent color (managed).
ringo-accent-sync = true
config-file = ?ringo-accent.conf
";

fn sync_terminal_dir_at(
    cfg_home: &Path,
    dir_name: &str,
    default_config: &str,
    bundle: &GhosttyThemeBundle,
    result: &mut ApplyResult,
) {
    let term_dir = cfg_home.join(dir_name);
    let themes_dir = term_dir.join("themes");
    let dark_theme_path = themes_dir.join(RINGO_DARK_THEME_NAME);
    let light_theme_path = themes_dir.join(RINGO_LIGHT_THEME_NAME);
    let gtk_css_path = term_dir.join(RINGO_GTK_CSS_NAME);
    let accent_conf_path = term_dir.join(RINGO_ACCENT_CONF_NAME);
    let main_config_path = term_dir.join("config");

    write_ghostty_file(
        &dark_theme_path,
        &render_theme_file(&bundle.dark, &format!("{} (dark)", bundle.label)),
        cfg_home,
        result,
    );
    write_ghostty_file(
        &light_theme_path,
        &render_theme_file(&bundle.light, &format!("{} (light)", bundle.label)),
        cfg_home,
        result,
    );
    write_ghostty_file(&gtk_css_path, &render_gtk_css(bundle), cfg_home, result);
    write_ghostty_file(
        &accent_conf_path,
        &render_accent_conf(&gtk_css_path),
        cfg_home,
        result,
    );

    if fs::symlink_metadata(&main_config_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }
    let existing = fs::read_to_string(&main_config_path).ok();
    let desired = match existing.as_deref() {
        Some(text) => ensure_config_includes_ringo_accent(Some(text)),
        None => default_config.to_string(),
    };
    if existing.as_deref() != Some(desired.as_str()) {
        write_ghostty_file(&main_config_path, &desired, cfg_home, result);
    }
}

fn sync_ghostty_theme_at(
    cfg_home: &Path,
    bundle: &GhosttyThemeBundle,
    result: &mut ApplyResult,
) {
    sync_terminal_dir_at(
        cfg_home,
        "ringo-terminal",
        DEFAULT_RINGO_TERMINAL_CONFIG,
        bundle,
        result,
    );
}

pub fn sync_ghostty_theme(bundle: &GhosttyThemeBundle, result: &mut ApplyResult) {
    let cfg_home = host_config_home();
    sync_ghostty_theme_at(&cfg_home, bundle, result);
}

pub fn sync_fixed_accent(manifest: &Manifest, native: &str, result: &mut ApplyResult) {
    let Ok(light_e) = manifest.entry(native, "light") else {
        return;
    };
    let Ok(dark_e) = manifest.entry(native, "dark") else {
        return;
    };
    let bundle = build_fixed_bundle(native, &light_e.background, &dark_e.background);
    sync_ghostty_theme(&bundle, result);
}

pub fn sync_dynamic_palette(
    extraction: &MatugenExtraction,
    choice: &str,
    result: &mut ApplyResult,
) {
    let label = if choice == "manual" {
        "Manual"
    } else {
        "Multicolor"
    };
    let bundle = build_dynamic_bundle(extraction, label);
    sync_ghostty_theme(&bundle, result);
}

fn is_ghostty_process(proc_dir: &Path) -> bool {
    if let Ok(comm) = fs::read_to_string(proc_dir.join("comm")) {
        let name = comm.trim();
        if name == "ringo-terminal" || name == ".ringo-terminal" {
            return true;
        }
    }
    if let Ok(exe) = fs::read_link(proc_dir.join("exe")) {
        if let Some(base) = exe.file_name().and_then(|s| s.to_str()) {
            if base == "ringo-terminal" || base == ".ringo-terminal-wrapped" {
                return true;
            }
        }
    }
    false
}

/// Sends `SIGUSR2` (Ghostty's official reload signal) to running Ghostty
/// processes owned by the current user.
pub fn reload_running_ghostty() {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return;
    }
    let self_pid = std::process::id();
    let uid = unsafe { libc::getuid() };
    let Ok(entries) = fs::read_dir(PathBuf::from("/proc")) else {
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
        if is_ghostty_process(&proc_dir) {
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

    fn assert_palette_contrast(p: &GhosttyPalette, min_fg: f64, label: &str) {
        let fg_ratio = p.foreground.contrast_ratio(p.background);
        assert!(
            fg_ratio >= min_fg,
            "{label}: fg/bg contrast {fg_ratio:.2} < {min_fg:.2}"
        );
        for idx in 1..=6 {
            let r = p.colours[idx].contrast_ratio(p.background);
            assert!(r >= 4.5, "{label}: ANSI {idx} contrast {r:.2} < 4.5");
        }
        let br_blk = p.colours[8].contrast_ratio(p.background);
        assert!(br_blk >= 3.5, "{label}: ANSI 8 contrast {br_blk:.2} < 3.5");
        for idx in 9..=14 {
            let r = p.colours[idx].contrast_ratio(p.background);
            assert!(r >= 4.5, "{label}: ANSI {idx} contrast {r:.2} < 4.5");
        }
    }

    #[test]
    fn fixed_accents_produce_distinct_themes_and_accessible_contrast() {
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

        let mut dark_bgs = BTreeSet::new();
        let mut light_bgs = BTreeSet::new();
        let mut cursors = BTreeSet::new();

        for (native, light_hex, dark_hex) in samples {
            let b = build_fixed_bundle(native, light_hex, dark_hex);
            assert!(dark_bgs.insert(b.dark.background.hex()), "dup dark bg {native}");
            assert!(light_bgs.insert(b.light.background.hex()), "dup light bg {native}");
            assert!(cursors.insert(b.dark.cursor_color.hex()), "dup cursor {native}");
            assert_palette_contrast(&b.dark, 12.0, &format!("{native}/dark"));
            assert_palette_contrast(&b.light, 12.0, &format!("{native}/light"));

            let rendered = render_theme_file(&b.dark, "test");
            assert!(rendered.contains("background = #"));
            assert!(rendered.contains("cursor-color = #"));
            assert!(rendered.contains("selection-background = #"));
            assert!(rendered.contains("palette = 0=#"));
            assert!(rendered.contains("palette = 15=#"));
        }
    }

    #[test]
    fn dynamic_palettes_handle_multicolor_and_bright_manual_dark_surface() {
        let make_tokens = |primary: &str, surface: &str, on_surface: &str, lowest: &str, high: &str, outline: &str, on_var: &str| {
            MatugenModeTokens {
                primary: primary.into(),
                on_primary: "#ffffff".into(),
                primary_container: primary.into(),
                on_primary_container: on_surface.into(),
                secondary: primary.into(),
                on_secondary: "#ffffff".into(),
                secondary_container: high.into(),
                on_secondary_container: on_surface.into(),
                tertiary: primary.into(),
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
        assert!(mn.dark.background.luminance() <= 0.08);
        assert_palette_contrast(&mc.dark, 10.0, "multicolor/dark");
        assert_palette_contrast(&mc.light, 10.0, "multicolor/light");
        assert_palette_contrast(&mn.dark, 10.0, "manual/dark");
        assert_palette_contrast(&mn.light, 10.0, "manual/light");
    }

    #[test]
    fn config_include_preserves_user_lines_and_is_idempotent() {
        let fresh = ensure_config_includes_ringo_accent(None);
        assert!(fresh.contains("config-file = ?ringo-accent.conf"));
        assert!(!fresh.lines().any(|l| l.trim_start().starts_with("command =")));
        assert_eq!(ensure_config_includes_ringo_accent(Some(&fresh)), fresh);

        let user_cfg = "theme = TokyoNight\nfont-size = 11\nkeybind = ctrl+h=goto_split:left";
        let updated = ensure_config_includes_ringo_accent(Some(user_cfg));
        assert!(updated.contains("theme = TokyoNight"));
        assert!(updated.contains("font-size = 11"));
        assert!(updated.contains("keybind = ctrl+h=goto_split:left"));
        assert!(updated.contains("config-file = ?ringo-accent.conf"));
        assert_eq!(ensure_config_includes_ringo_accent(Some(&updated)), updated);
    }

    #[test]
    fn sync_ghostty_theme_writes_once_and_noops_on_repeat() {
        let td = tempfile::tempdir().unwrap();
        let cfg_home = td.path().join("config");
        fs::create_dir_all(&cfg_home).unwrap();
        let bundle = build_fixed_bundle("red", "#ed6877", "#e62d42");

        let mut res1 = ApplyResult::default();
        sync_ghostty_theme_at(&cfg_home, &bundle, &mut res1);
        assert_eq!(res1.problems, 0);
        assert!(res1.host_ghostty_changed);
        assert!(res1.kinds.contains("ghostty"));
        assert_eq!(res1.changed.len(), 5);
        assert!(!cfg_home.join("ghostty").exists());
        assert!(cfg_home.join("ringo-terminal/themes/ringo-accent-dark").is_file());
        assert!(cfg_home.join("ringo-terminal/themes/ringo-accent-light").is_file());
        assert!(cfg_home.join("ringo-terminal/ringo-gtk.css").is_file());
        assert!(cfg_home.join("ringo-terminal/ringo-accent.conf").is_file());
        let rt_cfg = fs::read_to_string(cfg_home.join("ringo-terminal/config")).unwrap();
        assert!(rt_cfg.contains("macos-titlebar-style = tabs"));
        assert!(rt_cfg.contains("ringo-accent-sync = true"));
        assert!(rt_cfg.contains("font-family = Migu 1M"));

        let mut res2 = ApplyResult::default();
        sync_ghostty_theme_at(&cfg_home, &bundle, &mut res2);
        assert_eq!(res2.problems, 0);
        assert!(!res2.host_ghostty_changed);
        assert!(res2.changed.is_empty());
    }
}
