//! Uniform colors and tuning parameters matching `icon-style.frag` and `styleColors.js`.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconStyleMode {
    Dark,
    Light,
    Mono,
    Clear,
    Tinted,
}

impl IconStyleMode {
    pub fn parse(s: &str) -> Self {
        match s {
            "dark" => Self::Dark,
            "light" => Self::Light,
            "mono" => Self::Mono,
            "clear" => Self::Clear,
            "tinted" => Self::Tinted,
            _ => Self::Clear,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconStyleVariant {
    Light,
    Dark,
}

impl IconStyleVariant {
    pub fn parse(s: &str) -> Self {
        if s == "dark" {
            Self::Dark
        } else {
            Self::Light
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IconStyleColors {
    pub rim_width: f32,
    pub rim_base: f32,
    pub sheen: f32,
    pub tone_spread: f32,
    pub additive: f32,
    pub edge_shade: f32,
    pub symbol_shadow: f32,
    pub rim_scale: f32,
    pub plate: [f32; 4],
    pub inner: [f32; 4],
    pub symbol: [f32; 4],
    pub symbol_inner: [f32; 4],
    pub rim: f32,
    pub tint: [f32; 3],
}

fn default_tuning(key: &str) -> f32 {
    match key {
        "darkRimWidth" => 7.0,
        "darkRimBase" => 0.2,
        "darkSheen" => 0.1,
        "darkToneSpread" => 1.0,
        "lightRimWidth" => 9.0,
        "lightRimBase" => 0.0,
        "lightSheen" => 0.42,
        "lightToneSpread" => 1.0,
        "monoRimWidth" => 9.0,
        "monoRimBase" => 0.0,
        "monoSheen" => 0.42,
        "monoToneSpread" => 1.0,
        "darkGlass" => 0.12,
        "darkGlassAlpha" => 1.0,
        "darkTintReach" => 0.38,
        "darkInnerWhite" => 0.11,
        "darkInnerAlpha" => 1.0,
        "darkSymbolWhite" => 0.15,
        "darkLightTint" => 0.15,
        "darkSymbolOnLight" => 0.0,
        "darkSymbolOnDark" => 0.75,
        "darkRim" => 0.55,
        "lightGlassBlack" => 0.21,
        "lightGlassAlpha" => 1.0,
        "lightInnerAlpha" => 0.26,
        "lightSymbolTint" => 0.21,
        "lightRim" => 0.6,
        "monoGlass" => 0.12,
        "monoInner" => 0.64,
        "monoInnerAlpha" => 0.92,
        "monoSymbol" => 1.0,
        "monoRim" => 0.55,
        "clearGlassAlpha" => 0.02,
        "clearInnerAlpha" => 0.02,
        "clearRimScale" => 1.6,
        "clearToneSpread" => 1.0,
        "clearSymbolShadow" => 0.4,
        _ => 0.0,
    }
}

fn tune(tuning: &HashMap<String, f32>, key: &str) -> f32 {
    tuning
        .get(key)
        .copied()
        .unwrap_or_else(|| default_tuning(key))
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn glass_grey(lightness: f32) -> [f32; 3] {
    [
        (lightness - 0.01).clamp(0.0, 1.0),
        lightness.clamp(0.0, 1.0),
        (lightness + 0.02).clamp(0.0, 1.0),
    ]
}

/// Computes `IconStyleColors` for the icon style shader.
pub fn icon_style_colors(
    mode: IconStyleMode,
    tint: [f32; 3],
    strength: f32,
    symbol_opacity: f32,
    variant: IconStyleVariant,
    tuning: &HashMap<String, f32>,
) -> IconStyleColors {
    if mode == IconStyleMode::Clear {
        let ga = tune(tuning, "clearGlassAlpha");
        let ia = tune(tuning, "clearInnerAlpha");
        return IconStyleColors {
            rim: 0.8,
            rim_width: 12.0,
            rim_base: 0.0,
            sheen: 0.5,
            edge_shade: 0.2,
            tone_spread: tune(tuning, "clearToneSpread"),
            additive: 1.0,
            symbol_shadow: tune(tuning, "clearSymbolShadow"),
            rim_scale: tune(tuning, "clearRimScale"),
            plate: [1.0, 1.0, 1.0, ga],
            inner: [1.0, 1.0, 1.0, ia],
            symbol: [1.0, 1.0, 1.0, symbol_opacity],
            symbol_inner: [1.0, 1.0, 1.0, symbol_opacity],
            tint: [0.75, 0.75, 0.78],
        };
    }

    let look = match mode {
        IconStyleMode::Mono => "mono",
        IconStyleMode::Light => "light",
        IconStyleMode::Dark => "dark",
        IconStyleMode::Tinted => match variant {
            IconStyleVariant::Light => "light",
            IconStyleVariant::Dark => "dark",
        },
        IconStyleMode::Clear => unreachable!(),
    };

    let rim_width = tune(tuning, &format!("{look}RimWidth"));
    let rim_base = tune(tuning, &format!("{look}RimBase"));
    let sheen = tune(tuning, &format!("{look}Sheen"));
    let tone_spread = tune(tuning, &format!("{look}ToneSpread"));

    if mode == IconStyleMode::Mono {
        let g = glass_grey(tune(tuning, "monoGlass"));
        let inner_g = glass_grey(tune(tuning, "monoInner"));
        let sym_g = glass_grey(tune(tuning, "monoSymbol"));
        return IconStyleColors {
            rim_width,
            rim_base,
            sheen,
            tone_spread,
            additive: 0.0,
            edge_shade: 0.0,
            symbol_shadow: 0.0,
            rim_scale: 1.0,
            plate: [g[0], g[1], g[2], 1.0],
            inner: [inner_g[0], inner_g[1], inner_g[2], tune(tuning, "monoInnerAlpha")],
            symbol: [sym_g[0], sym_g[1], sym_g[2], symbol_opacity],
            symbol_inner: [g[0], g[1], g[2], symbol_opacity],
            rim: tune(tuning, "monoRim"),
            tint: [0.62, 0.62, 0.64],
        };
    }

    const WHITE: [f32; 3] = [1.0, 1.0, 1.0];
    let effective_variant = match mode {
        IconStyleMode::Dark => IconStyleVariant::Dark,
        IconStyleMode::Light => IconStyleVariant::Light,
        _ => variant,
    };

    if effective_variant == IconStyleVariant::Light {
        let sym = mix3(WHITE, tint, tune(tuning, "lightSymbolTint"));
        let plate_rgb = mix3(tint, [0.0, 0.0, 0.0], tune(tuning, "lightGlassBlack"));
        let symbol = [sym[0], sym[1], sym[2], symbol_opacity];
        return IconStyleColors {
            rim_width,
            rim_base,
            sheen,
            tone_spread,
            additive: 0.0,
            edge_shade: 0.0,
            symbol_shadow: 0.0,
            rim_scale: 1.0,
            plate: [plate_rgb[0], plate_rgb[1], plate_rgb[2], tune(tuning, "lightGlassAlpha")],
            inner: [1.0, 1.0, 1.0, tune(tuning, "lightInnerAlpha")],
            symbol,
            symbol_inner: symbol,
            rim: tune(tuning, "lightRim"),
            tint,
        };
    }

    let dark = glass_grey(tune(tuning, "darkGlass"));
    let light = 0.2126 * tint[0] + 0.7152 * tint[1] + 0.0722 * tint[2] > tune(tuning, "darkLightTint");
    let reached = [
        tint[0] * tune(tuning, "darkTintReach"),
        tint[1] * tune(tuning, "darkTintReach"),
        tint[2] * tune(tuning, "darkTintReach"),
    ];
    let plate_rgb = mix3(dark, reached, strength);
    let inner_rgb = mix3(tint, WHITE, tune(tuning, "darkInnerWhite"));
    let sym_rgb = mix3(tint, WHITE, tune(tuning, "darkSymbolWhite"));
    let sym_inner_rgb = if light {
        mix3(dark, tint, tune(tuning, "darkSymbolOnLight"))
    } else {
        mix3(tint, WHITE, tune(tuning, "darkSymbolOnDark"))
    };

    IconStyleColors {
        rim_width,
        rim_base,
        sheen,
        tone_spread,
        additive: 0.0,
        edge_shade: 0.0,
        symbol_shadow: 0.0,
        rim_scale: 1.0,
        plate: [plate_rgb[0], plate_rgb[1], plate_rgb[2], tune(tuning, "darkGlassAlpha")],
        inner: [inner_rgb[0], inner_rgb[1], inner_rgb[2], tune(tuning, "darkInnerAlpha")],
        symbol: [sym_rgb[0], sym_rgb[1], sym_rgb[2], symbol_opacity],
        symbol_inner: [
            sym_inner_rgb[0],
            sym_inner_rgb[1],
            sym_inner_rgb[2],
            symbol_opacity,
        ],
        rim: tune(tuning, "darkRim"),
        tint,
    }
}

/// Converts `IconStyleColors` into `(uniform_name, value)` pairs for `icon-style.frag`.
pub fn icon_style_uniforms(colors: &IconStyleColors) -> Vec<(&'static str, f32)> {
    vec![
        ("rim_a", colors.rim),
        ("rim_width", colors.rim_width),
        ("rim_base", colors.rim_base),
        ("sheen", colors.sheen),
        ("tone_spread", colors.tone_spread),
        ("additive", colors.additive),
        ("edge_shade", colors.edge_shade),
        ("symbol_shadow", colors.symbol_shadow),
        ("rim_scale", colors.rim_scale),
        ("plate_r", colors.plate[0]),
        ("plate_g", colors.plate[1]),
        ("plate_b", colors.plate[2]),
        ("plate_a", colors.plate[3]),
        ("inner_r", colors.inner[0]),
        ("inner_g", colors.inner[1]),
        ("inner_b", colors.inner[2]),
        ("inner_a", colors.inner[3]),
        ("symbol_r", colors.symbol[0]),
        ("symbol_g", colors.symbol[1]),
        ("symbol_b", colors.symbol[2]),
        ("symbol_a", colors.symbol[3]),
        ("symbol_inner_r", colors.symbol_inner[0]),
        ("symbol_inner_g", colors.symbol_inner[1]),
        ("symbol_inner_b", colors.symbol_inner[2]),
        ("symbol_inner_a", colors.symbol_inner[3]),
        ("tint_r", colors.tint[0]),
        ("tint_g", colors.tint[1]),
        ("tint_b", colors.tint[2]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_mode_is_additive() {
        let c = icon_style_colors(
            IconStyleMode::Clear,
            [0.2, 0.5, 0.9],
            0.5,
            0.85,
            IconStyleVariant::Light,
            &HashMap::new(),
        );
        assert_eq!(c.additive, 1.0);
        assert_eq!(c.symbol[3], 0.85);
        assert_eq!(icon_style_uniforms(&c).len(), 28);
    }

    #[test]
    fn dark_tinted_chooses_symbol_inner_by_luminance() {
        let dark_tint = icon_style_colors(
            IconStyleMode::Tinted,
            [0.05, 0.05, 0.1],
            0.8,
            1.0,
            IconStyleVariant::Dark,
            &HashMap::new(),
        );
        let light_tint = icon_style_colors(
            IconStyleMode::Tinted,
            [0.9, 0.9, 0.9],
            0.8,
            1.0,
            IconStyleVariant::Dark,
            &HashMap::new(),
        );
        assert!(dark_tint.symbol_inner[0] > 0.7);
        assert!(light_tint.symbol_inner[0] < 0.2);
    }
}
