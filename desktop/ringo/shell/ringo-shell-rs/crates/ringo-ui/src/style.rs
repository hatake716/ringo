//! Dynamic GTK4 CSS generator faithfully modeled on the GNOME Shell Ringo macOS theme:
//! - `desktop/ringo/extensions/ringo-desktop/lib/glass/palette.js` & `tokens.js`
//! - `desktop/ringo/extensions/ringo-desktop/stylesheet.css` & `stylesheet-widgets.css`
//! - `desktop/ringo/extensions/ringo-desktop/lib/dock/config.js`
//! - `apps/ringo-notch-rs/assets/stylesheet.css`
//!
//! Every surface's transparency is synced 1-to-1 with `/org/ringo/shell/extensions/liquid-glass/`
//! (`top-bar-tint-strength`, `dock-tint-strength`, `desktop-widget-tint-strength`,
//! `quick-settings-tint-strength`, `notification-tint-strength`, `panel-menu-tint-strength`,
//! `osd-tint-strength`) and `/org/ringo/shell/extensions/desktop/glass-tint`.

use ringo_common::color::{parse_hex_rgb, rgb_to_hex};
use ringo_ipc::{AppearanceMode, LiquidGlassSettings, MatugenSurfaceTokens};

const GLASS_RGB_DARK: [u8; 3] = [38, 41, 49];
const BAR_RGB_DARK: [u8; 3] = [14, 16, 22];
const DOCK_RGB_DARK: [u8; 3] = [42, 45, 54];
const GLASS_RGB_LIGHT: [u8; 3] = [246, 246, 248];
const BAR_RGB_LIGHT: [u8; 3] = [246, 246, 248];
const DOCK_RGB_LIGHT: [u8; 3] = [246, 246, 248];

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        (a[0] as f64 + (b[0] as f64 - a[0] as f64) * u).round().clamp(0.0, 255.0) as u8,
        (a[1] as f64 + (b[1] as f64 - a[1] as f64) * u).round().clamp(0.0, 255.0) as u8,
        (a[2] as f64 + (b[2] as f64 - a[2] as f64) * u).round().clamp(0.0, 255.0) as u8,
    ]
}

fn rgba(rgb: [u8; 3], alpha: f64) -> String {
    format!("rgba({}, {}, {}, {:.3})", rgb[0], rgb[1], rgb[2], alpha.clamp(0.0, 1.0))
}

fn rgb_luma([r, g, b]: [u8; 3]) -> f64 {
    let lin = |c: u8| {
        let s = c as f64 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// Maps a 0.0..=1.0 Liquid Glass tint strength slider to surface alpha over our frosted backdrop:
/// - At `0.0`: crystal-clear frosted glass (`0.14`) so the blurred backdrop & specular rim shine.
/// - At `0.79`: rich macOS frosted glass (`0.76`).
/// - At `1.0`: opaque-tinted macOS glass (`0.94`).
pub fn glass_surface_alpha(tint: f64, min_a: f64, max_a: f64) -> f64 {
    let t = tint.clamp(0.0, 1.0);
    (min_a + (max_a - min_a) * t).clamp(0.0, 1.0)
}

/// Exact menu bar alpha formula from `desktop/ringo/extensions/ringo-desktop/lib/glass/palette.js`:
/// Light: `0.02 + 0.60 * t^2`, Dark: `0.02 + 0.50 * t^2`.
pub fn bar_alpha(tint: f64, mode: AppearanceMode) -> f64 {
    let t = tint.clamp(0.0, 1.0);
    match mode {
        AppearanceMode::Light => (0.02 + 0.60 * t * t).clamp(0.02, 0.75),
        AppearanceMode::Dark => (0.02 + 0.50 * t * t).clamp(0.02, 0.65),
    }
}

/// Exact Liquid Glass color components for the Dock pill, shared between CSS and the
/// dynamic expanding Cairo backdrop so light/dark mode, Liquid Glass tint, and high-contrast
/// always remain 1-to-1 synchronized.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockPillStyle {
    pub bg: [f64; 4],
    pub border: [f64; 4],
    pub rim_top: [f64; 4],
    pub rim_bottom: [f64; 4],
    pub dot: [f64; 4],
    pub dot_focused: [f64; 4],
    pub sep: [f64; 4],
    pub tile_bg: [f64; 4],
    pub tile_border: [f64; 4],
}

fn rgba01(rgb: [u8; 3], alpha: f64) -> [f64; 4] {
    [
        rgb[0] as f64 / 255.0,
        rgb[1] as f64 / 255.0,
        rgb[2] as f64 / 255.0,
        alpha.clamp(0.0, 1.0),
    ]
}

pub fn compute_dock_pill_style(
    mode: AppearanceMode,
    lg: &LiquidGlassSettings,
    accent_hex: &str,
    high_contrast: bool,
) -> DockPillStyle {
    let is_light = mode == AppearanceMode::Light;
    let base_dock = if is_light { DOCK_RGB_LIGHT } else { DOCK_RGB_DARK };
    let t_dock = lg.dock_tint.clamp(0.0, 1.0);
    let t_shared = lg.shared_tint.clamp(0.0, 1.0);
    let eff_dock = mix_rgb([166, 158, 162], base_dock, t_dock);
    let dock_a = if high_contrast {
        1.0
    } else {
        glass_surface_alpha(lg.dock_tint, 0.14, 0.90)
    };
    let border = if is_light {
        rgba01([0, 0, 0], 0.12)
    } else {
        rgba01([255, 255, 255], 0.30 - 0.12 * t_shared)
    };
    let rim_top = rgba01(
        [255, 255, 255],
        if is_light { 0.84 - 0.16 * t_dock } else { 0.44 - 0.14 * t_dock },
    );
    let rim_bottom = rgba01(
        [0, 0, 0],
        if is_light { 0.18 - 0.04 * t_dock } else { 0.30 - 0.06 * t_dock },
    );
    let dot = if is_light {
        rgba01([0, 0, 0], 0.55)
    } else {
        rgba01([255, 255, 255], 0.82)
    };
    let accent_rgb = parse_hex_rgb(accent_hex).unwrap_or([10, 132, 255]);
    let dot_focused = rgba01(accent_rgb, 1.0);
    let sep = if is_light {
        rgba01([0, 0, 0], 0.16)
    } else {
        rgba01([255, 255, 255], 0.28)
    };
    let tile_bg = rgba01([255, 255, 255], 0.14);
    let tile_border = if is_light {
        rgba01([0, 0, 0], 0.14 - 0.04 * t_shared)
    } else {
        rgba01([255, 255, 255], 0.30 - 0.12 * t_shared)
    };
    DockPillStyle {
        bg: rgba01(eff_dock, dock_a),
        border,
        rim_top,
        rim_bottom,
        dot,
        dot_focused,
        sep,
        tile_bg,
        tile_border,
    }
}

/// Notch-specific appearance settings synced from `~/.config/notchnux/config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotchStyleConfig {
    pub blur: notchnux_core::config::BlurConfig,
}

impl Default for NotchStyleConfig {
    fn default() -> Self {
        Self {
            blur: notchnux_core::config::BlurConfig::default(),
        }
    }
}

/// Shared Cairo fill and rim colors for the top menu bar, left bar, and concave corner fillet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelCornerStyle {
    pub bg: [f64; 4],
    pub rim: [f64; 4],
}

impl Default for PanelCornerStyle {
    fn default() -> Self {
        Self {
            bg: [0.0, 0.0, 0.0, 0.0],
            rim: [1.0, 1.0, 1.0, 0.08],
        }
    }
}

fn compute_panel_bar_rgba(
    mode: AppearanceMode,
    lg: &LiquidGlassSettings,
    matugen: &MatugenSurfaceTokens,
    high_contrast: bool,
) -> ([u8; 3], f64, [u8; 3]) {
    let is_light = mode == AppearanceMode::Light;
    let base_bar = if is_light { BAR_RGB_LIGHT } else { BAR_RGB_DARK };
    let eff_bar = if matugen.active {
        matugen
            .surface
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(|s| mix_rgb(base_bar, s, if is_light { 0.18 } else { 0.20 }))
            .unwrap_or(base_bar)
    } else {
        base_bar
    };
    let top_bar_a = if high_contrast {
        1.0
    } else {
        bar_alpha(lg.top_bar_tint, mode)
    };
    let edge_rgb = if is_light { [0u8, 0, 0] } else { [255u8, 255, 255] };
    (eff_bar, top_bar_a, edge_rgb)
}

pub fn compute_panel_corner_style(
    mode: AppearanceMode,
    lg: &LiquidGlassSettings,
    matugen: &MatugenSurfaceTokens,
    high_contrast: bool,
) -> PanelCornerStyle {
    let (eff_bar, top_bar_a, edge_rgb) =
        compute_panel_bar_rgba(mode, lg, matugen, high_contrast);
    PanelCornerStyle {
        bg: rgba01(eff_bar, top_bar_a),
        rim: rgba01(edge_rgb, 0.08),
    }
}

pub fn build_css(
    mode: AppearanceMode,
    lg: &LiquidGlassSettings,
    accent_hex: &str,
    matugen: &MatugenSurfaceTokens,
    wallpaper_luma: f64,
    high_contrast: bool,
) -> String {
    build_css_with_notch(
        mode,
        lg,
        accent_hex,
        matugen,
        wallpaper_luma,
        high_contrast,
        &NotchStyleConfig::default(),
    )
}

pub fn build_css_with_notch(
    mode: AppearanceMode,
    lg: &LiquidGlassSettings,
    accent_hex: &str,
    matugen: &MatugenSurfaceTokens,
    wallpaper_luma: f64,
    high_contrast: bool,
    notch: &NotchStyleConfig,
) -> String {
    let panel_h = crate::panel::PANEL_HEIGHT;
    let left_bar_w = crate::panel::LEFT_BAR_WIDTH;
    let inner_r = crate::panel::INNER_CORNER_RADIUS;
    let panel_hairline_x = left_bar_w + inner_r;
    let is_light = mode == AppearanceMode::Light;
    let base_glass = if is_light { GLASS_RGB_LIGHT } else { GLASS_RGB_DARK };
    let base_dock = if is_light { DOCK_RGB_LIGHT } else { DOCK_RGB_DARK };

    // Apply Matugen wallpaper surface tinting identically to `glass/palette.js::matugenSurfaceOverrides`.
    let eff_glass = if matugen.active {
        matugen
            .surface_container
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(|sc| mix_rgb(base_glass, sc, if is_light { 0.22 } else { 0.28 }))
            .unwrap_or(base_glass)
    } else {
        base_glass
    };
    let (eff_bar, top_bar_a, edge_rgb) =
        compute_panel_bar_rgba(mode, lg, matugen, high_contrast);

    // Dock tint mixes neutral frosted glass [166,158,162] -> DOCK_COLORS[v].rgb by dock_tint.
    let t_dock = lg.dock_tint.clamp(0.0, 1.0);
    let eff_dock = mix_rgb([166, 158, 162], base_dock, t_dock);

    let accent = if parse_hex_rgb(accent_hex).is_some() {
        accent_hex.to_string()
    } else {
        "#0a84ff".to_string()
    };
    let accent_fg = if matugen.active {
        matugen.on_primary.as_deref().unwrap_or("#ffffff").to_string()
    } else if is_light {
        "#1c1c1e".to_string()
    } else {
        "#ffffff".to_string()
    };
    // Notch is ALWAYS dark glass unless a BlurPreset overrides tint/alpha.
    // Notch accent always stays in sync with the system Appearance accent color.
    let notch_accent = if matugen.active {
        matugen
            .dark_primary
            .as_deref()
            .filter(|h| parse_hex_rgb(h).is_some())
            .unwrap_or(&accent)
            .to_string()
    } else {
        accent.clone()
    };
    let notch_accent_fg = if matugen.active {
        matugen
            .dark_on_primary
            .as_deref()
            .filter(|h| parse_hex_rgb(h).is_some())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if parse_hex_rgb(&notch_accent).map(rgb_luma).unwrap_or(0.0) > 0.36 {
                    "#0d0d10".to_string()
                } else {
                    "#ffffff".to_string()
                }
            })
    } else if parse_hex_rgb(&notch_accent).map(rgb_luma).unwrap_or(0.0) > 0.36 {
        "#0d0d10".to_string()
    } else {
        "#ffffff".to_string()
    };

    // Exact Light/Dark ink & module colors from `glass/tokens.js` & `glass/palette.js`.
    let t_shared = lg.shared_tint.clamp(0.0, 1.0);
    let edge_alpha = if is_light {
        0.14 - 0.04 * t_shared
    } else {
        0.30 - 0.12 * t_shared
    };
    let edge = rgba(edge_rgb, edge_alpha);

    // Directional macOS Liquid Glass rim (`glassRim` in palette.js).
    let rim_top = rgba([255, 255, 255], if is_light { 0.80 - 0.18 * t_shared } else { 0.40 - 0.14 * t_shared });
    let rim_bottom = rgba([0, 0, 0], if is_light { 0.16 - 0.04 * t_shared } else { 0.28 - 0.06 * t_shared });
    let dock_rim_top = rgba([255, 255, 255], if is_light { 0.84 - 0.16 * t_dock } else { 0.44 - 0.14 * t_dock });
    let dock_rim_bottom = rgba([0, 0, 0], if is_light { 0.18 - 0.04 * t_dock } else { 0.30 - 0.06 * t_dock });

    let (fg, fg_muted, fg_faint) = if is_light {
        ("rgba(0, 0, 0, 0.85)", "rgba(0, 0, 0, 0.62)", "rgba(0, 0, 0, 0.40)")
    } else {
        ("rgba(255, 255, 255, 0.95)", "rgba(255, 255, 255, 0.70)", "rgba(255, 255, 255, 0.44)")
    };

    // Per-surface synced alpha values (High Contrast forces opaque 1.0 surfaces per APPEARANCE.md).
    let dock_a = if high_contrast { 1.0 } else { glass_surface_alpha(lg.dock_tint, 0.14, 0.90) };
    let widget_a = if high_contrast { 1.0 } else { glass_surface_alpha(lg.desktop_widget_tint, 0.18, 0.92) };
    let cc_a = if high_contrast { 1.0 } else { glass_surface_alpha(lg.quick_settings_tint, 0.22, 0.94) };
    let nc_a = if high_contrast { 1.0 } else { glass_surface_alpha(lg.notification_tint, 0.22, 0.92) };
    let menu_a = if high_contrast { 1.0 } else { glass_surface_alpha(lg.panel_menu_tint, 0.28, 0.95) };
    let osd_a = if high_contrast { 1.0 } else { glass_surface_alpha(lg.osd_tint, 0.24, 0.92) };
    let notch_a = if high_contrast {
        1.0
    } else {
        (0.76 + 0.22 * t_shared).clamp(0.76, 0.98)
    };
    let (notch_bg, notch_border, notch_text_shadow) = if high_contrast {
        (
            rgba([13, 13, 16], 1.0),
            "rgba(255, 255, 255, 0.16)".to_string(),
            "none".to_string(),
        )
    } else if notch.blur.enabled {
        let preset = notchnux_core::config::blur_preset(&notch.blur.preset);
        let shadow = if preset.id == "liquid" {
            "0 1px 2px rgba(0, 0, 0, 0.42)".to_string()
        } else {
            "none".to_string()
        };
        (
            format!("rgba({}, {:.3})", preset.tint, preset.alpha),
            format!("rgba(255, 255, 255, {:.3})", preset.rim),
            shadow,
        )
    } else {
        (
            rgba([13, 13, 16], notch_a),
            "rgba(255, 255, 255, 0.06)".to_string(),
            "none".to_string(),
        )
    };

    // Effective top-bar luminance (`menu-bar.js` formula: blend wallpaper luma with bar tint).
    let eff_bar_luma = wallpaper_luma.clamp(0.0, 1.0) * (1.0 - top_bar_a) + rgb_luma(eff_bar) * top_bar_a;
    let dark_panel_glyphs = eff_bar_luma > 0.60;
    let (panel_fg, panel_hover, panel_active, panel_shadow) = if dark_panel_glyphs {
        (
            "rgba(0, 0, 0, 0.85)",
            "rgba(0, 0, 0, 0.08)",
            "rgba(0, 0, 0, 0.14)",
            "none",
        )
    } else {
        (
            "#ffffff",
            "rgba(255, 255, 255, 0.14)",
            "rgba(255, 255, 255, 0.22)",
            "0 1px 2px rgba(0, 0, 0, 0.28)",
        )
    };
    let panel_bg = rgba(eff_bar, top_bar_a);
    let warn_color = if is_light { "#ff8d28" } else { "#ff9f0a" };

    // Dock indicator & separator colors (`dock/config.js`).
    let (dock_dot, dock_sep, dock_border) = if is_light {
        ("rgba(0, 0, 0, 0.55)", "rgba(0, 0, 0, 0.16)", "rgba(0, 0, 0, 0.12)")
    } else {
        ("rgba(255, 255, 255, 0.82)", "rgba(255, 255, 255, 0.28)", edge.as_str())
    };
    let dock_bg = rgba(eff_dock, dock_a);

    // Control Center inner modules (`glass/tokens.js`).
    let module_a = if is_light { 0.25 + 0.40 * lg.quick_settings_tint } else { 0.07 + 0.05 * lg.quick_settings_tint };
    let (tile_bg, tile_hover, tile_border, icon_circle_bg, slider_track, slider_knob) = if is_light {
        (
            rgba([255, 255, 255], module_a),
            rgba([255, 255, 255], (module_a + 0.20).min(1.0)),
            "rgba(0, 0, 0, 0.06)".to_string(),
            "rgba(0, 0, 0, 0.08)".to_string(),
            "rgba(0, 0, 0, 0.11)".to_string(),
            "#e5e5ea".to_string(),
        )
    } else {
        (
            "rgba(255, 255, 255, 0.08)".to_string(),
            "rgba(255, 255, 255, 0.14)".to_string(),
            "rgba(255, 255, 255, 0.11)".to_string(),
            "rgba(255, 255, 255, 0.16)".to_string(),
            "rgba(255, 255, 255, 0.15)".to_string(),
            "#ffffff".to_string(),
        )
    };

    // Widget specific surfaces (`glass.js:468-490`):
    // - General glass widgets use `desktop_widget_tint` over frosted blurred wallpaper.
    // - Calendar stays crisp white in Light Mode, dark glass in Dark Mode, crimson today circle `#be2540`.
    // - Weather uses macOS sky-blue card with white text.
    let widget_bg = rgba(eff_glass, widget_a);
    let cal_bg = if is_light {
        rgba([255, 255, 255], (0.76 + 0.24 * lg.desktop_widget_tint).clamp(0.76, 1.0))
    } else {
        rgba(eff_glass, (0.68 + 0.28 * lg.desktop_widget_tint).clamp(0.68, 0.96))
    };
    let cal_title_fg = if is_light { "#901d33" } else { "#ff919e" };
    let weather_rgb = if is_light { [35u8, 87, 134] } else { [25u8, 62, 99] };
    let weather_bg = rgba(weather_rgb, (0.72 + 0.26 * lg.desktop_widget_tint).clamp(0.72, 0.98));

    let pixel_accent_rgb = parse_hex_rgb(&accent).unwrap_or([0x35, 0x84, 0xe4]);
    let pixel_pal = ringo_common::color::icons8_accent_palette(pixel_accent_rgb);
    let mac9_chrome_rgb = if is_light {
        mix_rgb([222, 222, 227], pixel_pal[4], 0.16)
    } else {
        mix_rgb([52, 55, 66], pixel_pal[1], 0.22)
    };
    let pixel_accent_fg = if is_light {
        rgb_to_hex(pixel_pal[1])
    } else {
        rgb_to_hex(pixel_pal[3])
    };
    let pixel_fg = if is_light {
        "#111114".to_string()
    } else {
        "#f2f3f7".to_string()
    };
    let pixel_fg_muted = if is_light {
        "rgba(17, 17, 20, 0.70)".to_string()
    } else {
        "rgba(242, 243, 247, 0.74)".to_string()
    };
    let pixel_entry_a = if high_contrast {
        1.0
    } else if is_light {
        glass_surface_alpha(lg.desktop_widget_tint, 0.24, 0.92)
    } else {
        glass_surface_alpha(lg.desktop_widget_tint, 0.22, 0.78)
    };
    let pixel_entry_bg = if is_light {
        rgba([255, 255, 255], pixel_entry_a)
    } else {
        rgba(pixel_pal[0], pixel_entry_a)
    };
    let pixel_border_a = if high_contrast {
        1.0
    } else {
        glass_surface_alpha(lg.desktop_widget_tint, 0.58, 1.0)
    };
    let pixel_border = rgba(pixel_pal[0], pixel_border_a);
    let mac9_plate_a = if high_contrast {
        1.0
    } else {
        glass_surface_alpha(lg.desktop_widget_tint, 0.42, 0.96)
    };
    let mac9_title_plate = rgba(mac9_chrome_rgb, mac9_plate_a);
    let mac9_cal_plate = rgba(if is_light { [190, 37, 64] } else { [169, 35, 61] }, mac9_plate_a);
    let mac9_stickies_plate = rgba(if is_light { [232, 212, 98] } else { [88, 76, 36] }, mac9_plate_a);
    let mac9_stickies_fg = if is_light { "#261f08" } else { "#f8f0c8" };
    let mac9_stickies_muted = if is_light {
        "rgba(38, 31, 8, 0.68)"
    } else {
        "rgba(248, 240, 200, 0.72)"
    };
    let (mac9_btn_bg, mac9_btn_hi, mac9_btn_shade, mac9_well_inset_hi, mac9_well_inset_shade) =
        if is_light {
            (
                rgba(mac9_chrome_rgb, if high_contrast { 1.0 } else { (0.68 + 0.30 * lg.desktop_widget_tint).clamp(0.68, 0.98) }),
                "rgba(255, 255, 255, 0.92)".to_string(),
                "rgba(118, 118, 132, 0.72)".to_string(),
                "rgba(255, 255, 255, 0.85)".to_string(),
                "rgba(108, 108, 122, 0.65)".to_string(),
            )
        } else {
            (
                rgba(mac9_chrome_rgb, if high_contrast { 1.0 } else { (0.64 + 0.32 * lg.desktop_widget_tint).clamp(0.64, 0.96) }),
                "rgba(140, 148, 172, 0.48)".to_string(),
                "rgba(10, 12, 18, 0.82)".to_string(),
                "rgba(116, 124, 148, 0.38)".to_string(),
                "rgba(8, 10, 16, 0.82)".to_string(),
            )
        };

    let cc_bg = rgba(eff_glass, cc_a);
    let nc_bg = rgba(eff_glass, nc_a);
    let menu_bg = rgba(eff_glass, menu_a);
    let osd_bg = rgba(eff_glass, osd_a);
    let osd_track = if is_light {
        "rgba(0, 0, 0, 0.16)"
    } else {
        "rgba(255, 255, 255, 0.24)"
    };
    let dialog_bg = rgba(eff_glass, (0.86 + 0.10 * t_shared).clamp(0.86, 0.96));
    let widget_editor_bg = if high_contrast {
        rgba(eff_glass, 1.0)
    } else {
        dialog_bg.clone()
    };
    let accent_soft = parse_hex_rgb(&accent)
        .map(|rgb| rgba(rgb, if is_light { 0.18 } else { 0.28 }))
        .unwrap_or_else(|| "rgba(10, 132, 255, 0.22)".to_string());
    let notch_accent_soft = parse_hex_rgb(&notch_accent)
        .map(|rgb| rgba(rgb, 0.26))
        .unwrap_or_else(|| "rgba(122, 162, 255, 0.26)".to_string());
    let notch_accent_rgb = parse_hex_rgb(&notch_accent).unwrap_or([122, 162, 255]);
    let notch_slider_top = rgb_to_hex(mix_rgb(notch_accent_rgb, [255, 255, 255], 0.14));
    let notch_slider_bottom = rgb_to_hex(mix_rgb(notch_accent_rgb, [0, 0, 0], 0.10));
    let notch_slider_hover_border = rgba(notch_accent_rgb, 0.82);
    let notch_slider_hover_glow = rgba(notch_accent_rgb, 0.30);
    let hover_subtle = if is_light { "rgba(0, 0, 0, 0.07)" } else { "rgba(255, 255, 255, 0.10)" };
    let we_bar_bg = if is_light { "rgba(0, 0, 0, 0.030)" } else { "rgba(255, 255, 255, 0.040)" };
    let we_seg_bg = if is_light { "rgba(0, 0, 0, 0.055)" } else { "rgba(255, 255, 255, 0.070)" };
    let we_sep = if is_light { "rgba(0, 0, 0, 0.090)" } else { "rgba(255, 255, 255, 0.110)" };
    let light_accent_pill = parse_hex_rgb(&accent)
        .map(|rgb| rgb_to_hex(mix_rgb(rgb, [255, 255, 255], if is_light && !matugen.active { 0.28 } else { 0.0 })))
        .unwrap_or_else(|| accent.clone());
    let mac9_button_fg = if parse_hex_rgb(&light_accent_pill).map(rgb_luma).unwrap_or(0.0) > 0.42 {
        "#111114"
    } else {
        "#ffffff"
    };
    let slider_accent_rgb = parse_hex_rgb(&light_accent_pill).unwrap_or([10, 132, 255]);
    let slider_fill_top = rgb_to_hex(mix_rgb(slider_accent_rgb, [255, 255, 255], 0.12));
    let slider_fill_bottom = if is_light {
        light_accent_pill.clone()
    } else {
        rgb_to_hex(mix_rgb(slider_accent_rgb, [0, 0, 0], 0.10))
    };
    let slider_fill_highlight = rgba([255, 255, 255], if is_light { 0.34 } else { 0.24 });
    let slider_hover_border = rgba(slider_accent_rgb, if is_light { 0.70 } else { 0.80 });
    let slider_hover_glow = rgba(slider_accent_rgb, if is_light { 0.22 } else { 0.30 });

    format!(
        r#"
/* Ringo Shell macOS Liquid Glass CSS (mode={mode:?}, top_bar={:.2}, dock={:.2}, widgets={:.2}, cc={:.2}) */
@define-color accent_bg_color {light_accent_pill};
@define-color accent_fg_color {accent_fg};
@define-color accent_color {accent};
@define-color liquid_accent {light_accent_pill};

:root {{
    --accent-bg-color: {light_accent_pill};
    --accent-fg-color: {accent_fg};
    --accent-color: {accent};
}}

window.ringo-layer,
window.ringo-layer.background,
window.ringo-layer:backdrop,
window.ringo-layer.background:backdrop,
window.ringo-ctx-backdrop,
window.ringo-ctx-backdrop.background,
window.ringo-ctx-backdrop:backdrop,
window.ringo-ctx-backdrop.background:backdrop,
window.ringo-layer > box,
window.ringo-layer > overlay,
window.ringo-layer > fixed {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 0;
    box-shadow: none;
    outline: none;
}}

/* ---- Top Menu Bar & Left Workspace Bar ({panel_h}px seamless L-bar) ---- */
.ringo-panel-wrap,
.ringo-left-bar-wrap {{
    background: transparent;
    background-color: transparent;
    border-radius: 0;
}}

.ringo-panel {{
    background-color: {panel_bg};
    background-image: none;
    border: none;
    border-radius: 0;
    color: {panel_fg};
    padding: 0 8px;
    min-height: {panel_h}px;
    font-family: "Geist", "IBM Plex Sans JP", "Noto Sans CJK JP", sans-serif;
    font-size: 12.5px;
    font-weight: 500;
    box-shadow: inset 0 -1px 0 rgba({er}, {eg}, {eb}, 0.08);
}}

/* When joined to the {left_bar_w}px left workspace bar and {inner_r}px macOS squircle inner corner fillet,
   start the horizontal hairline at x={panel_hairline_x}px ({left_bar_w} + {inner_r}) using the same background-image pipeline
   as .ringo-left-bar.has-top-bar so the rim meets the fillet seamlessly. */
.ringo-panel.has-left-bar {{
    padding: 0 8px 0 0;
    box-shadow: none;
    background-image: linear-gradient(
        to right,
        transparent 0px,
        transparent {panel_hairline_x}px,
        rgba({er}, {eg}, {eb}, 0.08) {panel_hairline_x}px,
        rgba({er}, {eg}, {eb}, 0.08) 100%
    );
    background-size: 100% 1px;
    background-position: left bottom;
    background-repeat: no-repeat;
}}

.ringo-panel label {{
    color: {panel_fg};
    text-shadow: {panel_shadow};
}}

.ringo-panel image,
.ringo-panel .ringo-panel-glyph {{
    color: {panel_fg};
}}

.ringo-panel button,
.ringo-panel menubutton > button {{
    background: transparent;
    background-image: none;
    border: none;
    border-radius: 5px;
    color: {panel_fg};
    padding: 0 6px;
    min-height: 22px;
    min-width: 20px;
    margin: 3px 0;
    box-shadow: none;
    transition: background-color 120ms ease;
}}

.ringo-panel menubutton.ringo-panel-logo-btn > button {{
    padding: 0 7px;
    min-width: 22px;
    min-height: 22px;
    margin: 3px 0;
}}

.ringo-panel.has-left-bar menubutton.ringo-panel-logo-btn > button {{
    min-width: 22px;
    min-height: 22px;
    padding: 0;
    margin: 3px;
}}

.ringo-panel button.ringo-panel-icon-btn {{
    padding: 0 5px;
    min-width: 16px;
}}

.ringo-panel button.ringo-panel-clock-btn {{
    padding: 0 6px;
    min-width: 0;
}}

.ringo-panel button:hover,
.ringo-panel menubutton > button:hover {{
    background-color: {panel_hover};
    background-image: none;
    border: none;
    box-shadow: none;
    outline: none;
}}

.ringo-panel button:active,
.ringo-panel button:checked,
.ringo-panel menubutton > button:active,
.ringo-panel menubutton > button:checked {{
    background-color: {panel_active};
    background-image: none;
    border: none;
    box-shadow: none;
    outline: none;
}}

.ringo-panel button:focus,
.ringo-panel button:focus-visible,
.ringo-panel menubutton > button:focus,
.ringo-panel menubutton > button:focus-visible {{
    background-image: none;
    border: none;
    box-shadow: none;
    outline: none;
}}

/* Per-monitor adaptive Menu Bar glyph contrast (independent per monitor wallpaper luma). */
.ringo-panel.macos-panel-dark,
.ringo-panel.macos-panel-dark label,
.ringo-panel.macos-panel-dark image,
.ringo-panel.macos-panel-dark .ringo-panel-glyph,
.ringo-panel.macos-panel-dark button,
.ringo-panel.macos-panel-dark menubutton > button {{
    color: rgba(0, 0, 0, 0.85);
    text-shadow: none;
}}

.ringo-panel.macos-panel-dark button:hover,
.ringo-panel.macos-panel-dark menubutton > button:hover {{
    background-color: rgba(0, 0, 0, 0.08);
    background-image: none;
    border: none;
    box-shadow: none;
}}

.ringo-panel.macos-panel-light,
.ringo-panel.macos-panel-light label,
.ringo-panel.macos-panel-light image,
.ringo-panel.macos-panel-light .ringo-panel-glyph,
.ringo-panel.macos-panel-light button,
.ringo-panel.macos-panel-light menubutton > button {{
    color: #ffffff;
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.28);
}}

.ringo-panel.macos-panel-light button:hover,
.ringo-panel.macos-panel-light menubutton > button:hover {{
    background-color: rgba(255, 255, 255, 0.14);
    background-image: none;
    border: none;
    box-shadow: none;
}}

/* ---- Left-edge Vertical Workspace Scroll Bar ({left_bar_w}px wide, matching top menu bar) ---- */
.ringo-left-bar {{
    background-color: {panel_bg};
    background-image: linear-gradient(
        to bottom,
        rgba({er}, {eg}, {eb}, 0.08),
        rgba({er}, {eg}, {eb}, 0.08)
    );
    background-size: 1px 100%;
    background-position: right top;
    background-repeat: no-repeat;
    border: none;
    border-radius: 0;
    box-shadow: none;
    min-width: {left_bar_w}px;
    padding: 6px 0;
}}

.ringo-left-bar.has-top-bar {{
    background-image: linear-gradient(
        to bottom,
        transparent 0px,
        transparent {inner_r}px,
        rgba({er}, {eg}, {eb}, 0.08) {inner_r}px,
        rgba({er}, {eg}, {eb}, 0.08) 100%
    );
    background-size: 1px 100%;
    background-position: right top;
    background-repeat: no-repeat;
}}

.ringo-left-bar-rows {{
    padding: 2px 0;
}}

button.ringo-left-bar-row-btn {{
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 8px;
    box-shadow: none;
    outline: none;
    min-width: 22px;
    min-height: 18px;
    padding: 2px 0;
}}

button.ringo-left-bar-row-btn:focus,
button.ringo-left-bar-row-btn:focus-visible {{
    background-image: none;
    border: none;
    box-shadow: none;
    outline: none;
}}

.ringo-left-bar-pill {{
    min-width: 5px;
    min-height: 10px;
    border-radius: 999px;
    background-color: rgba(128, 128, 136, 0.45);
    transition: all 140ms ease-out;
}}

button.ringo-left-bar-row-btn:hover .ringo-left-bar-pill {{
    min-width: 6px;
    min-height: 14px;
    background-color: rgba(128, 128, 136, 0.72);
}}

button.ringo-left-bar-row-btn.active .ringo-left-bar-pill,
.ringo-left-bar-pill.active {{
    min-width: 6px;
    min-height: 18px;
    background-color: {accent};
}}

.ringo-left-bar.macos-panel-light .ringo-left-bar-pill {{
    background-color: rgba(255, 255, 255, 0.42);
}}

.ringo-left-bar.macos-panel-light button.ringo-left-bar-row-btn:hover .ringo-left-bar-pill {{
    background-color: rgba(255, 255, 255, 0.78);
}}

.ringo-left-bar.macos-panel-dark .ringo-left-bar-pill {{
    background-color: rgba(0, 0, 0, 0.32);
}}

.ringo-left-bar.macos-panel-dark button.ringo-left-bar-row-btn:hover .ringo-left-bar-pill {{
    background-color: rgba(0, 0, 0, 0.62);
}}

/* ---- Left-edge Menu Bar Open App Icons ---- */
.ringo-left-bar-apps-scroll,
.ringo-left-bar-apps-scroll > viewport {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 0;
    box-shadow: none;
    padding: 0;
    margin: 0;
    min-width: 0;
}}

.ringo-left-bar-apps {{
    padding: 0;
    margin: 0;
}}

button.ringo-left-bar-app-btn {{
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    outline: none;
    min-width: 22px;
    min-height: 22px;
    padding: 2px;
    margin: 0;
    transition: background-color 120ms ease, opacity 120ms ease;
}}

button.ringo-left-bar-app-btn:hover {{
    background-color: {panel_hover};
}}

button.ringo-left-bar-app-btn:active {{
    background-color: {panel_active};
}}

button.ringo-left-bar-app-btn:focus,
button.ringo-left-bar-app-btn:focus-visible {{
    background-image: none;
    border: none;
    outline: none;
}}

button.ringo-left-bar-app-btn.focused,
button.ringo-left-bar-app-btn.focused:hover {{
    background-color: {panel_active};
    box-shadow: inset 2px 0 0 {accent};
}}

button.ringo-left-bar-app-btn.minimized {{
    opacity: 0.55;
}}

button.ringo-left-bar-app-btn.minimized:hover {{
    opacity: 0.90;
}}

.ringo-left-bar.macos-panel-light button.ringo-left-bar-app-btn:hover {{
    background-color: rgba(255, 255, 255, 0.14);
}}

.ringo-left-bar.macos-panel-light button.ringo-left-bar-app-btn:active {{
    background-color: rgba(255, 255, 255, 0.22);
}}

.ringo-left-bar.macos-panel-light button.ringo-left-bar-app-btn.focused,
.ringo-left-bar.macos-panel-light button.ringo-left-bar-app-btn.focused:hover {{
    background-color: rgba(255, 255, 255, 0.22);
    box-shadow: inset 2px 0 0 {accent};
}}

.ringo-left-bar.macos-panel-dark button.ringo-left-bar-app-btn:hover {{
    background-color: rgba(0, 0, 0, 0.08);
}}

.ringo-left-bar.macos-panel-dark button.ringo-left-bar-app-btn:active {{
    background-color: rgba(0, 0, 0, 0.14);
}}

.ringo-left-bar.macos-panel-dark button.ringo-left-bar-app-btn.focused,
.ringo-left-bar.macos-panel-dark button.ringo-left-bar-app-btn.focused:hover {{
    background-color: rgba(0, 0, 0, 0.14);
    box-shadow: inset 2px 0 0 {accent};
}}

/* ---- Top Menu Bar Horizontal Workspace Dot Indicators ---- */
.ringo-top-bar-spaces {{
    padding: 0 2px;
    margin-left: 10px;
}}

.ringo-panel button.ringo-top-bar-space-btn,
.ringo-panel.macos-panel-dark button.ringo-top-bar-space-btn,
.ringo-panel.macos-panel-light button.ringo-top-bar-space-btn {{
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 8px;
    box-shadow: none;
    outline: none;
    min-width: 18px;
    min-height: 22px;
    padding: 0 2px;
    margin: 3px 0;
}}

.ringo-panel button.ringo-top-bar-space-btn:hover,
.ringo-panel button.ringo-top-bar-space-btn:active,
.ringo-panel button.ringo-top-bar-space-btn:checked,
.ringo-panel button.ringo-top-bar-space-btn:focus,
.ringo-panel button.ringo-top-bar-space-btn:focus-visible,
.ringo-panel.macos-panel-dark button.ringo-top-bar-space-btn:hover,
.ringo-panel.macos-panel-dark button.ringo-top-bar-space-btn:active,
.ringo-panel.macos-panel-light button.ringo-top-bar-space-btn:hover,
.ringo-panel.macos-panel-light button.ringo-top-bar-space-btn:active {{
    background-color: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
    outline: none;
}}

.ringo-top-bar-pill {{
    min-width: 10px;
    min-height: 5px;
    border-radius: 999px;
    background-color: rgba(128, 128, 136, 0.45);
    transition: all 140ms ease-out;
}}

.ringo-panel.macos-panel-light .ringo-top-bar-pill {{
    background-color: rgba(255, 255, 255, 0.42);
}}

.ringo-panel.macos-panel-dark .ringo-top-bar-pill {{
    background-color: rgba(0, 0, 0, 0.32);
}}

.ringo-panel button.ringo-top-bar-space-btn:hover .ringo-top-bar-pill {{
    min-width: 14px;
    min-height: 6px;
    background-color: rgba(128, 128, 136, 0.72);
}}

.ringo-panel.macos-panel-light button.ringo-top-bar-space-btn:hover .ringo-top-bar-pill {{
    background-color: rgba(255, 255, 255, 0.78);
}}

.ringo-panel.macos-panel-dark button.ringo-top-bar-space-btn:hover .ringo-top-bar-pill {{
    background-color: rgba(0, 0, 0, 0.62);
}}

.ringo-panel button.ringo-top-bar-space-btn.active .ringo-top-bar-pill,
.ringo-panel button.ringo-top-bar-space-btn.active:hover .ringo-top-bar-pill,
.ringo-panel.macos-panel-light button.ringo-top-bar-space-btn.active .ringo-top-bar-pill,
.ringo-panel.macos-panel-light button.ringo-top-bar-space-btn.active:hover .ringo-top-bar-pill,
.ringo-panel.macos-panel-dark button.ringo-top-bar-space-btn.active .ringo-top-bar-pill,
.ringo-panel.macos-panel-dark button.ringo-top-bar-space-btn.active:hover .ringo-top-bar-pill,
.ringo-top-bar-pill.active {{
    min-width: 18px;
    min-height: 6px;
    background-color: {accent};
}}

.ringo-panel-warn {{
    color: {warn_color};
}}

.ringo-ime-badge {{
    font-size: 11px;
    font-weight: 700;
    padding: 0 3px;
    min-width: 12px;
    min-height: 14px;
    border-radius: 4px;
    border: 1px solid {panel_hover};
}}

.ringo-ime-badge.ime-active {{
    background-color: {panel_active};
}}

.ringo-clock-label {{
    font-weight: 500;
    font-feature-settings: "tnum";
}}

/* ---- Popover Menus (Apple Menu, Global Menu, Dock Context Menu) ---- */
popover.ringo-menu-popover > contents,
popover > contents {{
    background-color: {menu_bg};
    background-image: none;
    color: {fg};
    border-radius: 14px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 5px;
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.24);
}}

popover.ringo-menu-popover > arrow,
popover > arrow {{
    background-color: transparent;
    background-image: none;
    border: none;
}}

.ringo-menu-item,
popover.ringo-menu-popover button.ringo-menu-item {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 8px;
    color: {fg};
    padding: 5px 10px;
    min-height: 24px;
    font-size: 13px;
    font-weight: 400;
    box-shadow: none;
    transition: background-color 90ms ease, color 90ms ease;
}}

.ringo-menu-item:hover,
popover.ringo-menu-popover button.ringo-menu-item:hover {{
    background-color: {light_accent_pill};
    background-image: none;
    color: {accent_fg};
}}

.ringo-menu-item:hover .ringo-menu-shortcut {{
    color: {accent_fg};
}}

.ringo-menu-shortcut {{
    color: {fg_faint};
    font-size: 12px;
    font-feature-settings: "tnum";
    margin-left: 20px;
}}

.ringo-menu-sep {{
    background-color: {edge};
    min-height: 1px;
    margin: 4px 8px;
}}

/* ---- NotchNux Island (authentic hanging obsidian notch: flat top flush with y=0, curved 16px bottom) ---- */
.ringo-notch-wrap {{
    background: transparent;
    background-color: transparent;
    padding: 0px 10px 10px 10px;
}}

.ringo-notch-wrap.peek {{
    padding: 0px 12px 14px 12px;
}}

.ringo-notch-wrap.expanded {{
    padding: 0px 16px 20px 16px;
}}

.ringo-notch-island {{
    background-color: {notch_bg};
    background-image: none;
    color: #f4f4f6;
    text-shadow: {notch_text_shadow};
    border-radius: 0px 0px 16px 16px;
    border: 1px solid {notch_border};
    border-top: none;
    padding: 0px 12px;
    min-height: 31px;
    min-width: 168px;
    box-shadow: 0px 6px 14px rgba(0, 0, 0, 0.28);
    outline: none;
    transition: background-color 140ms ease, box-shadow 180ms cubic-bezier(0.22, 1, 0.36, 1);
}}

.ringo-notch-island.music {{
    min-width: 248px;
}}

.ringo-notch-island.peek {{
    border-radius: 0px 0px 20px 20px;
    padding: 0px 14px 10px 14px;
    min-width: 380px;
    box-shadow: 0px 8px 22px rgba(0, 0, 0, 0.32);
}}

.ringo-notch-island.expanded {{
    border-radius: 0px 0px 24px 24px;
    padding: 0px 18px 18px 18px;
    min-width: 740px;
    box-shadow: 0px 10px 28px rgba(0, 0, 0, 0.35);
}}

.ringo-notch-badge {{
    background-color: {notch_accent};
    color: {notch_accent_fg};
    font-size: 10px;
    font-weight: 700;
    border-radius: 999px;
    padding: 0 5px;
    min-height: 15px;
}}

.ringo-notch-eq-bar {{
    background-color: {notch_accent};
    border-radius: 99px;
    min-width: 3px;
}}

.ringo-notch-island button {{
    background: transparent;
    background-image: none;
    border: none;
    color: rgba(250, 250, 255, 0.94);
    border-radius: 10px;
    padding: 4px 8px;
    box-shadow: none;
    outline: none;
    transition: background-color 140ms cubic-bezier(0.22, 1, 0.36, 1), color 140ms ease;
}}

.ringo-notch-island button:hover {{
    background-color: rgba(255, 255, 255, 0.12);
    background-image: none;
    border-color: transparent;
    box-shadow: none;
    outline: none;
}}

.ringo-notch-island button:active,
.ringo-notch-island button:focus,
.ringo-notch-island button:focus-visible {{
    background-image: none;
    box-shadow: none;
    outline: none;
}}

.ringo-notch-island button.ringo-notch-pill-btn,
.ringo-notch-island button.ringo-notch-pill-btn:hover,
.ringo-notch-island button.ringo-notch-pill-btn:active,
.ringo-notch-island button.ringo-notch-pill-btn:focus {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 0;
    box-shadow: none;
    outline: none;
    padding: 0 2px;
    margin: 0;
    min-height: 31px;
}}

.ringo-notch-island.expanded button.ringo-notch-pill-btn {{
    margin-bottom: 10px;
}}

.ringo-notch-island.peek button.ringo-notch-pill-btn {{
    margin-bottom: 8px;
}}

.ringo-notch-accent {{
    color: {notch_accent};
}}

.ringo-notch-pill-clock {{
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.15px;
    font-feature-settings: "tnum";
    color: rgba(255, 255, 255, 0.92);
}}

.ringo-notch-pill-title {{
    font-size: 12px;
    font-weight: 700;
    color: rgba(255, 255, 255, 0.90);
}}

.ringo-notch-pill-icon {{
    color: rgba(255, 255, 255, 0.75);
}}

.ringo-notch-pill-notif-count {{
    font-size: 12px;
    font-weight: 700;
    color: {notch_accent};
}}

.ringo-notch-pill-batt-pct {{
    font-size: 12px;
    font-weight: 700;
    color: rgba(255, 255, 255, 0.88);
}}

.ringo-notch-priv {{
    color: rgba(255, 255, 255, 0.85);
}}

.ringo-notch-priv.priv-green {{
    color: #57d977;
}}

.ringo-notch-priv.priv-orange {{
    color: #ff9f0a;
}}

.ringo-notch-priv.priv-red {{
    color: #ff6b5e;
}}

.ringo-notch-pill-label {{
    font-size: 12.5px;
    font-weight: 600;
    color: rgba(244, 244, 248, 0.94);
}}

.ringo-notch-peek-iconbin {{
    min-width: 40px;
    min-height: 40px;
    border-radius: 11px;
    background-color: rgba(255, 255, 255, 0.07);
    border: 1px solid rgba(255, 255, 255, 0.08);
}}

.ringo-notch-tab-strip {{
    background-color: rgba(255, 255, 255, 0.07);
    border-radius: 12px;
    padding: 3px;
}}

.ringo-notch-island button.ringo-notch-tab {{
    padding: 6px 12px;
    border-radius: 9px;
    font-size: 12.5px;
    font-weight: 700;
    color: rgba(255, 255, 255, 0.54);
    background-color: transparent;
    border: 1px solid transparent;
}}

.ringo-notch-island button.ringo-notch-tab:hover {{
    color: rgba(255, 255, 255, 0.88);
    background-color: rgba(255, 255, 255, 0.06);
}}

.ringo-notch-island button.ringo-notch-tab.active {{
    background-color: {notch_accent_soft};
    border: 1px solid {notch_accent};
    color: #ffffff;
}}

.ringo-notch-tab-count {{
    margin-left: 5px;
    padding: 0 6px;
    border-radius: 9px;
    background-color: {notch_accent};
    color: {notch_accent_fg};
    font-size: 10px;
    font-weight: 700;
}}

.ringo-notch-island button.ringo-notch-tab.active .ringo-notch-tab-count {{
    background-color: #ffffff;
    color: #0d0d10;
}}

.ringo-notch-island button.ringo-notch-header-btn {{
    min-width: 34px;
    min-height: 34px;
    padding: 0;
    border-radius: 10px;
    background-color: rgba(255, 255, 255, 0.07);
    border: 1px solid rgba(255, 255, 255, 0.08);
    color: rgba(255, 255, 255, 0.70);
}}

.ringo-notch-island button.ringo-notch-header-btn:hover {{
    color: #ffffff;
    background-color: {notch_accent_soft};
    border: 1px solid {notch_accent};
}}

.ringo-notch-island button.ringo-notch-power-btn:hover {{
    color: #ffd3d3;
    background-color: rgba(255, 92, 92, 0.22);
    border: 1px solid rgba(255, 92, 92, 0.42);
}}

.ringo-notch-island button.ringo-notch-header-btn.ringo-notch-overview-btn,
.ringo-notch-island button.ringo-notch-header-btn.ringo-notch-apps-btn {{
    padding: 0 11px;
    font-size: 12.5px;
    font-weight: 700;
    color: rgba(250, 250, 255, 0.88);
}}

.ringo-notch-island button.ringo-notch-header-btn.ringo-notch-overview-btn:hover,
.ringo-notch-island button.ringo-notch-header-btn.ringo-notch-apps-btn:hover {{
    color: #ffffff;
    background-color: {notch_accent_soft};
    border: 1px solid {notch_accent};
}}

.ringo-notch-tray-flow {{
    background: transparent;
    padding: 0;
}}

.ringo-notch-tray-flow > flowboxchild {{
    background: transparent;
    border: none;
    padding: 0;
    margin: 0;
    outline: none;
}}

.ringo-notch-tray-flow > flowboxchild:hover,
.ringo-notch-tray-flow > flowboxchild:selected,
.ringo-notch-tray-flow > flowboxchild:focus {{
    background: transparent;
    border: none;
    box-shadow: none;
    outline: none;
}}

.ringo-notch-island button.ringo-notch-header-btn.ringo-tray-attention {{
    color: #ffffff;
    background-color: {notch_accent_soft};
    border: 1px solid {notch_accent};
}}

.ringo-notch-card {{
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 14px;
    padding: 12px 14px;
}}

.ringo-notch-card .ringo-widget-weekday {{
    color: rgba(255, 255, 255, 0.56);
}}

.ringo-notch-card .ringo-widget-day {{
    color: rgba(255, 255, 255, 0.90);
}}

.ringo-notch-card .ringo-widget-day-today {{
    background-color: {notch_accent};
    color: {notch_accent_fg};
    font-weight: 700;
    border-radius: 999px;
}}

.ringo-notch-cal-event {{
    padding: 4px 8px;
    border-radius: 8px;
    background-color: rgba(255, 255, 255, 0.05);
    border-left: 2px solid {notch_accent};
}}

.ringo-notch-cal-weather {{
    background-color: rgba(255, 255, 255, 0.05);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 12px;
    padding: 10px 12px;
    min-width: 224px;
}}

.ringo-notch-weather-icon {{
    color: {notch_accent};
}}

.ringo-notch-weather-temp {{
    font-size: 28px;
    font-weight: 600;
    font-feature-settings: "tnum";
    color: #ffffff;
}}

.ringo-notch-weather-meta {{
    font-size: 11px;
    font-weight: 500;
    font-feature-settings: "tnum";
    color: rgba(255, 255, 255, 0.72);
}}

.ringo-notch-island button.ringo-notch-weather-refresh {{
    min-width: 26px;
    min-height: 26px;
    padding: 4px;
    border-radius: 8px;
    color: rgba(255, 255, 255, 0.68);
}}

.ringo-notch-island button.ringo-notch-weather-refresh:hover {{
    color: #ffffff;
    background-color: rgba(255, 255, 255, 0.12);
}}

.ringo-notch-card .ringo-widget-value {{
    color: #ffffff;
}}

.ringo-notch-card .ringo-muted {{
    color: rgba(255, 255, 255, 0.62);
}}

/* High-contrast obsidian surface for popovers opened from inside the Notch
 * (mirrored tray indicators & power menu), overriding light GTK4 popover sheen
 * and `.ringo-notch-island button` rules in both Light and Dark appearance modes. */
.ringo-notch-island popover.ringo-menu-popover > contents,
popover.ringo-notch-popover > contents {{
    background-color: rgba(20, 21, 28, 0.96);
    background-image: none;
    color: rgba(248, 248, 252, 0.96);
    text-shadow: none;
    border-radius: 14px;
    border: 1px solid rgba(255, 255, 255, 0.16);
    border-top-color: rgba(255, 255, 255, 0.24);
    border-bottom-color: rgba(0, 0, 0, 0.48);
    padding: 6px;
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.56);
}}

.ringo-notch-island popover.ringo-menu-popover > arrow,
popover.ringo-notch-popover > arrow {{
    background-color: transparent;
    background-image: none;
    border: none;
}}

.ringo-notch-island popover.ringo-menu-popover label,
popover.ringo-notch-popover label {{
    color: rgba(248, 248, 252, 0.96);
    text-shadow: none;
}}

.ringo-notch-island popover.ringo-menu-popover button.ringo-menu-item,
popover.ringo-notch-popover button.ringo-menu-item {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 8px;
    color: rgba(248, 248, 252, 0.96);
    padding: 6px 10px;
    min-height: 26px;
    font-size: 13px;
    font-weight: 500;
    box-shadow: none;
}}

.ringo-notch-island popover.ringo-menu-popover button.ringo-menu-item label,
popover.ringo-notch-popover button.ringo-menu-item label {{
    color: rgba(248, 248, 252, 0.96);
}}

.ringo-notch-island popover.ringo-menu-popover button.ringo-menu-item:hover,
popover.ringo-notch-popover button.ringo-menu-item:hover {{
    background-color: {notch_accent};
    background-image: none;
    color: {notch_accent_fg};
}}

.ringo-notch-island popover.ringo-menu-popover button.ringo-menu-item:hover label,
popover.ringo-notch-popover button.ringo-menu-item:hover label {{
    color: {notch_accent_fg};
}}

.ringo-notch-island popover.ringo-menu-popover button.ringo-menu-item:disabled,
popover.ringo-notch-popover button.ringo-menu-item:disabled,
.ringo-notch-island popover.ringo-menu-popover button.ringo-menu-item:disabled label,
popover.ringo-notch-popover button.ringo-menu-item:disabled label {{
    color: rgba(255, 255, 255, 0.42);
}}

.ringo-notch-island popover.ringo-menu-popover .ringo-muted,
popover.ringo-notch-popover .ringo-muted {{
    color: rgba(255, 255, 255, 0.68);
    font-size: 12px;
}}

.ringo-notch-island popover.ringo-menu-popover separator.ringo-menu-sep,
popover.ringo-notch-popover separator.ringo-menu-sep {{
    background-color: rgba(255, 255, 255, 0.14);
    min-height: 1px;
    margin: 4px 8px;
}}

.ringo-notch-metric-card {{
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 14px;
    padding: 10px 12px;
}}

.ringo-notch-metric-title {{
    font-size: 11.5px;
    font-weight: 700;
    color: rgba(244, 244, 248, 0.92);
}}

.ringo-notch-metric-sub {{
    font-size: 10.5px;
    font-weight: 600;
    font-feature-settings: "tnum";
    color: rgba(255, 255, 255, 0.58);
}}

.ringo-notch-gauge-val {{
    font-size: 12px;
    font-weight: 800;
    font-feature-settings: "tnum";
    color: #ffffff;
}}

.ringo-notch-island button.ringo-notch-ctrl-tile {{
    background-color: rgba(255, 255, 255, 0.06);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 14px;
    padding: 8px 10px;
    color: rgba(250, 250, 255, 0.94);
}}

.ringo-notch-island button.ringo-notch-ctrl-tile:hover {{
    background-color: rgba(255, 255, 255, 0.11);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.16);
}}

.ringo-notch-island button.ringo-notch-ctrl-tile.active {{
    background-color: {notch_accent_soft};
    background-image: none;
    border: 1px solid {notch_accent};
}}

.ringo-notch-island button.ringo-notch-ctrl-tile.active:hover {{
    background-color: {notch_accent_soft};
    background-image: none;
    border: 1px solid {notch_accent};
}}

.ringo-notch-ctrl-circle {{
    min-width: 32px;
    min-height: 32px;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.11);
    color: rgba(255, 255, 255, 0.86);
    transition: background-color 140ms ease, color 140ms ease;
}}

.ringo-notch-island button.ringo-notch-ctrl-tile.active .ringo-notch-ctrl-circle {{
    background-color: {notch_accent};
    color: {notch_accent_fg};
}}

.ringo-notch-ctrl-title {{
    font-size: 12px;
    font-weight: 700;
    color: rgba(255, 255, 255, 0.95);
}}

.ringo-notch-ctrl-sub {{
    font-size: 10.5px;
    font-weight: 600;
    color: rgba(255, 255, 255, 0.58);
}}

.ringo-notch-island button.ringo-notch-ctrl-tile.active .ringo-notch-ctrl-sub {{
    color: rgba(255, 255, 255, 0.84);
}}

.ringo-notch-ctrl-split {{
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 14px;
    padding: 2px;
    transition: background-color 140ms ease, border-color 140ms ease;
}}

.ringo-notch-ctrl-split:hover {{
    background-color: rgba(255, 255, 255, 0.11);
    border: 1px solid rgba(255, 255, 255, 0.16);
}}

.ringo-notch-ctrl-split.active,
.ringo-notch-ctrl-split.active:hover {{
    background-color: {notch_accent_soft};
    border: 1px solid {notch_accent};
}}

.ringo-notch-ctrl-split.active .ringo-notch-ctrl-circle {{
    background-color: {notch_accent};
    color: {notch_accent_fg};
}}

.ringo-notch-ctrl-split.active .ringo-notch-ctrl-sub {{
    color: rgba(255, 255, 255, 0.84);
}}

.ringo-notch-island button.ringo-notch-ctrl-split-main {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 11px;
    padding: 6px 6px 6px 8px;
    color: rgba(250, 250, 255, 0.94);
}}

.ringo-notch-island button.ringo-notch-ctrl-split-main:hover {{
    background-color: rgba(255, 255, 255, 0.08);
    background-image: none;
}}

.ringo-notch-island button.ringo-notch-ctrl-split-chevron {{
    min-width: 24px;
    padding: 0 4px;
    border-radius: 10px;
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    color: rgba(255, 255, 255, 0.68);
}}

.ringo-notch-island button.ringo-notch-ctrl-split-chevron:hover {{
    background-color: rgba(255, 255, 255, 0.14);
    background-image: none;
    color: #ffffff;
}}

.ringo-notch-slider-pill {{
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 14px;
    padding: 8px 12px;
}}

.ringo-notch-island button.ringo-notch-slider-icon-btn,
.ringo-notch-slider-icon-badge {{
    min-width: 30px;
    min-height: 30px;
    padding: 0;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.10);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.10);
    color: rgba(255, 255, 255, 0.90);
}}

.ringo-notch-island button.ringo-notch-slider-icon-btn:hover {{
    background-color: {notch_accent_soft};
    background-image: none;
    border: 1px solid {notch_accent};
    color: #ffffff;
}}

.ringo-notch-island button.ringo-notch-slider-icon-btn.muted {{
    background-color: rgba(255, 92, 92, 0.24);
    border: 1px solid rgba(255, 92, 92, 0.48);
    color: #ffd3d3;
}}

.ringo-notch-slider-val {{
    min-width: 40px;
    font-size: 11.5px;
    font-weight: 700;
    font-feature-settings: "tnum";
    color: rgba(255, 255, 255, 0.82);
}}

scale.ringo-notch-slider trough {{
    min-height: 18px;
    border-radius: 9px;
    background-color: rgba(255, 255, 255, 0.12);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.10);
    box-shadow: none;
}}

scale.ringo-notch-slider highlight {{
    min-height: 18px;
    border-radius: 9px;
    background-color: {notch_accent};
    background-image: linear-gradient(to bottom, {notch_slider_top}, {notch_slider_bottom});
    border: none;
    border-color: transparent;
    box-shadow: inset 0 1px rgba(255, 255, 255, 0.24);
}}

scale.ringo-notch-slider slider {{
    min-width: 18px;
    min-height: 18px;
    border-radius: 999px;
    background-color: #ffffff;
    background-image: none;
    border: 1px solid rgba(0, 0, 0, 0.18);
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.30);
    margin: -1px;
}}

scale.ringo-notch-slider slider:hover,
scale.ringo-notch-slider slider:active {{
    background-color: #ffffff;
    background-image: none;
    border-color: {notch_slider_hover_border};
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.30), 0 0 0 3px {notch_slider_hover_glow};
}}

.ringo-notch-cc-card {{
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 14px;
    padding: 8px 10px;
}}

.ringo-notch-section-label {{
    font-size: 11px;
    font-weight: 700;
    color: rgba(255, 255, 255, 0.62);
    margin-left: 2px;
}}

.ringo-notch-island button.ringo-notch-app-choice {{
    background-color: rgba(255, 255, 255, 0.05);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 11px;
    padding: 5px 8px;
    color: rgba(244, 244, 248, 0.88);
}}

.ringo-notch-island button.ringo-notch-app-choice:hover {{
    background-color: rgba(255, 255, 255, 0.11);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.16);
    color: #ffffff;
}}

.ringo-notch-island button.ringo-notch-app-choice.active,
.ringo-notch-island button.ringo-notch-app-choice.active:hover {{
    background-color: {notch_accent_soft};
    background-image: none;
    border: 1px solid {notch_accent};
    color: #ffffff;
}}

.ringo-notch-app-circle {{
    min-width: 24px;
    min-height: 24px;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.10);
    color: rgba(255, 255, 255, 0.86);
    transition: background-color 140ms ease, color 140ms ease;
}}

.ringo-notch-island button.ringo-notch-app-choice.active .ringo-notch-app-circle {{
    background-color: {notch_accent};
    color: {notch_accent_fg};
}}

.ringo-notch-app-label {{
    font-size: 11.5px;
    font-weight: 700;
    color: rgba(250, 250, 255, 0.90);
}}

.ringo-notch-island button.ringo-notch-app-choice.active .ringo-notch-app-label {{
    color: #ffffff;
}}

.ringo-notch-np-art {{
    min-width: 34px;
    min-height: 34px;
    border-radius: 9px;
    background-color: rgba(255, 255, 255, 0.09);
    border: 1px solid rgba(255, 255, 255, 0.10);
    color: rgba(255, 255, 255, 0.86);
}}

.ringo-notch-island button.ringo-notch-np-btn {{
    min-width: 28px;
    min-height: 28px;
    padding: 0;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.08);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.08);
    color: rgba(255, 255, 255, 0.92);
}}

.ringo-notch-island button.ringo-notch-np-btn:hover {{
    background-color: {notch_accent_soft};
    background-image: none;
    border: 1px solid {notch_accent};
    color: #ffffff;
}}

/* ---- macOS Liquid Glass Dock (18px squircle radius, 5px bottom edge, 0px outer bottom pad, synced dock-tint-strength) ---- */
.ringo-dock-outer {{
    padding: 12px 14px 0px 14px;
    background: transparent;
}}

.ringo-dock-frame {{
    border-radius: 18px;
    box-shadow: 0 6px 20px rgba(0, 0, 0, 0.22);
    background-color: {dock_bg};
    border: 1px solid {dock_border};
    border-top-color: {dock_rim_top};
    border-bottom-color: {dock_rim_bottom};
}}

.ringo-dock-shell {{
    background: transparent;
    padding: 4px 8px 4px 8px;
}}

.ringo-dock-item.ringo-dock-focused .ringo-dock-dot,
.ringo-dock-dot.ringo-dock-focused {{
    min-width: 6px;
    background-color: {accent};
}}

.ringo-dock-minimized {{
    opacity: 0.92;
    border-radius: 6px;
    background-color: rgba(255, 255, 255, 0.14);
    border: 1px solid {edge};
    padding: 2px;
    min-width: 0px;
    min-height: 0px;
}}

tooltip.background {{
    background-color: {menu_bg};
    color: {fg};
    border-radius: 10px;
    border: 1px solid {edge};
    padding: 4px 10px;
    font-size: 12px;
    font-weight: 600;
    box-shadow: 0 4px 14px rgba(0, 0, 0, 0.26);
}}

@keyframes ringo-dock-bounce {{
    0% {{ transform: translateY(0px) scale(1.0); }}
    22% {{ transform: translateY(-14px) scale(1.10); }}
    46% {{ transform: translateY(0px) scale(0.98); }}
    68% {{ transform: translateY(-9px) scale(1.05); }}
    86% {{ transform: translateY(0px) scale(0.99); }}
    100% {{ transform: translateY(0px) scale(1.0); }}
}}

button.ringo-dock-item,
.ringo-dock-item {{
    background: transparent;
    background-image: none;
    border: none;
    border-radius: 12px;
    padding: 0px;
    margin: 0px;
    min-width: 0px;
    min-height: 0px;
    box-shadow: none;
    transition: transform 90ms cubic-bezier(0.22, 1, 0.36, 1);
}}

button.ringo-dock-item:hover,
button.ringo-dock-item:focus,
.ringo-dock-item:hover {{
    background: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
}}

button.ringo-dock-item:active,
.ringo-dock-item:active {{
    background: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
    transform: scale(0.94);
}}

.ringo-dock-item.ringo-dock-bouncing {{
    animation: ringo-dock-bounce 1050ms cubic-bezier(0.22, 1, 0.36, 1) 1;
}}

.ringo-dock-dot {{
    background-color: {dock_dot};
    border-radius: 99px;
    min-width: 4px;
    min-height: 4px;
    margin-top: 0px;
}}

.ringo-dock-dot-hidden {{
    background-color: transparent;
    min-width: 4px;
    min-height: 4px;
    margin-top: 0px;
}}

.ringo-dock-dot.ringo-dock-dot-compact,
.ringo-dock-dot-hidden.ringo-dock-dot-compact {{
    min-width: 3px;
    min-height: 3px;
}}

.ringo-dock-dot.ringo-dock-focused.ringo-dock-dot-compact {{
    min-width: 5px;
}}

.ringo-dock-dot.ringo-dock-dot-tiny,
.ringo-dock-dot-hidden.ringo-dock-dot-tiny {{
    min-width: 2px;
    min-height: 2px;
}}

.ringo-dock-dot.ringo-dock-focused.ringo-dock-dot-tiny {{
    min-width: 4px;
}}

.ringo-dock-sep {{
    background-color: {dock_sep};
    min-width: 1px;
    margin: 6px 5px;
}}

.ringo-dock-sep.ringo-dock-sep-fixed {{
    margin: 0px;
    min-width: 1px;
}}

/* ---- macOS Control Center (24px floating glass, Bento connectivity card, circular 34px icon badges, 22px sliders) ---- */
.ringo-cc-outer {{
    padding: 4px 10px 18px 10px;
    background: transparent;
}}

.ringo-cc-group {{
    background-color: {tile_bg};
    border-radius: 16px;
    border: 1px solid {tile_border};
    padding: 6px;
}}

.ringo-cc-group-row {{
    background: transparent;
    background-image: none;
    color: {fg};
    border: none;
    border-radius: 12px;
    padding: 5px 6px;
    min-height: 40px;
    box-shadow: none;
    transition: background-color 120ms ease;
}}

.ringo-cc-group-row:hover {{
    background-color: {hover_subtle};
}}

.ringo-cc-group-row.active .ringo-tile-circle {{
    background-color: {light_accent_pill};
    color: {accent_fg};
}}

.ringo-cc-sub-sep {{
    background-color: {tile_border};
    min-height: 1px;
    margin: 4px 2px;
}}

.ringo-cc-frame {{
    background: transparent;
    background-color: transparent;
    border-radius: 24px;
    box-shadow: 0 8px 28px rgba(0, 0, 0, 0.24);
}}

.ringo-popover {{
    background-color: {cc_bg};
    color: {fg};
    border-radius: 24px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 14px;
}}

.ringo-cc-section-title {{
    color: {fg};
    font-size: 12px;
    font-weight: 700;
    margin: 2px 4px 2px 4px;
}}

.ringo-tile {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border-radius: 16px;
    padding: 8px 10px;
    min-height: 48px;
    border: 1px solid {tile_border};
    box-shadow: none;
    transition: background-color 120ms ease;
}}

.ringo-tile:hover {{
    background-color: {tile_hover};
}}

.ringo-tile-circle {{
    background-color: {icon_circle_bg};
    color: {fg};
    border-radius: 999px;
    min-width: 34px;
    min-height: 34px;
}}

.ringo-tile.active .ringo-tile-circle,
.ringo-tile-circle.active {{
    background-color: {light_accent_pill};
    color: {accent_fg};
}}

.ringo-tile-title {{
    font-size: 13px;
    font-weight: 600;
    color: {fg};
}}

.ringo-tile-sub {{
    font-size: 11px;
    color: {fg_muted};
}}

.ringo-cc-appearance {{
    background-color: {tile_bg};
    border-radius: 16px;
    border: 1px solid {tile_border};
    padding: 8px 8px;
}}

.ringo-cc-app-btn {{
    background: transparent;
    background-image: none;
    border: none;
    border-radius: 12px;
    padding: 4px 6px;
    box-shadow: none;
}}

.ringo-cc-app-btn:hover {{
    background-color: {hover_subtle};
}}

.ringo-cc-app-btn.active .ringo-tile-circle {{
    background-color: {light_accent_pill};
    color: {accent_fg};
    box-shadow: 0 0 0 2px {accent_soft};
}}

.ringo-cc-app-label {{
    font-size: 11px;
    font-weight: 500;
    color: {fg_muted};
    margin-top: 3px;
}}

.ringo-cc-slider-card {{
    background-color: {tile_bg};
    border-radius: 16px;
    border: 1px solid {tile_border};
    padding: 8px 12px 10px 12px;
}}

button.ringo-cc-icon-btn {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    color: {fg};
    border: none;
    border-radius: 8px;
    padding: 4px 6px;
    min-width: 28px;
    min-height: 28px;
    box-shadow: none;
    outline: none;
    transition: background-color 120ms ease, color 120ms ease;
}}

button.ringo-cc-icon-btn:hover {{
    background-color: {hover_subtle};
    background-image: none;
    border: none;
    box-shadow: none;
}}

button.ringo-cc-icon-btn:active,
button.ringo-cc-icon-btn:checked {{
    background-color: {tile_hover};
    background-image: none;
    border: none;
    box-shadow: none;
}}

button.ringo-cc-icon-btn:focus,
button.ringo-cc-icon-btn:focus-visible {{
    background-image: none;
    border: none;
    box-shadow: none;
    outline: none;
}}

scale.ringo-mac-slider trough {{
    min-height: 22px;
    border-radius: 11px;
    background-color: {slider_track};
    background-image: none;
    border: 1px solid {tile_border};
    box-shadow: none;
}}

scale.ringo-mac-slider highlight {{
    min-height: 22px;
    border-radius: 11px;
    background-color: {light_accent_pill};
    background-image: linear-gradient(to bottom, {slider_fill_top}, {slider_fill_bottom});
    border: none;
    border-color: transparent;
    box-shadow: inset 0 1px {slider_fill_highlight};
}}

scale.ringo-mac-slider slider {{
    min-width: 22px;
    min-height: 22px;
    border-radius: 999px;
    background-color: {slider_knob};
    background-image: none;
    border: 1px solid rgba(0, 0, 0, 0.12);
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.22);
    margin: -1px;
}}

scale.ringo-mac-slider slider:hover,
scale.ringo-mac-slider slider:active {{
    background-color: {slider_knob};
    background-image: none;
    border-color: {slider_hover_border};
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.22), 0 0 0 3px {slider_hover_glow};
}}

/* ---- macOS Notification Center (transparent column, floating 24px cards) ---- */
.ringo-nc-column {{
    background: transparent;
    padding: 4px 10px 18px 10px;
}}

.ringo-nc-card-frame {{
    background: transparent;
    background-color: transparent;
    border-radius: 24px;
    box-shadow: 0 4px 12px rgba(0, 0, 0, 0.16);
}}

.ringo-nc-card {{
    background-color: {nc_bg};
    color: {fg};
    border-radius: 24px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 12px 14px;
}}

.ringo-nc-clear-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 3px 11px;
    font-size: 11px;
    font-weight: 600;
    box-shadow: none;
}}

.ringo-nc-clear-btn:hover {{
    background-color: {tile_hover};
}}

.ringo-muted {{
    color: {fg_muted};
    font-size: 12px;
}}

/* ---- macOS OSD (top-right pill 10px below menu bar, 12px from right edge) ---- */
.ringo-osd-outer {{
    padding: 4px 10px 14px 10px;
}}

.ringo-osd-frame {{
    background: transparent;
    background-color: transparent;
    border-radius: 16px;
    box-shadow: 0 6px 18px rgba(0, 0, 0, 0.22);
}}

.ringo-osd {{
    background-color: {osd_bg};
    color: {fg};
    border-radius: 16px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 10px 14px;
    min-width: 244px;
}}

.ringo-osd-value {{
    font-size: 13px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
}}

progressbar.ringo-osd-bar trough {{
    min-height: 7px;
    border-radius: 999px;
    background-color: {osd_track};
    background-image: none;
    border: none;
    box-shadow: none;
}}

progressbar.ringo-osd-bar progress {{
    min-height: 7px;
    border-radius: 999px;
    background-color: {fg};
    background-image: none;
    border: none;
    border-color: transparent;
    box-shadow: none;
}}

progressbar.ringo-osd-bar.ringo-osd-overamp progress {{
    background-color: {warn_color};
    background-image: none;
}}

/* ---- Modal Dialogs (Polkit, EndSession, Force Quit) ---- */
.ringo-dialog {{
    background-color: {dialog_bg};
    color: {fg};
    border-radius: 24px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 20px 24px;
    box-shadow: 0 18px 48px rgba(0, 0, 0, 0.36);
}}

.ringo-accent-btn {{
    background-color: {light_accent_pill};
    background-image: none;
    color: {accent_fg};
    border: none;
    border-radius: 10px;
    padding: 6px 16px;
    font-weight: 600;
    box-shadow: none;
}}

/* ---- macOS Desktop Widgets (`stylesheet-widgets.css` + `glass.js` exact parity) ---- */
.ringo-widget-frame {{
    background: transparent;
    background-color: transparent;
    border-radius: 24px;
    box-shadow: 0 4px 12px rgba(0, 0, 0, 0.16);
    transition: box-shadow 180ms cubic-bezier(0.22, 1.0, 0.36, 1.0);
}}

.ringo-widget-card {{
    background-color: {widget_bg};
    color: {fg};
    border-radius: 24px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 14px;
    transition: opacity 220ms ease, border-color 180ms ease;
}}

.ringo-widget-card.subdued {{
    opacity: 0.44;
}}

.ringo-widget-frame.dragging {{
    box-shadow: 0 14px 36px rgba(0, 0, 0, 0.36);
}}

.ringo-widget-frame.resizing {{
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.30);
}}

.ringo-widget-card.dragging,
.ringo-widget-card.subdued.dragging,
.ringo-widget-card.resizing,
.ringo-widget-card.subdued.resizing {{
    opacity: 1.0;
    border-color: {light_accent_pill};
}}

.ringo-widget-check {{
    font-size: 12px;
    color: {fg};
}}

.ringo-widget-check.done {{
    color: {fg_faint};
    text-decoration: line-through;
}}

.ringo-stock-header {{
    margin-bottom: 2px;
}}

button.ringo-stock-live-btn {{
    background: transparent;
    background-image: none;
    border: none;
    border-radius: 6px;
    padding: 1px 5px;
    min-height: 0;
    min-width: 0;
    box-shadow: none;
    color: {fg_muted};
}}

button.ringo-stock-live-btn:hover {{
    background-color: {hover_subtle};
    color: {fg};
}}

.ringo-stock-live-dot {{
    min-width: 6px;
    min-height: 6px;
    border-radius: 999px;
    background-color: {fg_faint};
}}

.ringo-stock-live-dot.live {{
    background-color: #30d158;
}}

.ringo-stock-live-dot.syncing {{
    background-color: {warn_color};
}}

.ringo-stock-live-dot.offline {{
    background-color: #ff453a;
}}

.ringo-stock-live-time {{
    font-size: 9.5px;
    font-weight: 600;
    font-feature-settings: "tnum";
    color: {fg_muted};
}}

.ringo-stock-row {{
    min-height: 28px;
}}

.ringo-stock-name {{
    font-size: 11.5px;
    font-weight: 700;
    color: {fg};
}}

.ringo-stock-sub {{
    font-size: 9.5px;
    font-weight: 500;
    color: {fg_muted};
}}

.ringo-stock-price {{
    font-size: 11px;
    font-weight: 700;
    font-feature-settings: "tnum";
    color: {fg};
}}

.ringo-stock-price.tick-up {{
    color: #30d158;
}}

.ringo-stock-price.tick-down {{
    color: #ff453a;
}}

.ringo-stock-up {{
    color: #30d158;
    font-size: 10px;
    font-weight: 700;
    font-feature-settings: "tnum";
}}

.ringo-stock-down {{
    color: #ff453a;
    font-size: 10px;
    font-weight: 700;
    font-feature-settings: "tnum";
}}

.ringo-stock-flat {{
    color: {fg_muted};
    font-size: 10px;
    font-weight: 700;
    font-feature-settings: "tnum";
}}

.ringo-aiq-header {{
    margin-bottom: 1px;
}}

.ringo-aiq-row {{
    min-height: 22px;
}}

.ringo-aiq-item {{
    background-color: {tile_bg};
    border: 1px solid {tile_border};
    border-radius: 10px;
    padding: 4px 8px;
}}

.ringo-aiq-item.dense {{
    padding: 3px 7px;
}}

.ringo-aiq-dot {{
    min-width: 7px;
    min-height: 7px;
    border-radius: 999px;
    background-color: {accent};
}}

.ringo-aiq-dot.agy-gem {{
    background-color: #4c8df6;
}}

.ringo-aiq-dot.agy-3p {{
    background-color: #a371f7;
}}

.ringo-aiq-dot.codex {{
    background-color: #30d158;
}}

.ringo-aiq-dot.claude {{
    background-color: #e67e3b;
}}

.ringo-aiq-dot.opencode {{
    background-color: {light_accent_pill};
}}

.ringo-aiq-name {{
    font-size: 11px;
    font-weight: 700;
    color: {fg};
}}

.ringo-aiq-name.small {{
    font-size: 10.5px;
}}

.ringo-aiq-sub {{
    font-size: 9.5px;
    font-weight: 500;
    color: {fg_muted};
}}

.ringo-aiq-bucket-lbl {{
    font-size: 9.5px;
    font-weight: 600;
    color: {fg_muted};
}}

.ringo-aiq-tag {{
    font-size: 9px;
    font-weight: 700;
    font-feature-settings: "tnum";
    color: {fg_muted};
    background-color: {tile_bg};
    border: 1px solid {tile_border};
    border-radius: 5px;
    padding: 0 4px;
}}

.ringo-aiq-tag.warn {{
    color: {warn_color};
}}

.ringo-aiq-tag.crit {{
    color: #ff453a;
}}

.ringo-aiq-reset {{
    font-size: 9.5px;
    font-weight: 600;
    font-feature-settings: "tnum";
    color: {fg_muted};
}}

.ringo-aiq-pct {{
    font-size: 11px;
    font-weight: 800;
    font-feature-settings: "tnum";
    color: {fg};
}}

.ringo-aiq-pct.ok {{
    color: #30d158;
}}

.ringo-aiq-pct.warn {{
    color: {warn_color};
}}

.ringo-aiq-pct.crit {{
    color: #ff453a;
}}

.ringo-aiq-pct.unlimited {{
    color: {light_accent_pill};
}}

.ringo-aiq-status-pill {{
    font-size: 9px;
    font-weight: 700;
    color: {fg_muted};
    background-color: {tile_bg};
    border: 1px solid {tile_border};
    border-radius: 6px;
    padding: 1px 5px;
}}

.ringo-aiq-status-pill.warn {{
    color: {warn_color};
}}

.ringo-aiq-status-pill.crit {{
    color: #ff453a;
}}

.ringo-widget-screen-time.st-small {{
    padding: 9px 10px;
}}

.ringo-widget-screen-time.st-medium {{
    padding: 10px 12px;
}}

.ringo-widget-screen-time.st-large {{
    padding: 11px 13px;
}}

.ringo-st-header {{
    margin-bottom: 1px;
}}

.ringo-st-live-dot {{
    min-width: 6px;
    min-height: 6px;
    border-radius: 999px;
    background-color: {fg_muted};
    opacity: 0.45;
}}

.ringo-st-live-dot.active {{
    background-color: #30d158;
    opacity: 1.0;
}}

.ringo-st-live-dot.idle {{
    background-color: {fg_muted};
    opacity: 0.45;
}}

button.ringo-st-open-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg_muted};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 0 6px;
    min-height: 18px;
    font-size: 9.5px;
    font-weight: 600;
    box-shadow: none;
}}

button.ringo-st-open-btn:hover {{
    background-color: {tile_hover};
    color: {fg};
}}

.ringo-st-total-sm {{
    font-size: 14px;
    font-weight: 800;
    font-feature-settings: "tnum";
    color: {fg};
}}

.ringo-st-total-med {{
    font-size: 16px;
    font-weight: 800;
    font-feature-settings: "tnum";
    color: {fg};
}}

.ringo-st-total-lg {{
    font-size: 20px;
    font-weight: 800;
    font-feature-settings: "tnum";
    color: {fg};
}}

.ringo-st-active-lbl {{
    font-size: 9.5px;
    font-weight: 500;
    font-feature-settings: "tnum";
    color: {fg_muted};
}}

.ringo-st-app-row {{
    padding: 1px 0;
}}

.ringo-st-app-name {{
    font-size: 10.5px;
    font-weight: 600;
    color: {fg};
}}

.ringo-st-app-time {{
    font-size: 9.5px;
    font-weight: 600;
    font-feature-settings: "tnum";
    color: {fg_muted};
}}

.ringo-st-app-time.is-active {{
    color: #30d158;
    font-weight: 700;
}}

.ringo-st-empty {{
    font-size: 10px;
    color: {fg_muted};
}}

.ringo-nc-search-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg_muted};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 6px 12px;
    box-shadow: none;
}}

.ringo-nc-search-btn:hover {{
    background-color: {tile_hover};
    color: {fg};
}}

.ringo-nc-fav-btn {{
    background: transparent;
    background-image: none;
    border: none;
    border-radius: 12px;
    padding: 4px;
    box-shadow: none;
}}

.ringo-nc-fav-btn:hover {{
    background-color: {tile_hover};
}}

.ringo-nc-app-name {{
    font-size: 11px;
    font-weight: 700;
    color: {fg_muted};
}}

.ringo-nc-time {{
    font-size: 10px;
    color: {fg_faint};
    font-feature-settings: "tnum";
}}

.ringo-widget-calendar {{
    background-color: {cal_bg};
    padding: 8px 10px;
}}

.ringo-widget-calendar .ringo-widget-cal-title,
.ringo-nc-calendar-card .ringo-widget-cal-title {{
    color: {cal_title_fg};
    font-size: 11px;
    font-weight: 700;
    padding: 0;
    min-height: 0;
    background: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
}}

.ringo-cal-header {{
    min-height: 18px;
}}

button.ringo-cal-nav-btn,
button.ringo-cal-today-btn {{
    min-width: 18px;
    min-height: 16px;
    padding: 1px 5px;
    border-radius: 6px;
    font-size: 10px;
    font-weight: 700;
    color: {cal_title_fg};
    background: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
}}

button.ringo-cal-nav-btn:hover,
button.ringo-cal-today-btn:hover {{
    background-color: {hover_subtle};
}}

button.ringo-cal-day-btn {{
    min-width: 17px;
    min-height: 15px;
    padding: 0;
    margin: 0;
    border-radius: 999px;
    font-size: 10px;
    font-weight: 500;
    font-feature-settings: "tnum";
    color: {fg};
    background: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
}}

.ringo-widget-cal-small .ringo-widget-weekday {{
    font-size: 9px;
    min-width: 16px;
    min-height: 0;
    padding: 0;
}}

.ringo-widget-cal-small button.ringo-cal-day-btn {{
    min-width: 16px;
    min-height: 14px;
    font-size: 9.5px;
}}

.ringo-widget-cal-large button.ringo-cal-day-btn {{
    min-width: 22px;
    min-height: 19px;
    font-size: 11px;
}}

button.ringo-cal-day-btn.sunday,
.ringo-widget-weekday.sunday {{
    color: #e03e52;
}}

button.ringo-cal-day-btn.saturday,
.ringo-widget-weekday.saturday {{
    color: {light_accent_pill};
}}

button.ringo-cal-day-btn:hover {{
    background-color: {hover_subtle};
}}

button.ringo-cal-day-btn.selected {{
    background-color: {accent_soft};
    color: {fg};
    font-weight: 700;
}}

button.ringo-cal-day-btn.today,
button.ringo-cal-day-btn.today.sunday,
button.ringo-cal-day-btn.today.saturday {{
    background-color: #be2540;
    color: #ffffff;
    font-weight: 700;
}}

button.ringo-cal-day-btn.today.selected {{
    background-color: #be2540;
    color: #ffffff;
    box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.72);
}}

.ringo-cal-divider {{
    background-color: {we_sep};
}}

.ringo-cal-section-hdr {{
    font-size: 10px;
    font-weight: 700;
    color: {cal_title_fg};
}}

button.ringo-cal-event-row {{
    min-width: 0;
    min-height: 20px;
    padding: 2px 4px;
    border-radius: 7px;
    background: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
}}

button.ringo-cal-event-row:hover {{
    background-color: {hover_subtle};
}}

button.ringo-cal-event-row.ongoing {{
    background-color: {accent_soft};
}}

button.ringo-cal-event-row.past {{
    opacity: 0.56;
}}

.ringo-cal-event-time {{
    font-size: 9.5px;
    font-weight: 600;
    font-feature-settings: "tnum";
    color: {fg_muted};
}}

.ringo-cal-event-title {{
    font-size: 10.5px;
    font-weight: 600;
    color: {fg};
}}

.ringo-cal-event-loc {{
    font-size: 9.5px;
    color: {fg_faint};
}}

button.ringo-cal-small-strip {{
    min-width: 0;
    min-height: 18px;
    padding: 2px 5px;
    border-radius: 7px;
    background-color: {tile_bg};
    background-image: none;
    border: 1px solid {tile_border};
    box-shadow: none;
}}

button.ringo-cal-small-strip:hover {{
    background-color: {tile_hover};
}}

.ringo-cal-small-strip-lbl {{
    font-size: 9.5px;
    font-weight: 600;
    color: {fg};
}}

.ringo-cal-status-lbl {{
    font-size: 10px;
    color: {fg_muted};
}}

button.ringo-cal-action-btn {{
    min-width: 0;
    min-height: 20px;
    padding: 2px 8px;
    border-radius: 7px;
    font-size: 10px;
    font-weight: 700;
    color: {accent_fg};
    background-color: {light_accent_pill};
    background-image: none;
    border: none;
    box-shadow: none;
}}

.ringo-cal-hero-day {{
    font-size: 28px;
    font-weight: 700;
    line-height: 1.0;
    font-feature-settings: "tnum";
    color: {cal_title_fg};
}}

.ringo-cal-hero-meta {{
    font-size: 11px;
    font-weight: 600;
    color: {fg};
}}

.ringo-cal-count-badge {{
    font-size: 9.5px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: 999px;
    background-color: {accent_soft};
    color: {fg};
}}

.ringo-widget-weather {{
    background-color: {weather_bg};
    color: #ffffff;
}}

.ringo-widget-weather .ringo-widget-title,
.ringo-widget-weather .ringo-widget-value,
.ringo-widget-weather .ringo-widget-caption,
.ringo-widget-weather image {{
    color: #ffffff;
}}

.ringo-widget-title {{
    font-size: 11px;
    font-weight: 700;
    color: {fg};
}}

.ringo-widget-caption {{
    font-size: 11px;
    color: {fg_muted};
}}

.ringo-widget-clock-date {{
    font-size: 11px;
    font-weight: 600;
    color: {fg_muted};
}}

.ringo-widget-value {{
    font-size: 40px;
    font-weight: 500;
    font-feature-settings: "tnum";
    color: {fg};
}}

.ringo-widget-world-city {{
    font-size: 12px;
    font-weight: 600;
    color: {fg_muted};
}}

.ringo-widget-world-time {{
    font-size: 22px;
    font-weight: 500;
    font-feature-settings: "tnum";
    color: {fg};
}}

.ringo-widget-weekday {{
    font-size: 10px;
    font-weight: 600;
    min-width: 17px;
    color: {fg_muted};
}}

.ringo-widget-day {{
    font-size: 11px;
    min-width: 17px;
    min-height: 17px;
    border-radius: 999px;
    color: {fg};
}}

.ringo-widget-day-today {{
    background-color: #be2540;
    color: #ffffff;
    font-weight: 700;
    border-radius: 999px;
}}

/* ---- Mac OS 9 Platinum & Classic Pixel-Art Desktop Widgets (strictly scoped to .pixel-art) ---- */
.ringo-widget-frame.pixel-art {{
    border-radius: 0;
    box-shadow: none;
}}

.ringo-widget-frame.pixel-art.subdued {{
    opacity: 0.56;
}}

.ringo-widget-frame.pixel-art.dragging,
.ringo-widget-frame.pixel-art.subdued.dragging,
.ringo-widget-frame.pixel-art.resizing,
.ringo-widget-frame.pixel-art.subdued.resizing {{
    opacity: 1.0;
    box-shadow: none;
}}

.ringo-widget-card.pixel-art {{
    background-color: transparent;
    border: none;
    border-radius: 0;
    padding: 4px 14px 12px 10px;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art.subdued {{
    opacity: 1.0;
}}

.ringo-widget-card.pixel-art.dragging,
.ringo-widget-card.pixel-art.subdued.dragging,
.ringo-widget-card.pixel-art.resizing,
.ringo-widget-card.pixel-art.subdued.resizing {{
    border: none;
    opacity: 1.0;
}}

/* Centered Mac OS 9 Charcoal titlebar plate interrupting Platinum pinstripes */
.ringo-widget-card.pixel-art > .ringo-widget-title {{
    min-height: 18px;
    margin: 0 18px 8px 18px;
    padding: 1px 7px;
    background-color: {mac9_title_plate};
    color: {pixel_fg};
    font-family: "Geist", "IBM Plex Sans JP", "Noto Sans CJK JP", sans-serif;
    font-size: 11px;
    font-weight: 800;
    letter-spacing: 0.2px;
}}

/* Mac OS 9 Stickies Note (Reminders) */
.ringo-widget-card.pixel-art.ringo-widget-reminders {{
    padding: 2px 14px 10px 10px;
    color: {mac9_stickies_fg};
}}

.ringo-widget-card.pixel-art.ringo-widget-reminders > .ringo-widget-title {{
    min-height: 16px;
    margin: 0 18px 6px 18px;
    padding: 0 6px;
    background-color: {mac9_stickies_plate};
    color: {mac9_stickies_fg};
}}

.ringo-widget-card.pixel-art.ringo-widget-reminders .ringo-widget-check {{
    color: {mac9_stickies_fg};
}}

.ringo-widget-card.pixel-art.ringo-widget-reminders .ringo-widget-check.done {{
    color: {mac9_stickies_muted};
}}

/* Mac OS 9 Floating Utility Palettes (Windoids) — clear 16px top titlebar */
.ringo-widget-card.pixel-art.ringo-widget-stocks,
.ringo-widget-card.pixel-art.ringo-widget-ai-quota,
.ringo-widget-card.pixel-art.ringo-widget-screen-time {{
    padding: 20px 14px 12px 10px;
}}

/* Mac OS 9 Date Book Calendar Window */
.ringo-widget-card.pixel-art.ringo-widget-calendar {{
    background-color: transparent;
    padding: 4px 12px 8px 10px;
}}

.ringo-widget-card.pixel-art.ringo-widget-calendar .ringo-cal-header {{
    margin-left: 14px;
    margin-right: 16px;
}}

.ringo-widget-card.pixel-art.ringo-widget-calendar .ringo-widget-cal-title {{
    background-color: {mac9_cal_plate};
    color: #ffffff;
    font-family: "Geist", "IBM Plex Sans JP", "Noto Sans CJK JP", sans-serif;
    font-size: 11px;
    font-weight: 800;
    letter-spacing: 0.2px;
    text-shadow: 1px 1px 0 rgba(0, 0, 0, 0.35);
    padding: 1px 6px;
    min-height: 18px;
    margin-bottom: 6px;
    border-radius: 0;
}}

.ringo-widget-card.pixel-art.ringo-widget-calendar .ringo-cal-header button.ringo-cal-nav-btn,
.ringo-widget-card.pixel-art.ringo-widget-calendar .ringo-cal-header button.ringo-cal-today-btn {{
    background-color: {mac9_cal_plate};
    color: #ffffff;
    font-family: "Fira Mono", monospace;
    font-weight: 800;
    border-radius: 0;
    min-height: 18px;
    margin-bottom: 6px;
}}

.ringo-widget-card.pixel-art.ringo-widget-calendar .ringo-cal-header button.ringo-cal-nav-btn:hover,
.ringo-widget-card.pixel-art.ringo-widget-calendar .ringo-cal-header button.ringo-cal-today-btn:hover {{
    background-color: rgba(255, 255, 255, 0.24);
}}

.ringo-widget-card.pixel-art button.ringo-cal-day-btn {{
    font-family: "Fira Mono", monospace;
    border-radius: 0;
    color: {pixel_fg};
    font-weight: 700;
}}

.ringo-widget-card.pixel-art button.ringo-cal-day-btn.sunday {{
    color: #d62839;
}}

.ringo-widget-card.pixel-art button.ringo-cal-day-btn.saturday {{
    color: {pixel_accent_fg};
}}

.ringo-widget-card.pixel-art button.ringo-cal-day-btn.selected {{
    background-color: {accent_soft};
    border: 1px solid {pixel_border};
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art button.ringo-cal-day-btn.today,
.ringo-widget-card.pixel-art button.ringo-cal-day-btn.today.sunday,
.ringo-widget-card.pixel-art button.ringo-cal-day-btn.today.saturday {{
    background-color: #be2540;
    color: #ffffff;
    border-radius: 0;
    border: 1px solid {pixel_border};
    box-shadow: inset 1px 1px 0 rgba(255, 255, 255, 0.45), 2px 2px 0 rgba(0, 0, 0, 0.28);
}}

.ringo-widget-card.pixel-art button.ringo-cal-day-btn.today.selected {{
    border: 1px solid #ffffff;
}}

.ringo-widget-card.pixel-art .ringo-cal-divider {{
    background-color: {pixel_border};
}}

.ringo-widget-card.pixel-art .ringo-cal-section-hdr {{
    color: {pixel_accent_fg};
    font-family: "Fira Mono", monospace;
}}

.ringo-widget-card.pixel-art button.ringo-cal-event-row {{
    border-radius: 0;
}}

.ringo-widget-card.pixel-art .ringo-cal-event-time {{
    font-family: "Fira Mono", monospace;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-cal-event-title {{
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-cal-event-loc {{
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art button.ringo-cal-small-strip {{
    border-radius: 0;
    border: 2px solid {pixel_border};
    background-color: {mac9_btn_bg};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
}}

.ringo-widget-card.pixel-art .ringo-cal-small-strip-lbl {{
    color: {pixel_fg};
    font-family: "Fira Mono", monospace;
}}

.ringo-widget-card.pixel-art .ringo-cal-status-lbl {{
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art button.ringo-cal-action-btn {{
    border-radius: 0;
    border: 2px solid {pixel_border};
    background-color: {mac9_btn_bg};
    color: {pixel_fg};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
    font-family: "Fira Mono", monospace;
}}

.ringo-widget-card.pixel-art .ringo-cal-hero-day {{
    font-family: "Fira Mono", monospace;
    color: {pixel_accent_fg};
}}

.ringo-widget-card.pixel-art .ringo-cal-hero-meta {{
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-cal-count-badge {{
    border-radius: 0;
    border: 1px solid {pixel_border};
    background-color: {mac9_btn_bg};
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art.ringo-widget-weather {{
    background-color: transparent;
    color: #ffffff;
}}

.ringo-widget-card.pixel-art.ringo-widget-weather > .ringo-widget-title {{
    background-color: {mac9_title_plate};
    color: {pixel_fg};
    text-shadow: none;
}}

.ringo-widget-card.pixel-art.ringo-widget-weather .ringo-widget-value {{
    color: #ffffff;
    text-shadow: 2px 2px 0 rgba(10, 16, 36, 0.72);
}}

.ringo-widget-card.pixel-art.ringo-widget-weather .ringo-widget-caption {{
    color: #ffffff;
    text-shadow: 1px 1px 0 rgba(10, 16, 36, 0.65);
}}

.ringo-widget-card.pixel-art.ringo-widget-photos {{
    padding: 4px 12px 12px 8px;
}}

.ringo-widget-card.ringo-widget-photos:not(.pixel-art) .ringo-pv-photo-art {{
    border-radius: 10px;
}}

.ringo-widget-card.pixel-art.ringo-widget-photos picture,
.ringo-widget-card.pixel-art.ringo-widget-photos .ringo-pv-photo-art {{
    margin-top: 26px;
    border: 2px solid {pixel_border};
    border-radius: 0;
}}

.ringo-widget-card.pixel-art .ringo-widget-title {{
    font-size: 11px;
    font-weight: 800;
    letter-spacing: 0.4px;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-widget-caption,
.ringo-widget-card.pixel-art .ringo-widget-world-city {{
    color: {pixel_fg_muted};
    font-weight: 700;
}}

.ringo-widget-card.pixel-art .ringo-widget-clock-date {{
    font-family: "Fira Mono", monospace;
    font-size: 10.5px;
    font-weight: 700;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-widget-value {{
    font-family: "Fira Mono", monospace;
    font-size: 36px;
    font-weight: 800;
    letter-spacing: -1px;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-widget-world-time {{
    font-family: "Fira Mono", monospace;
    font-size: 20px;
    font-weight: 800;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-widget-weekday {{
    font-size: 9.5px;
    font-weight: 800;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-widget-day {{
    font-family: "Fira Mono", monospace;
    font-size: 10.5px;
    font-weight: 700;
    border-radius: 0;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-widget-day-today {{
    background-color: #be2540;
    color: #ffffff;
    border-radius: 0;
    box-shadow: 2px 2px 0 rgba(0, 0, 0, 0.28);
}}

.ringo-widget-card.pixel-art .ringo-widget-check {{
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-widget-check check {{
    border-radius: 0;
    border: 2px solid {pixel_border};
    background-color: {pixel_entry_bg};
    box-shadow: inset 1px 1px 0 {mac9_well_inset_shade}, inset -1px -1px 0 {mac9_well_inset_hi};
}}

.ringo-widget-card.pixel-art entry {{
    border-radius: 0;
    border: 2px solid {pixel_border};
    background-color: {pixel_entry_bg};
    box-shadow: inset 1px 1px 0 {mac9_well_inset_shade}, inset -1px -1px 0 {mac9_well_inset_hi};
    color: {pixel_fg};
    font-size: 11px;
    min-height: 22px;
    padding: 2px 6px;
}}

.ringo-widget-card.pixel-art button.ringo-stock-live-btn {{
    border-radius: 0;
    padding: 1px 4px;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art button.ringo-stock-live-btn:hover {{
    background-color: {mac9_btn_bg};
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-stock-live-dot {{
    border-radius: 0;
    min-width: 6px;
    min-height: 6px;
}}

.ringo-widget-card.pixel-art .ringo-stock-live-time {{
    font-family: "Fira Mono", monospace;
    font-size: 9px;
    font-weight: 700;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-stock-name {{
    color: {pixel_fg};
    font-size: 11px;
    font-weight: 800;
}}

.ringo-widget-card.pixel-art .ringo-stock-sub {{
    font-family: "Fira Mono", monospace;
    font-size: 9px;
    font-weight: 700;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-stock-price {{
    font-family: "Fira Mono", monospace;
    font-size: 10.5px;
    font-weight: 800;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-stock-price.tick-up {{
    color: #24a848;
}}

.ringo-widget-card.pixel-art .ringo-stock-price.tick-down {{
    color: #e0362e;
}}

.ringo-widget-card.pixel-art .ringo-stock-up,
.ringo-widget-card.pixel-art .ringo-stock-down,
.ringo-widget-card.pixel-art .ringo-stock-flat {{
    font-family: "Fira Mono", monospace;
    font-size: 10px;
    font-weight: 800;
}}

.ringo-widget-card.pixel-art .ringo-stock-flat {{
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-aiq-item {{
    background-color: {pixel_entry_bg};
    border: 2px solid {pixel_border};
    box-shadow: inset 1px 1px 0 {mac9_well_inset_shade}, inset -1px -1px 0 {mac9_well_inset_hi};
    border-radius: 0;
    padding: 3px 6px;
}}

.ringo-widget-card.pixel-art .ringo-aiq-item.dense {{
    padding: 2px 6px;
}}

.ringo-widget-card.pixel-art .ringo-aiq-name {{
    color: {pixel_fg};
    font-size: 10.5px;
    font-weight: 800;
}}

.ringo-widget-card.pixel-art .ringo-aiq-name.small {{
    font-size: 10px;
}}

.ringo-widget-card.pixel-art .ringo-aiq-sub,
.ringo-widget-card.pixel-art .ringo-aiq-bucket-lbl {{
    font-family: "Fira Mono", monospace;
    font-size: 9px;
    font-weight: 700;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-aiq-tag,
.ringo-widget-card.pixel-art .ringo-aiq-status-pill {{
    font-family: "Fira Mono", monospace;
    font-size: 8.5px;
    font-weight: 800;
    border-radius: 0;
    border: 1px solid {pixel_border};
    background-color: {mac9_btn_bg};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-aiq-tag.warn,
.ringo-widget-card.pixel-art .ringo-aiq-status-pill.warn,
.ringo-widget-card.pixel-art .ringo-aiq-pct.warn {{
    color: {warn_color};
}}

.ringo-widget-card.pixel-art .ringo-aiq-tag.crit,
.ringo-widget-card.pixel-art .ringo-aiq-status-pill.crit,
.ringo-widget-card.pixel-art .ringo-aiq-pct.crit {{
    color: #e0362e;
}}

.ringo-widget-card.pixel-art .ringo-aiq-reset {{
    font-family: "Fira Mono", monospace;
    font-size: 9px;
    font-weight: 700;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-aiq-pct {{
    font-family: "Fira Mono", monospace;
    font-size: 10.5px;
    font-weight: 800;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-aiq-pct.ok {{
    color: #24a848;
}}

.ringo-widget-card.pixel-art .ringo-aiq-pct.unlimited {{
    color: {pixel_accent_fg};
}}

.ringo-widget-card.pixel-art .ringo-st-live-dot {{
    border-radius: 0;
}}

.ringo-widget-card.pixel-art button.ringo-st-open-btn {{
    font-family: "Fira Mono", monospace;
    font-size: 9px;
    font-weight: 800;
    border-radius: 0;
    border: 1px solid {pixel_border};
    background-color: {mac9_btn_bg};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art button.ringo-st-open-btn:hover {{
    background-color: {light_accent_pill};
    color: {mac9_button_fg};
}}

.ringo-widget-card.pixel-art .ringo-st-total-sm,
.ringo-widget-card.pixel-art .ringo-st-total-med,
.ringo-widget-card.pixel-art .ringo-st-total-lg {{
    font-family: "Fira Mono", monospace;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art .ringo-st-active-lbl,
.ringo-widget-card.pixel-art .ringo-st-app-time,
.ringo-widget-card.pixel-art .ringo-st-empty {{
    font-family: "Fira Mono", monospace;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-st-app-name {{
    color: {pixel_fg};
    font-weight: 800;
}}

.ringo-widget-card.pixel-art .ringo-st-app-time.is-active {{
    color: #2ecc5c;
}}

/* ---- macOS Desktop Context Menu (Liquid Glass Overlay + Cascading Submenus) ---- */
window.ringo-ctx-backdrop,
window.ringo-ctx-backdrop:backdrop {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 0;
    box-shadow: none;
}}

.ringo-ctx-frame {{
    background: transparent;
    background-color: transparent;
    border-radius: 12px;
    box-shadow: 0 10px 30px rgba(0, 0, 0, 0.28);
}}

.ringo-ctx-menu {{
    background-color: {menu_bg};
    color: {fg};
    border-radius: 12px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 5px;
}}

.ringo-ctx-item {{
    background: transparent;
    background-image: none;
    border: none;
    border-radius: 7px;
    color: {fg};
    padding: 4px 8px;
    min-height: 24px;
    font-size: 13px;
    font-weight: 400;
    box-shadow: none;
    transition: background-color 90ms ease;
}}

.ringo-ctx-item:hover,
.ringo-ctx-item.submenu-open {{
    background-color: {light_accent_pill};
    color: {accent_fg};
}}

.ringo-ctx-item:hover .ringo-menu-shortcut,
.ringo-ctx-item:hover .ringo-ctx-chevron,
.ringo-ctx-item:hover .ringo-ctx-check,
.ringo-ctx-item.submenu-open .ringo-ctx-chevron {{
    color: {accent_fg};
}}

.ringo-ctx-item.destructive {{
    color: #ff453a;
}}

.ringo-ctx-item.destructive:hover {{
    background-color: #ff453a;
    color: #ffffff;
}}

.ringo-ctx-item.disabled,
.ringo-ctx-item:disabled {{
    color: {fg_faint};
    opacity: 0.6;
}}

.ringo-ctx-check {{
    font-size: 12px;
    font-weight: 700;
    color: {fg};
}}

.ringo-ctx-chevron {{
    font-size: 11px;
    color: {fg_muted};
    margin-left: 12px;
}}

/* ---- macOS Desktop Floating Panels (View Options / Widget Editor) ---- */
.ringo-desktop-panel-frame {{
    background: transparent;
    background-color: transparent;
    border-radius: 20px;
    box-shadow: 0 12px 36px rgba(0, 0, 0, 0.28);
}}

.ringo-desktop-panel {{
    background-color: {cc_bg};
    color: {fg};
    border-radius: 20px;
    border: 1px solid {edge};
    border-top-color: {rim_top};
    border-bottom-color: {rim_bottom};
    padding: 16px;
}}

window.ringo-widget-editor-window,
window.ringo-widget-editor-window:backdrop,
window.ringo-widget-editor-window windowhandle {{
    background: transparent;
    background-color: transparent;
    background-image: none;
    box-shadow: none;
}}

.ringo-widget-editor-outer {{
    padding: 10px 14px 16px 14px;
    background: transparent;
}}

.ringo-widget-editor-panel {{
    background-color: {widget_editor_bg};
    padding: 0;
}}

.ringo-widget-editor-header {{
    padding: 12px 18px;
}}

.ringo-widget-editor-body {{
    padding: 0;
}}

.ringo-we-toolbar {{
    background-color: {we_bar_bg};
    padding: 8px 18px;
}}

.ringo-we-footer {{
    background-color: {we_bar_bg};
    padding: 8px 18px;
}}

.ringo-we-footer-hint {{
    color: {fg_muted};
    font-size: 11.5px;
}}

.ringo-we-pane {{
    padding: 14px 16px 12px 16px;
}}

.ringo-we-left-pane,
.ringo-we-right-pane {{
    background: transparent;
}}

.ringo-we-vsep {{
    background-color: {we_sep};
    min-width: 1px;
}}

.ringo-we-section-title {{
    color: {fg};
    font-size: 13px;
    font-weight: 700;
}}

.ringo-we-count-badge {{
    background-color: {tile_bg};
    color: {fg_muted};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 2px 9px;
    font-size: 11px;
    font-weight: 600;
}}

.ringo-we-mon-badge {{
    background-color: {accent_soft};
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 3px 10px;
    font-size: 11.5px;
    font-weight: 600;
}}

.ringo-we-size-badge {{
    background-color: {tile_bg};
    color: {fg_muted};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 2px 8px;
    font-size: 11px;
    font-weight: 600;
}}

.ringo-we-placed-badge {{
    background-color: {accent_soft};
    color: {fg};
    border-radius: 999px;
    padding: 2px 8px;
    font-size: 10.5px;
    font-weight: 700;
}}

.ringo-we-card {{
    background-color: {tile_bg};
    color: {fg};
    border-radius: 14px;
    border: 1px solid {tile_border};
    padding: 12px 14px;
}}

.ringo-we-subcard {{
    margin-top: 4px;
}}

.ringo-we-gallery-card {{
    background-color: {tile_bg};
    color: {fg};
    border-radius: 14px;
    border: 1px solid {tile_border};
    padding: 14px;
    transition: background-color 120ms ease, border-color 120ms ease;
}}

.ringo-we-gallery-card:hover {{
    background-color: {tile_hover};
    border-color: {edge};
}}

.ringo-we-empty-card {{
    background-color: {tile_bg};
    color: {fg_muted};
    border-radius: 14px;
    border: 1px dashed {edge};
    padding: 24px 16px;
}}

.ringo-we-card-sep {{
    background-color: {we_sep};
    min-height: 1px;
    margin: 2px 0;
}}

.ringo-we-icon-badge {{
    background-color: {icon_circle_bg};
    color: {fg};
    border-radius: 10px;
    min-width: 34px;
    min-height: 34px;
}}

.ringo-we-card-icon {{
    color: {fg};
}}

.ringo-we-card-title {{
    color: {fg};
    font-size: 13px;
    font-weight: 600;
}}

.ringo-we-gallery-title {{
    color: {fg};
    font-size: 13.5px;
    font-weight: 700;
}}

.ringo-we-gallery-desc {{
    color: {fg_muted};
    font-size: 11.5px;
}}

.ringo-we-seg-group {{
    background-color: {we_seg_bg};
    border-radius: 9px;
    border: 1px solid {tile_border};
    padding: 2px;
}}

.ringo-we-seg-btn {{
    background: transparent;
    background-image: none;
    color: {fg_muted};
    border: none;
    border-radius: 7px;
    padding: 4px 10px;
    min-height: 24px;
    font-size: 11.5px;
    font-weight: 600;
    box-shadow: none;
}}

.ringo-we-seg-btn:hover {{
    background-color: {hover_subtle};
    color: {fg};
}}

.ringo-we-seg-btn.active,
.ringo-we-seg-btn.active:hover {{
    background-color: {light_accent_pill};
    color: {accent_fg};
}}

.ringo-we-action-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 8px;
    padding: 5px 12px;
    min-height: 26px;
    font-size: 12px;
    font-weight: 600;
    box-shadow: none;
}}

.ringo-we-action-btn:hover {{
    background-color: {tile_hover};
    border-color: {edge};
}}

.ringo-we-action-btn:disabled {{
    opacity: 0.45;
}}

.ringo-we-action-btn.compact {{
    padding: 3px 9px;
    min-height: 22px;
    font-size: 11px;
}}

spinbutton.ringo-we-spin {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 8px;
    min-height: 26px;
    padding: 0 2px;
    font-size: 11.5px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    box-shadow: none;
}}

spinbutton.ringo-we-spin text {{
    background: transparent;
    color: {fg};
    min-width: 34px;
    padding: 2px 4px;
}}

spinbutton.ringo-we-spin button {{
    background: transparent;
    background-image: none;
    color: {fg_muted};
    border: none;
    min-width: 18px;
    min-height: 20px;
    padding: 0 3px;
    box-shadow: none;
}}

spinbutton.ringo-we-spin button:hover {{
    background-color: {hover_subtle};
    color: {fg};
}}

.ringo-we-add-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 8px;
    padding: 5px 10px;
    min-height: 28px;
    font-size: 12px;
    font-weight: 600;
    box-shadow: none;
}}

.ringo-we-add-btn:hover {{
    background-color: {light_accent_pill};
    color: {accent_fg};
    border-color: transparent;
}}

.ringo-we-chip {{
    background-color: {we_seg_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 4px 10px;
    min-height: 26px;
    font-size: 11.5px;
    font-weight: 600;
    box-shadow: none;
}}

.ringo-we-chip:hover {{
    background-color: {hover_subtle};
}}

.ringo-we-chip.active,
.ringo-we-chip.active:hover {{
    background-color: {light_accent_pill};
    color: {accent_fg};
    border-color: transparent;
}}

.ringo-we-expander-btn {{
    background: transparent;
    background-image: none;
    color: {fg};
    border: none;
    border-radius: 8px;
    padding: 4px 6px;
    min-height: 26px;
    font-size: 12px;
    font-weight: 600;
    box-shadow: none;
}}

.ringo-we-expander-btn:hover {{
    background-color: {hover_subtle};
}}

.ringo-we-mono-val {{
    color: {fg_muted};
    font-size: 11.5px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
}}

.ringo-we-gallery-flow flowboxchild,
.ringo-we-city-flow flowboxchild {{
    background: transparent;
    border: none;
    border-radius: 0;
    padding: 0;
    margin: 0;
    box-shadow: none;
    outline: none;
}}

.ringo-we-market-selected-row {{
    background-color: {we_seg_bg};
    border: 1px solid {tile_border};
    border-radius: 9px;
    padding: 4px 8px;
}}

.ringo-we-market-sel-name {{
    color: {fg};
    font-size: 12px;
    font-weight: 600;
}}

.ringo-we-cat-tag {{
    background-color: {accent_soft};
    color: {fg};
    border-radius: 999px;
    padding: 1px 7px;
    font-size: 10px;
    font-weight: 700;
}}

button.ringo-we-mini-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 6px;
    min-width: 22px;
    min-height: 22px;
    padding: 0 4px;
    font-size: 11px;
    font-weight: 700;
    box-shadow: none;
}}

button.ringo-we-mini-btn:hover {{
    background-color: {tile_hover};
    border-color: {edge};
}}

button.ringo-we-mini-btn.destructive:hover {{
    background-color: #ff453a;
    color: #ffffff;
    border-color: transparent;
}}

button.ringo-we-mini-btn:disabled {{
    opacity: 0.35;
}}

entry.ringo-we-market-entry {{
    background-color: {we_seg_bg};
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 8px;
    min-height: 28px;
    padding: 2px 10px;
    font-size: 12px;
}}

entry.ringo-we-market-entry:focus-within {{
    border-color: {light_accent_pill};
}}

.ringo-we-scroll scrollbar {{
    background: transparent;
    border: none;
}}

.ringo-we-scroll scrollbar trough {{
    background: transparent;
    border: none;
    min-width: 10px;
}}

.ringo-we-scroll scrollbar slider {{
    min-width: 6px;
    min-height: 24px;
    margin: 2px;
    border-radius: 999px;
    background-color: {fg_faint};
}}

.ringo-we-scroll scrollbar slider:hover,
.ringo-we-scroll scrollbar slider:active {{
    background-color: {fg_muted};
}}

window.ringo-widget-editor-window.maximized .ringo-widget-editor-outer {{
    padding: 0;
}}

window.ringo-widget-editor-window.maximized .ringo-desktop-panel-frame,
window.ringo-widget-editor-window.maximized .ringo-widget-editor-panel {{
    border-radius: 0;
    box-shadow: none;
}}

.ringo-we-pane-hint {{
    color: {fg_muted};
    font-size: 11px;
    margin-top: -4px;
    margin-bottom: 2px;
}}

.ringo-we-placed-card {{
    background-color: {tile_bg};
    border: 1px solid {tile_border};
    border-radius: 12px;
    padding: 4px;
    transition: background-color 140ms ease, border-color 140ms ease, box-shadow 140ms ease;
}}

.ringo-we-placed-card:hover {{
    background-color: {tile_hover};
    border-color: {edge};
}}

.ringo-we-placed-card.selected {{
    background-color: {accent_soft};
    border: 1.5px solid {light_accent_pill};
}}

button.ringo-we-placed-btn {{
    background: transparent;
    border: none;
    border-radius: 9px;
    padding: 6px 8px;
    color: {fg};
    box-shadow: none;
}}

button.ringo-we-placed-btn:hover {{
    background: transparent;
}}

.ringo-we-placed-icon-box {{
    min-width: 30px;
    min-height: 30px;
    border-radius: 8px;
    background-color: {we_seg_bg};
    border: 1px solid {tile_border};
    color: {fg};
}}

.ringo-we-placed-card.selected .ringo-we-placed-icon-box {{
    background-color: {light_accent_pill};
    border-color: {light_accent_pill};
    color: {accent_fg};
}}

.ringo-we-placed-summary {{
    color: {fg_muted};
    font-size: 11px;
}}

.ringo-we-placed-card.selected .ringo-we-placed-summary {{
    color: {fg};
}}

.ringo-we-chevron {{
    color: {fg_faint};
}}

.ringo-we-placed-card.selected .ringo-we-chevron {{
    color: {light_accent_pill};
}}

.ringo-we-detail-header {{
    padding-bottom: 4px;
}}

button.ringo-we-back-btn {{
    background-color: {tile_bg};
    border: 1px solid {tile_border};
    border-radius: 9px;
    padding: 6px 12px;
    color: {fg};
    font-size: 12px;
    font-weight: 600;
}}

button.ringo-we-back-btn:hover {{
    background-color: {tile_hover};
    border-color: {edge};
}}

button.ringo-we-danger-btn {{
    background-color: rgba(255, 69, 58, 0.14);
    border: 1px solid rgba(255, 69, 58, 0.34);
    border-radius: 9px;
    padding: 6px 12px;
    color: #ff453a;
    font-size: 12px;
    font-weight: 600;
}}

button.ringo-we-danger-btn:hover {{
    background-color: rgba(255, 69, 58, 0.24);
    border-color: rgba(255, 69, 58, 0.56);
}}

.ringo-we-detail-hero {{
    background-color: {tile_bg};
    border: 1px solid {tile_border};
    border-radius: 14px;
    padding: 14px;
}}

.ringo-we-detail-title {{
    color: {fg};
    font-size: 16px;
    font-weight: 700;
}}

.ringo-we-setting-row {{
    padding: 2px 0;
}}

.ringo-we-status-pill {{
    background-color: {we_seg_bg};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 2px 9px;
    color: {fg};
    font-size: 11px;
    font-weight: 600;
}}

dropdown.ringo-we-dropdown > button {{
    background-color: {tile_bg};
    border: 1px solid {tile_border};
    border-radius: 9px;
    padding: 5px 10px;
    color: {fg};
    font-size: 12px;
}}

dropdown.ringo-we-dropdown > button:hover {{
    background-color: {tile_hover};
    border-color: {edge};
}}

/* Miniature visual widget previews (ギャラリー見本 & 個別設定ライブ見本) */
.ringo-we-preview-stage {{
    border-radius: 10px;
}}

.ringo-we-pv-card {{
    background: transparent;
}}

.ringo-we-pv-card.light {{
    color: rgba(20, 24, 34, 0.90);
}}

.ringo-we-pv-card.dark {{
    color: rgba(255, 255, 255, 0.94);
}}

.ringo-we-pv-card.weather,
.ringo-we-pv-card.photos {{
    color: #ffffff;
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.42);
}}

.ringo-we-pv-card.pixel-art {{
    color: {pixel_fg};
}}

.ringo-we-pv-card.pixel-art.weather,
.ringo-we-pv-card.pixel-art.photos {{
    color: #ffffff;
    text-shadow: none;
}}

.ringo-we-pv-title {{
    font-size: 9px;
    font-weight: 700;
    letter-spacing: 0.2px;
}}

.ringo-we-pv-card.light .ringo-we-pv-title {{
    color: rgba(20, 24, 34, 0.66);
}}

.ringo-we-pv-card.dark .ringo-we-pv-title {{
    color: rgba(255, 255, 255, 0.72);
}}

.ringo-we-pv-card.pixel-art .ringo-we-pv-title {{
    font-family: monospace;
    color: {pixel_fg_muted};
}}

.ringo-we-pv-card.weather .ringo-we-pv-title,
.ringo-we-pv-card.photos .ringo-we-pv-title,
.ringo-we-pv-card.pixel-art.weather .ringo-we-pv-title,
.ringo-we-pv-card.pixel-art.photos .ringo-we-pv-title {{
    color: rgba(255, 255, 255, 0.92);
}}

.ringo-we-pv-value {{
    font-size: 16px;
    font-weight: 700;
}}

.ringo-we-pv-card.pixel-art .ringo-we-pv-value {{
    font-family: monospace;
}}

.ringo-we-pv-caption {{
    font-size: 8.5px;
}}

.ringo-we-pv-card.light .ringo-we-pv-caption {{
    color: rgba(20, 24, 34, 0.62);
}}

.ringo-we-pv-card.dark .ringo-we-pv-caption {{
    color: rgba(255, 255, 255, 0.68);
}}

.ringo-we-pv-card.pixel-art .ringo-we-pv-caption {{
    font-family: monospace;
    color: {pixel_fg_muted};
}}

.ringo-we-pv-card.weather .ringo-we-pv-caption,
.ringo-we-pv-card.photos .ringo-we-pv-caption,
.ringo-we-pv-card.pixel-art.weather .ringo-we-pv-caption,
.ringo-we-pv-card.pixel-art.photos .ringo-we-pv-caption {{
    color: rgba(255, 255, 255, 0.88);
}}

.ringo-we-pv-row {{
    font-size: 8.5px;
    font-weight: 600;
}}

.ringo-we-pv-row.done {{
    text-decoration: line-through;
    opacity: 0.62;
}}

.ringo-we-pv-row-mono {{
    font-size: 8.5px;
    font-weight: 700;
    font-family: monospace;
    font-variant-numeric: tabular-nums;
}}

.ringo-we-pv-cal-hdr-box {{
    padding-bottom: 1px;
}}

.ringo-we-pv-cal-hdr {{
    font-size: 8.5px;
    font-weight: 800;
    color: {cal_title_fg};
}}

.ringo-we-pv-card.pixel-art.calendar .ringo-we-pv-cal-hdr {{
    font-family: monospace;
    color: {pixel_accent_fg};
}}

.ringo-we-pv-cal-wd {{
    font-size: 7px;
    font-weight: 700;
    opacity: 0.58;
}}

.ringo-we-pv-cal-day {{
    font-size: 7.5px;
    font-weight: 600;
    min-width: 11px;
    min-height: 11px;
    border-radius: 999px;
}}

.ringo-we-pv-cal-today {{
    background-color: #be2540;
    color: #ffffff;
    font-weight: 800;
}}

.ringo-we-pv-card.pixel-art.calendar .ringo-we-pv-cal-today {{
    border-radius: 2px;
    background-color: {pixel_accent_fg};
    color: #ffffff;
}}

.ringo-we-pv-ev-dot {{
    min-width: 5px;
    min-height: 5px;
    border-radius: 999px;
}}

.ringo-we-pv-ev-dot.ev1 {{
    background-color: #0a84ff;
}}

.ringo-we-pv-ev-dot.ev2 {{
    background-color: #30d158;
}}

.ringo-we-pv-pill {{
    border-radius: 6px;
    padding: 2px 6px;
    font-size: 8px;
}}

.ringo-we-pv-card.light .ringo-we-pv-pill {{
    background-color: rgba(0, 0, 0, 0.07);
    color: rgba(20, 24, 34, 0.72);
}}

.ringo-we-pv-card.dark .ringo-we-pv-pill {{
    background-color: rgba(255, 255, 255, 0.10);
    color: rgba(255, 255, 255, 0.78);
}}

.ringo-we-pv-card.pixel-art .ringo-we-pv-pill {{
    border-radius: 2px;
    background-color: {pixel_entry_bg};
    border: 1px solid {pixel_border};
    color: {pixel_fg};
    font-family: monospace;
}}

.ringo-we-pv-photo-badge {{
    background-color: rgba(0, 0, 0, 0.48);
    color: #ffffff;
    border-radius: 6px;
    padding: 2px 6px;
    font-size: 8px;
    font-weight: 600;
}}

.ringo-we-pv-stock-up {{
    font-size: 8px;
    font-weight: 700;
    color: #30d158;
    font-family: monospace;
}}

.ringo-we-pv-stock-down {{
    font-size: 8px;
    font-weight: 700;
    color: #ff453a;
    font-family: monospace;
}}

.ringo-we-pv-badge {{
    border-radius: 4px;
    padding: 1px 5px;
    font-size: 7.5px;
    font-weight: 700;
}}

.ringo-we-pv-card.light .ringo-we-pv-badge {{
    background-color: rgba(0, 0, 0, 0.08);
    color: rgba(20, 24, 34, 0.80);
}}

.ringo-we-pv-card.dark .ringo-we-pv-badge {{
    background-color: rgba(255, 255, 255, 0.14);
    color: rgba(255, 255, 255, 0.90);
}}

.ringo-we-pv-card.pixel-art .ringo-we-pv-badge {{
    border-radius: 2px;
    background-color: {pixel_entry_bg};
    border: 1px solid {pixel_border};
    color: {pixel_accent_fg};
    font-family: monospace;
}}

.ringo-we-pv-dots {{
    font-size: 7.5px;
    letter-spacing: 2px;
    opacity: 0.72;
}}

.ringo-desktop-close-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg_muted};
    border: 1px solid {tile_border};
    border-radius: 999px;
    min-width: 24px;
    min-height: 24px;
    padding: 2px;
    box-shadow: none;
}}

.ringo-desktop-close-btn:hover {{
    background-color: {tile_hover};
    color: {fg};
}}

.ringo-desktop-nudge-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 7px;
    min-width: 28px;
    min-height: 28px;
    padding: 0 4px;
    font-size: 12px;
    box-shadow: none;
}}

.ringo-desktop-nudge-btn:hover {{
    background-color: {tile_hover};
}}

.ringo-desktop-remove-btn {{
    background-color: rgba(255, 69, 58, 0.16);
    background-image: none;
    color: #ff453a;
    border: 1px solid rgba(255, 69, 58, 0.32);
    border-radius: 999px;
    min-width: 28px;
    min-height: 28px;
    padding: 0;
    font-weight: 700;
    box-shadow: none;
}}

.ringo-desktop-remove-btn:hover {{
    background-color: #ff453a;
    color: #ffffff;
}}

.ringo-chip-active,
.ringo-chip-active:hover,
button.ringo-nc-clear-btn.ringo-chip-active,
button.ringo-nc-clear-btn.ringo-chip-active:hover {{
    background-color: {light_accent_pill};
    color: {accent_fg};
    border-color: transparent;
}}

.ringo-desktop-error {{
    color: #ff453a;
    font-size: 12px;
    font-weight: 500;
}}

/* ---- macOS Desktop Icons & Stacks ---- */
.ringo-desktop-icon {{
    background: transparent;
    border-radius: 10px;
    padding: 6px 4px;
    border: 1px solid transparent;
    transition: background-color 100ms ease;
}}

.ringo-desktop-icon:hover {{
    background-color: rgba(255, 255, 255, 0.10);
}}

.ringo-desktop-icon.selected {{
    background-color: {accent_soft};
    border: 1px solid {light_accent_pill};
}}

.ringo-desktop-icon-label {{
    color: #ffffff;
    font-weight: 500;
    text-shadow: 0 1px 3px rgba(0, 0, 0, 0.85), 0 0 6px rgba(0, 0, 0, 0.55);
    padding: 1px 5px;
    border-radius: 5px;
}}

.ringo-desktop-icon.dark-label .ringo-desktop-icon-label {{
    color: rgba(15, 18, 24, 0.92);
    text-shadow: 0 1px 2px rgba(255, 255, 255, 0.72);
}}

.ringo-desktop-icon.selected .ringo-desktop-icon-label {{
    background-color: {light_accent_pill};
    color: {accent_fg};
    text-shadow: none;
}}

.ringo-desktop-icon-info {{
    color: rgba(255, 255, 255, 0.86);
    font-size: 10px;
    font-weight: 500;
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.85);
}}

.ringo-desktop-icon.dark-label .ringo-desktop-icon-info {{
    color: rgba(15, 18, 24, 0.72);
    text-shadow: none;
}}

.ringo-stack-badge {{
    background-color: {light_accent_pill};
    color: {accent_fg};
    font-size: 10px;
    font-weight: 700;
    padding: 1px 5px;
    border-radius: 999px;
    margin: 2px;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.35);
}}

/* ---- App Launcher Desktop Widget (Liquid Glass + Pixel Art) ---- */
.ringo-widget-launcher {{
    background: transparent;
}}

.ringo-widget-card.ringo-widget-launcher {{
    padding: 10px;
}}

.ringo-widget-card.pixel-art.ringo-widget-launcher {{
    padding: 10px 12px 12px 10px;
}}

.ringo-launcher-header {{
    min-height: 16px;
}}

.ringo-launcher-chip {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg_muted};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 2px 8px;
    min-height: 18px;
    font-size: 10px;
    font-weight: 600;
    box-shadow: none;
    transition: background-color 110ms ease, color 110ms ease, border-color 110ms ease;
}}

.ringo-launcher-chip.compact {{
    padding: 1px 5px;
    font-size: 9px;
}}

.ringo-launcher-chip:hover {{
    background-color: {hover_subtle};
    color: {fg};
    border-color: {edge};
}}

.ringo-launcher-chip.active {{
    background-color: {light_accent_pill};
    color: {accent_fg};
    border-color: {light_accent_pill};
}}

.ringo-launcher-interactive {{
    background: transparent;
}}

.ringo-launcher-tile {{
    background: transparent;
    border-radius: 14px;
    border: 1px solid transparent;
    padding: 4px 2px;
    transition: background-color 110ms ease, border-color 110ms ease;
}}

.ringo-launcher-tile:hover {{
    background-color: {hover_subtle};
    border-color: {tile_border};
}}

.ringo-launcher-grid.reordering .ringo-launcher-tile:hover,
.ringo-launcher-grid.scrolling .ringo-launcher-tile:hover {{
    background-color: transparent;
    border-color: transparent;
}}

.ringo-launcher-tile.dragging {{
    background-color: transparent;
    border-color: transparent;
    box-shadow: none;
}}

@keyframes ringo-launcher-tap {{
    0% {{ transform: scale(1.0); opacity: 1.0; }}
    32% {{ transform: scale(0.86); opacity: 0.78; }}
    72% {{ transform: scale(1.03); opacity: 0.96; }}
    100% {{ transform: scale(1.0); opacity: 1.0; }}
}}

.ringo-launcher-tile.launching {{
    opacity: 0.92;
}}

.ringo-launcher-tile.launching .ringo-launcher-icon-wrap {{
    animation: ringo-launcher-tap 280ms cubic-bezier(0.22, 1.0, 0.36, 1.0);
}}

.ringo-launcher-icon-wrap {{
    border-radius: 13px;
    transition: filter 160ms cubic-bezier(0.22, 1.0, 0.36, 1.0);
}}

.ringo-launcher-tile.pressed .ringo-launcher-icon-wrap {{
    filter: brightness(0.84);
}}

.ringo-launcher-tile.dragging .ringo-launcher-icon-wrap {{
    filter: drop-shadow(0px 12px 18px rgba(0, 0, 0, 0.40));
}}

.ringo-launcher-label {{
    color: {fg};
    font-size: 11px;
    font-weight: 500;
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.45);
}}

.ringo-launcher-label.compact {{
    font-size: 10px;
}}

.ringo-launcher-pager {{
    min-height: 18px;
}}

.ringo-launcher-page-btn {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 999px;
    min-width: 20px;
    min-height: 18px;
    padding: 0 5px;
    font-size: 11px;
    font-weight: 700;
    box-shadow: none;
}}

.ringo-launcher-page-btn:hover {{
    background-color: {hover_subtle};
    border-color: {edge};
}}

.ringo-launcher-page-btn:disabled {{
    opacity: 0.35;
}}

.ringo-launcher-dot {{
    background-color: {tile_border};
    background-image: none;
    border: none;
    border-radius: 999px;
    min-width: 7px;
    min-height: 7px;
    padding: 0;
    margin: 2px;
    box-shadow: none;
    transition: min-width 180ms cubic-bezier(0.22, 1.0, 0.36, 1.0), background-color 150ms ease;
}}

.ringo-launcher-dot:hover {{
    background-color: {fg_muted};
}}

.ringo-launcher-dot.active {{
    background-color: {fg};
    min-width: 14px;
}}

.ringo-launcher-page-count {{
    color: {fg_muted};
    font-size: 10px;
    font-weight: 600;
    padding: 0 4px;
    font-variant-numeric: tabular-nums;
}}

.ringo-widget-resize-handle {{
    background: transparent;
    border-radius: 4px;
    transition: background-color 110ms ease, opacity 150ms ease;
}}

.ringo-widget-resize-edge:hover,
.ringo-widget-resize-corner:hover {{
    background-color: {slider_hover_glow};
}}

/* Mac OS 9 Platinum overrides for App Launcher widget */
.ringo-widget-card.pixel-art .ringo-launcher-chip {{
    background-color: {pixel_entry_bg};
    background-image: none;
    color: {pixel_fg_muted};
    border: 2px solid {pixel_border};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
    border-radius: 0;
    font-family: "Fira Mono", monospace;
    font-size: 10px;
    font-weight: 700;
}}

.ringo-widget-card.pixel-art .ringo-launcher-chip.active {{
    background-color: {light_accent_pill};
    color: {mac9_button_fg};
    border-color: {pixel_border};
    box-shadow: inset 1px 1px 0 rgba(255, 255, 255, 0.35), inset -1px -1px 0 rgba(0, 0, 0, 0.35);
}}

.ringo-widget-card.pixel-art .ringo-launcher-tile {{
    border-radius: 0;
    border: 2px solid transparent;
}}

.ringo-widget-card.pixel-art .ringo-launcher-tile:hover {{
    background-color: {mac9_btn_bg};
    border-color: {pixel_border};
}}

.ringo-widget-card.pixel-art .ringo-launcher-grid.reordering .ringo-launcher-tile:hover,
.ringo-widget-card.pixel-art .ringo-launcher-grid.scrolling .ringo-launcher-tile:hover {{
    background-color: transparent;
    border-color: transparent;
}}

.ringo-widget-card.pixel-art .ringo-launcher-tile.dragging {{
    background-color: transparent;
    border: 2px solid transparent;
    box-shadow: none;
}}

.ringo-widget-card.pixel-art .ringo-launcher-tile.dragging .ringo-launcher-icon-wrap {{
    filter: drop-shadow(3px 4px 0px rgba(0, 0, 0, 0.45));
}}

.ringo-widget-card.pixel-art .ringo-launcher-label {{
    color: {pixel_fg};
    font-family: "Fira Mono", monospace;
    font-size: 10px;
    font-weight: 700;
    text-shadow: none;
}}

.ringo-widget-card.pixel-art .ringo-launcher-page-btn {{
    background-color: {mac9_btn_bg};
    background-image: none;
    color: {pixel_fg};
    border: 2px solid {pixel_border};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
    border-radius: 0;
    font-family: "Fira Mono", monospace;
}}

.ringo-widget-card.pixel-art .ringo-launcher-dot {{
    background-color: {pixel_fg_muted};
    border: 1px solid {pixel_border};
    border-radius: 0;
    min-width: 8px;
    min-height: 8px;
}}

.ringo-widget-card.pixel-art .ringo-launcher-dot.active {{
    background-color: {light_accent_pill};
    min-width: 12px;
}}

.ringo-widget-card.pixel-art .ringo-launcher-page-count {{
    color: {pixel_fg_muted};
    font-family: "Fira Mono", monospace;
    font-size: 10px;
    font-weight: 700;
}}

/* ---- AI Shared Memory Graph Desktop Widget (Liquid Glass + Pixel Art) ---- */
.ringo-widget-card.ringo-widget-mgraph {{
    padding: 10px;
}}

.ringo-widget-card.pixel-art.ringo-widget-mgraph {{
    padding: 20px 14px 12px 10px;
}}

.ringo-mgraph-header {{
    min-height: 18px;
}}

button.ringo-mgraph-live-btn {{
    background: transparent;
    background-image: none;
    border: none;
    border-radius: 6px;
    padding: 1px 5px;
    min-height: 0;
    min-width: 0;
    box-shadow: none;
    color: {fg_muted};
}}

button.ringo-mgraph-live-btn:hover {{
    background-color: {hover_subtle};
    color: {fg};
}}

.ringo-mgraph-live-dot {{
    min-width: 6px;
    min-height: 6px;
    border-radius: 999px;
    background-color: {fg_faint};
}}

.ringo-mgraph-live-dot.live {{
    background-color: #30d158;
}}

.ringo-mgraph-live-dot.syncing {{
    background-color: {warn_color};
}}

.ringo-mgraph-live-dot.offline {{
    background-color: #ff453a;
}}

.ringo-mgraph-live-text {{
    font-size: 9.5px;
    font-weight: 600;
    font-feature-settings: "tnum";
    color: {fg_muted};
}}

button.ringo-mgraph-tool-btn {{
    background-color: {tile_bg};
    background-image: none;
    border: 1px solid {tile_border};
    border-radius: 7px;
    color: {fg_muted};
    min-width: 20px;
    min-height: 18px;
    padding: 1px 4px;
    box-shadow: none;
}}

button.ringo-mgraph-tool-btn:hover {{
    background-color: {hover_subtle};
    color: {fg};
    border-color: {edge};
}}

.ringo-mgraph-footer {{
    min-height: 20px;
}}

button.ringo-mgraph-source-chip {{
    background-color: {tile_bg};
    background-image: none;
    color: {fg};
    border: 1px solid {tile_border};
    border-radius: 999px;
    padding: 1px 6px;
    min-width: 0;
    min-height: 18px;
    font-size: 9.5px;
    font-weight: 600;
    font-feature-settings: "tnum";
    box-shadow: none;
    transition: background-color 110ms ease, opacity 110ms ease;
}}

button.ringo-mgraph-source-chip:hover {{
    background-color: {hover_subtle};
    border-color: {edge};
}}

button.ringo-mgraph-source-chip.inactive {{
    opacity: 0.42;
}}

.ringo-mgraph-dot {{
    min-width: 6px;
    min-height: 6px;
    border-radius: 999px;
    background-color: {fg_muted};
}}

.ringo-mgraph-dot-shared {{
    background-color: #30d158;
}}

.ringo-mgraph-dot-claude {{
    background-color: #ff9f0a;
}}

.ringo-mgraph-dot-codex {{
    background-color: #0a84ff;
}}

.ringo-mgraph-dot-opencode {{
    background-color: #bf5af2;
}}

.ringo-mgraph-dot-antigravity {{
    background-color: #64d2ff;
}}

.ringo-mgraph-selected-lbl {{
    font-size: 10.5px;
    font-weight: 700;
    color: {fg};
}}

.ringo-mgraph-activity {{
    font-size: 10px;
    font-weight: 600;
    color: {fg};
    background-color: {accent_soft};
    border-radius: 999px;
    padding: 2px 8px;
}}

button.ringo-mgraph-open-btn {{
    background-color: {light_accent_pill};
    background-image: none;
    color: {accent_fg};
    border: none;
    border-radius: 999px;
    padding: 1px 8px;
    min-height: 18px;
    min-width: 0;
    font-size: 9.5px;
    font-weight: 700;
    box-shadow: none;
}}

/* Mac OS 9 Platinum overrides for AI Shared Memory Graph widget */
.ringo-widget-card.pixel-art button.ringo-mgraph-live-btn {{
    border-radius: 0;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art .ringo-mgraph-live-dot {{
    border-radius: 0;
}}

.ringo-widget-card.pixel-art .ringo-mgraph-live-text {{
    font-family: "Fira Mono", monospace;
    font-size: 9px;
    font-weight: 700;
    color: {pixel_fg_muted};
}}

.ringo-widget-card.pixel-art button.ringo-mgraph-tool-btn {{
    background-color: {mac9_btn_bg};
    border: 2px solid {pixel_border};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
    border-radius: 0;
    color: {pixel_fg};
}}

.ringo-widget-card.pixel-art button.ringo-mgraph-source-chip {{
    background-color: {mac9_btn_bg};
    background-image: none;
    color: {pixel_fg};
    border: 2px solid {pixel_border};
    box-shadow: inset 1px 1px 0 {mac9_btn_hi}, inset -1px -1px 0 {mac9_btn_shade};
    border-radius: 0;
    font-family: "Fira Mono", monospace;
    font-size: 9px;
    font-weight: 700;
}}

.ringo-widget-card.pixel-art .ringo-mgraph-dot {{
    border-radius: 0;
}}

.ringo-widget-card.pixel-art .ringo-mgraph-selected-lbl {{
    color: {pixel_fg};
    font-family: "Fira Mono", monospace;
    font-size: 10px;
}}

.ringo-widget-card.pixel-art .ringo-mgraph-activity {{
    background-color: {pixel_entry_bg};
    border: 2px solid {pixel_border};
    box-shadow: inset 1px 1px 0 {mac9_well_inset_shade}, inset -1px -1px 0 {mac9_well_inset_hi};
    border-radius: 0;
    color: {pixel_fg};
    font-family: "Fira Mono", monospace;
    font-size: 9.5px;
    font-weight: 700;
}}

.ringo-widget-card.pixel-art button.ringo-mgraph-open-btn {{
    background-color: {light_accent_pill};
    color: {mac9_button_fg};
    border: 2px solid {pixel_border};
    box-shadow: inset 1px 1px 0 rgba(255, 255, 255, 0.35), inset -1px -1px 0 rgba(0, 0, 0, 0.35);
    border-radius: 0;
    font-family: "Fira Mono", monospace;
    font-size: 9.5px;
}}

/* ---- iPod Music Desktop Widget (Liquid Glass + Pixel Art) ---- */
.ringo-widget-card.ringo-widget-ipod {{
    padding: 0;
}}

.ringo-widget-card.pixel-art.ringo-widget-ipod {{
    background-color: transparent;
    background-image: none;
    padding: 0;
}}

.ringo-widget-card.ringo-widget-ipod:not(.pixel-art).ipod-finish-silver {{
    background-color: transparent;
    background-image: linear-gradient(180deg, {ipod_sil_top}, {ipod_sil_bot});
    border: 1px solid {ipod_sil_edge};
    color: rgba(24, 28, 36, 0.90);
}}

.ringo-widget-card.ringo-widget-ipod:not(.pixel-art).ipod-finish-black {{
    background-color: transparent;
    background-image: linear-gradient(180deg, {ipod_blk_top}, {ipod_blk_bot});
    border: 1px solid rgba(255, 255, 255, 0.22);
    color: rgba(245, 247, 250, 0.92);
}}

.ringo-widget-card.ringo-widget-ipod:not(.pixel-art).ipod-finish-white {{
    background-color: transparent;
    background-image: linear-gradient(180deg, {ipod_wht_top}, {ipod_wht_bot});
    border: 1px solid rgba(255, 255, 255, 0.72);
    color: rgba(24, 28, 36, 0.90);
}}

.ringo-widget-card.ringo-widget-ipod:not(.pixel-art).ipod-finish-glass {{
    background-image: none;
}}

.ringo-ipod-lcd {{
    border-radius: 10px;
}}

.ringo-ipod-wheel {{
    background: transparent;
}}
"#,
        lg.top_bar_tint,
        lg.dock_tint,
        lg.desktop_widget_tint,
        lg.quick_settings_tint,
        er = edge_rgb[0],
        eg = edge_rgb[1],
        eb = edge_rgb[2],
        ipod_sil_top = format!("rgba(242, 244, 248, {:.3})", (widget_a + 0.14).clamp(0.42, 0.98)),
        ipod_sil_bot = format!("rgba(202, 208, 218, {:.3})", (widget_a + 0.10).clamp(0.38, 0.96)),
        ipod_sil_edge = format!("rgba(255, 255, 255, {:.3})", if is_light { 0.72 } else { 0.42 }),
        ipod_blk_top = format!("rgba(52, 56, 66, {:.3})", (widget_a + 0.18).clamp(0.55, 0.98)),
        ipod_blk_bot = format!("rgba(22, 24, 30, {:.3})", (widget_a + 0.20).clamp(0.60, 0.98)),
        ipod_wht_top = format!("rgba(255, 255, 255, {:.3})", (widget_a + 0.18).clamp(0.52, 0.98)),
        ipod_wht_bot = format!("rgba(232, 236, 242, {:.3})", (widget_a + 0.14).clamp(0.46, 0.96)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_glyph_tracks_tray_icon_contrast_rules() {
        let css = build_css(
            AppearanceMode::Dark,
            &LiquidGlassSettings::default(),
            "#0a84ff",
            &MatugenSurfaceTokens::default(),
            0.2,
            false,
        );
        assert!(css.contains(".ringo-panel image,\n.ringo-panel .ringo-panel-glyph {"));
        assert!(css.contains(".ringo-panel.macos-panel-dark .ringo-panel-glyph,"));
        assert!(css.contains(".ringo-panel.macos-panel-light .ringo-panel-glyph,"));
    }

    #[test]
    fn control_center_sliders_and_buttons_track_color_theme_live() {
        let lg = LiquidGlassSettings::default();
        let mat_dark_yellow = MatugenSurfaceTokens {
            active: true,
            primary: Some("#ffbe00".into()),
            on_primary: Some("#1c1c1e".into()),
            surface: Some("#282c34".into()),
            surface_container: Some("#30343c".into()),
            dark_primary: Some("#ffbe00".into()),
            dark_on_primary: Some("#1c1c1e".into()),
        };
        let mat_light_gold = MatugenSurfaceTokens {
            active: true,
            primary: Some("#c59407".into()),
            on_primary: Some("#1c1c1e".into()),
            surface: Some("#ececec".into()),
            surface_container: Some("#d9d9da".into()),
            dark_primary: Some("#ffbe00".into()),
            dark_on_primary: Some("#1c1c1e".into()),
        };

        let css_yellow = build_css(
            AppearanceMode::Dark,
            &lg,
            "#ffbe00",
            &mat_dark_yellow,
            0.2,
            false,
        );
        let css_purple = build_css(
            AppearanceMode::Dark,
            &lg,
            "#9141ac",
            &MatugenSurfaceTokens::default(),
            0.2,
            false,
        );
        let css_light_gold = build_css(
            AppearanceMode::Light,
            &lg,
            "#c59407",
            &mat_light_gold,
            0.8,
            false,
        );

        // Live accent definitions for inherited GTK4 rules.
        assert!(css_yellow.contains("@define-color liquid_accent #ffbe00;"));
        assert!(css_yellow.contains("--accent-bg-color: #ffbe00;"));
        assert!(css_purple.contains("@define-color liquid_accent #9141ac;"));
        assert!(css_purple.contains("--accent-bg-color: #9141ac;"));
        assert!(css_light_gold.contains("@define-color liquid_accent #c59407;"));
        assert!(css_light_gold.contains("--accent-bg-color: #c59407;"));

        // Slider highlight uses theme-derived gradient and clears inherited borders.
        let extract_block = |css: &str, selector: &str| -> String {
            let start = css
                .find(selector)
                .unwrap_or_else(|| panic!("missing selector {selector}"));
            let rest = &css[start..];
            let end = rest.find('}').expect("closing brace");
            rest[..=end].to_string()
        };

        let hl_yellow = extract_block(&css_yellow, "scale.ringo-mac-slider highlight {");
        let hl_purple = extract_block(&css_purple, "scale.ringo-mac-slider highlight {");
        let hl_light = extract_block(&css_light_gold, "scale.ringo-mac-slider highlight {");
        assert!(hl_yellow.contains("background-color: #ffbe00;"));
        assert!(hl_yellow.contains("background-image: linear-gradient(to bottom,"));
        assert!(hl_yellow.contains("border: none;"));
        assert!(hl_purple.contains("background-color: #9141ac;"));
        assert!(hl_purple.contains("background-image: linear-gradient(to bottom,"));
        assert!(hl_light.contains("background-color: #c59407;"));
        assert_ne!(hl_yellow, hl_purple);

        // Explicit background-image resets on trough, slider, hover, icon button, and OSD bar.
        for css in [&css_yellow, &css_purple, &css_light_gold] {
            assert!(
                extract_block(css, "scale.ringo-mac-slider trough {")
                    .contains("background-image: none;")
            );
            assert!(
                extract_block(css, "scale.ringo-mac-slider slider {")
                    .contains("background-image: none;")
            );
            assert!(
                extract_block(css, "scale.ringo-mac-slider slider:hover,")
                    .contains("background-image: none;")
            );
            assert!(
                extract_block(css, "button.ringo-cc-icon-btn {")
                    .contains("background-image: none;")
            );
            assert!(
                extract_block(css, "progressbar.ringo-osd-bar progress {")
                    .contains("background-image: none;")
            );
        }

        // Hover border/glow reflect active theme RGB.
        let hover_yellow = extract_block(&css_yellow, "scale.ringo-mac-slider slider:hover,");
        let hover_purple = extract_block(&css_purple, "scale.ringo-mac-slider slider:hover,");
        let hover_light = extract_block(&css_light_gold, "scale.ringo-mac-slider slider:hover,");
        assert!(hover_yellow.contains("rgba(255, 190, 0, 0.800)"));
        assert!(hover_yellow.contains("rgba(255, 190, 0, 0.300)"));
        assert!(hover_purple.contains("rgba(145, 65, 172, 0.800)"));
        assert!(hover_purple.contains("rgba(145, 65, 172, 0.300)"));
        assert!(hover_light.contains("rgba(197, 148, 7, 0.700)"));
        assert!(hover_light.contains("rgba(197, 148, 7, 0.220)"));
    }

    #[test]
    fn osd_bar_css_defines_trough_progress_overamp_and_tabular_value() {
        let css = build_css(
            AppearanceMode::Dark,
            &LiquidGlassSettings::default(),
            "#0a84ff",
            &MatugenSurfaceTokens::default(),
            0.3,
            false,
        );
        assert!(css.contains(".ringo-osd-value {"));
        assert!(css.contains("font-variant-numeric: tabular-nums;"));
        assert!(css.contains("progressbar.ringo-osd-bar trough {"));
        assert!(css.contains("progressbar.ringo-osd-bar progress {"));
        assert!(css.contains("progressbar.ringo-osd-bar.ringo-osd-overamp progress {"));
    }

    #[test]
    fn widget_editor_ui_css_covers_layout_and_active_hover_states() {
        for mode in [AppearanceMode::Light, AppearanceMode::Dark] {
            let css = build_css(
                mode,
                &LiquidGlassSettings::default(),
                "#0a84ff",
                &MatugenSurfaceTokens::default(),
                0.5,
                false,
            );
            for required in [
                ".ringo-we-toolbar {",
                ".ringo-we-footer {",
                ".ringo-we-pane {",
                ".ringo-we-card {",
                ".ringo-we-gallery-card {",
                ".ringo-we-seg-btn.active,",
                ".ringo-we-seg-btn.active:hover {",
                ".ringo-we-chip.active:hover {",
                ".ringo-we-scroll scrollbar slider {",
                ".ringo-we-placed-card.selected {",
                ".ringo-we-preview-stage {",
                ".ringo-we-pv-card.pixel-art {",
                ".ringo-we-detail-header {",
                "button.ringo-we-back-btn {",
                "button.ringo-nc-clear-btn.ringo-chip-active:hover {",
            ] {
                assert!(
                    css.contains(required),
                    "missing widget editor CSS selector {required:?} in {mode:?}"
                );
            }
        }
    }

    #[test]
    fn pixel_art_css_syncs_with_desktop_widget_tint() {
        let extract_block = |css: &str, selector: &str| -> String {
            let start = css
                .find(selector)
                .unwrap_or_else(|| panic!("missing selector {selector}"));
            let rest = &css[start..];
            let end = rest.find('}').expect("closing brace");
            rest[..=end].to_string()
        };

        let mut lg_low = LiquidGlassSettings::uniform(0.73);
        lg_low.desktop_widget_tint = 0.0;
        let mut lg_high = LiquidGlassSettings::uniform(0.73);
        lg_high.desktop_widget_tint = 1.0;

        let css_light_low = build_css(
            AppearanceMode::Light,
            &lg_low,
            "#0a84ff",
            &MatugenSurfaceTokens::default(),
            0.5,
            false,
        );
        let css_light_high = build_css(
            AppearanceMode::Light,
            &lg_high,
            "#0a84ff",
            &MatugenSurfaceTokens::default(),
            0.5,
            false,
        );
        let css_dark_low = build_css(
            AppearanceMode::Dark,
            &lg_low,
            "#0a84ff",
            &MatugenSurfaceTokens::default(),
            0.5,
            false,
        );
        let css_hc = build_css(
            AppearanceMode::Light,
            &lg_low,
            "#0a84ff",
            &MatugenSurfaceTokens::default(),
            0.5,
            true,
        );

        let entry_light_low = extract_block(&css_light_low, ".ringo-widget-card.pixel-art entry {");
        let entry_light_high =
            extract_block(&css_light_high, ".ringo-widget-card.pixel-art entry {");
        let entry_dark_low = extract_block(&css_dark_low, ".ringo-widget-card.pixel-art entry {");
        let entry_hc = extract_block(&css_hc, ".ringo-widget-card.pixel-art entry {");
        let chip_light_low = extract_block(
            &css_light_low,
            ".ringo-widget-card.pixel-art .ringo-launcher-chip {",
        );

        assert!(entry_light_low.contains("background-color: rgba(255, 255, 255, 0.240);"));
        assert!(entry_light_low.contains("0.580)"));
        assert!(entry_light_high.contains("background-color: rgba(255, 255, 255, 0.920);"));
        assert!(entry_light_high.contains("1.000)"));
        assert!(entry_dark_low.contains("0.220);"));
        assert!(entry_dark_low.contains("0.580)"));
        assert!(entry_hc.contains("background-color: rgba(255, 255, 255, 1.000);"));
        assert!(entry_hc.contains("1.000)"));
        assert!(chip_light_low.contains("background-color: rgba(255, 255, 255, 0.240);"));
        assert!(chip_light_low.contains("0.580)"));

        // Mac OS 9 archetype CSS rules are present and scoped to .pixel-art.
        assert!(css_light_low.contains(".ringo-widget-card.pixel-art > .ringo-widget-title {"));
        assert!(css_light_low.contains(".ringo-widget-card.pixel-art.ringo-widget-reminders {"));
        assert!(css_light_low.contains(".ringo-widget-card.pixel-art.ringo-widget-stocks,"));
        assert!(css_light_low.contains(".ringo-widget-card.pixel-art.ringo-widget-photos picture,"));
    }
}
