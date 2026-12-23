// glass/palette.js — Color math, palette conversion, Matugen overrides, and CSS rule builder.
// Zero Shell/St dependencies so plain `gjs -m` tests can import this directly.

import { DOCK_COLORS } from '../dock/config.js';

// Base glass RGB values — kept in sync with desktop/ringo/ui/tokens.json (verified by ringo-contracts).
export const GLASS_RGB = [38, 41, 49];
export const BAR_RGB = [14, 16, 22];
export const GLASS_RGB_LIGHT = [246, 246, 248];
export const BAR_RGB_LIGHT = [246, 246, 248];

export const GLASS_KEY = 'glass-tint';
export const DEFAULT_TINT = 0.6;

export const VARIANTS = Object.freeze(['light', 'dark']);

// Window border color passed to shaders/rounded-corners.frag (0..1 RGBA).
export const WINDOW_BORDER = Object.freeze({
    dark: Object.freeze([1.0, 1.0, 1.0, 0.20]),
    light: Object.freeze([0.0, 0.0, 0.0, 0.10]),
});

export function clamp(value, low, high) {
    return Math.min(high, Math.max(low, value));
}

export function round(value) {
    return Math.round(value * 1000) / 1000;
}

export function normalizeVariant(variant) {
    return variant === 'light' ? 'light' : 'dark';
}

export function resolveVariant(styleVariant, colorScheme, preferDark) {
    if (styleVariant === 'light' || styleVariant === 'dark')
        return styleVariant;
    return colorScheme === preferDark ? 'dark' : 'light';
}

export function glassPalette(tint = DEFAULT_TINT, variant = 'dark') {
    const t = clamp(Number.isFinite(tint) ? tint : DEFAULT_TINT, 0, 1);
    const v = normalizeVariant(variant);
    const dock = DOCK_COLORS[v];
    const dockRgb = [166, 158, 162].map((value, i) =>
        Math.round(value + (dock.rgb[i] - value) * t));

    if (v === 'light') {
        return {
            tint: t,
            variant: v,
            surface: round(0.62 + 0.35 * t),
            card: round(0.56 + 0.40 * t),
            module: round(0.25 + 0.40 * t),
            bar: round(0.02 + 0.60 * t * t),
            dock: round(0.34 + 0.56 * t),
            edge: round(0.14 - 0.04 * t),
            glassRgb: GLASS_RGB_LIGHT,
            barRgb: BAR_RGB_LIGHT,
            dockRgb,
            edgeRgb: [0, 0, 0],
            moduleRgb: [255, 255, 255],
            windowBorder: WINDOW_BORDER.light,
        };
    }

    return {
        tint: t,
        variant: v,
        surface: round(0.62 + 0.35 * t),
        card: round(0.70 + 0.22 * t),
        module: round(0.07 + 0.05 * t),
        bar: round(0.02 + 0.50 * t * t),
        dock: round(0.34 + 0.58 * t),
        edge: round(0.30 - 0.12 * t),
        glassRgb: GLASS_RGB,
        barRgb: BAR_RGB,
        dockRgb,
        edgeRgb: [255, 255, 255],
        moduleRgb: [255, 255, 255],
        windowBorder: WINDOW_BORDER.dark,
    };
}

export function barTint(tint = DEFAULT_TINT, variant = 'dark') {
    const p = glassPalette(tint, variant);
    return { rgb: [...p.barRgb], alpha: p.bar };
}

export function rgba([r, g, b], alpha) {
    return `rgba(${r}, ${g}, ${b}, ${round(alpha)})`;
}

export function glassRim(tint = DEFAULT_TINT, variant = 'dark') {
    const p = glassPalette(tint, variant);
    return {
        top: rgba([255, 255, 255], p.variant === 'light'
            ? 0.80 - 0.18 * p.tint : 0.40 - 0.14 * p.tint),
        bottom: rgba([0, 0, 0], p.variant === 'light'
            ? 0.16 - 0.04 * p.tint : 0.28 - 0.06 * p.tint),
    };
}

export function readTint(settings) {
    try {
        if (settings?.settings_schema?.has_key(GLASS_KEY))
            return settings.get_double(GLASS_KEY);
    } catch { /* fall back to default */ }
    return DEFAULT_TINT;
}

export function parseHexRgb(hex) {
    if (typeof hex !== 'string')
        return null;
    const m = /^#([0-9a-fA-F]{6})$/.exec(hex.trim());
    if (!m)
        return null;
    const n = parseInt(m[1], 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

export function mixRgb(a, b, t) {
    const u = clamp(t, 0, 1);
    return [
        Math.round(a[0] + (b[0] - a[0]) * u),
        Math.round(a[1] + (b[1] - a[1]) * u),
        Math.round(a[2] + (b[2] - a[2]) * u),
    ];
}

export function hexFromRgb(rgb) {
    return `#${rgb.map(c => clamp(Math.round(c), 0, 255).toString(16).padStart(2, '0')).join('')}`;
}

export function matugenSurfaceOverrides(p, palette) {
    if (!palette || palette.active !== true)
        return null;
    const tokens = palette[p.variant];
    if (!tokens || typeof tokens !== 'object')
        return null;
    const primary = parseHexRgb(tokens.primary);
    const onPrimary = parseHexRgb(tokens.on_primary);
    const primaryContainer = parseHexRgb(tokens.primary_container);
    const surfaceContainer = parseHexRgb(tokens.surface_container);
    const surface = parseHexRgb(tokens.surface);
    if (!primary || !onPrimary)
        return null;

    const glassRgb = surfaceContainer
        ? mixRgb(p.glassRgb, surfaceContainer, p.variant === 'light' ? 0.22 : 0.28)
        : p.glassRgb;
    const barRgb = surface
        ? mixRgb(p.barRgb, surface, p.variant === 'light' ? 0.18 : 0.20)
        : p.barRgb;
    const primaryHex = hexFromRgb(primary);
    const onPrimaryHex = hexFromRgb(onPrimary);
    const darkTokens = palette.dark && typeof palette.dark === 'object' ? palette.dark : null;
    const darkPrimary = parseHexRgb(darkTokens?.primary) ?? primary;
    const darkOnPrimary = parseHexRgb(darkTokens?.on_primary) ?? onPrimary;
    const darkPrimaryHex = hexFromRgb(darkPrimary);
    const darkOnPrimaryHex = hexFromRgb(darkOnPrimary);
    const surfaceHex = hexFromRgb(surface ?? glassRgb);
    const containerHex = primaryContainer ? hexFromRgb(primaryContainer) : primaryHex;
    const linkHex = hexFromRgb(
        p.variant === 'light'
            ? mixRgb(primary, [0, 0, 0], 0.18)
            : mixRgb(primary, [255, 255, 255], 0.18));
    const linkHoverHex = hexFromRgb(
        p.variant === 'light'
            ? mixRgb(primary, [0, 0, 0], 0.10)
            : mixRgb(primary, [255, 255, 255], 0.26));
    const linkActiveHex = hexFromRgb(
        p.variant === 'light'
            ? mixRgb(primary, [0, 0, 0], 0.28)
            : mixRgb(primary, [255, 255, 255], 0.10));
    return {
        glassRgb,
        barRgb,
        primary,
        primaryHex,
        onPrimaryHex,
        darkPrimary,
        darkPrimaryHex,
        darkOnPrimaryHex,
        surfaceHex,
        containerHex,
        linkHex,
        linkHoverHex,
        linkActiveHex,
    };
}

// Single CSS rule formatter; skips null/undefined declarations and empty rules.
export function rule(selectors, declarations) {
    const body = Object.entries(declarations)
        .filter(([, value]) => value !== null && value !== undefined)
        .map(([property, value]) => `  ${property}: ${value};`);
    if (body.length === 0)
        return [];
    const list = Array.isArray(selectors) ? selectors : [selectors];
    return [`${list.join(',\n')} {`, ...body, '}'];
}
