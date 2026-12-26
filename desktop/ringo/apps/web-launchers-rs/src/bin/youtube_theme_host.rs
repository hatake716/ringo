//! Chromium Native Messaging stdio host & CLI providing current Ringo
//! desktop appearance, accent / Matugen / manual palette, and Liquid Glass
//! tint tokens to the YouTube desktop extension (`org.ringo.youtube_theme`).

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde::{Deserialize, Serialize};

const VERSION: &str = "1.0.16";
const MAX_STATE_BYTES: u64 = 262_144;
const MAX_NATIVE_MSG_BYTES: usize = 65_536;
const MAX_NATIVE_OUT_BYTES: usize = 1_048_576;
const DEFAULT_GLASS_TINT: f64 = 0.73;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgb(u8, u8, u8);

impl Rgb {
    fn parse_hex(raw: &str) -> Option<Self> {
        let t = raw.trim();
        let hex = t.strip_prefix('#')?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self(r, g, b))
    }

    fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    fn to_rgba(self, alpha: f64) -> String {
        let a = alpha.clamp(0.0, 1.0);
        format!("rgba({}, {}, {}, {:.3})", self.0, self.1, self.2, a)
    }

    fn mix(self, other: Self, t: f64) -> Self {
        let u = t.clamp(0.0, 1.0);
        Self(
            (self.0 as f64 + (other.0 as f64 - self.0 as f64) * u)
                .round()
                .clamp(0.0, 255.0) as u8,
            (self.1 as f64 + (other.1 as f64 - self.1 as f64) * u)
                .round()
                .clamp(0.0, 255.0) as u8,
            (self.2 as f64 + (other.2 as f64 - self.2 as f64) * u)
                .round()
                .clamp(0.0, 255.0) as u8,
        )
    }

    fn luminance(self) -> f64 {
        let lin = |c: u8| {
            let s = c as f64 / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.0) + 0.7152 * lin(self.1) + 0.0722 * lin(self.2)
    }

    fn contrast_ratio(self, other: Self) -> f64 {
        let l1 = self.luminance();
        let l2 = other.luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct ModeTokens {
    accent: String,
    on_accent: String,
    accent_text: String,
    accent_soft: String,
    window_bg: String,
    view_bg: String,
    header_bg: String,
    sidebar_bg: String,
    card_bg: String,
    dialog_bg: String,
    fg: String,
    fg_muted: String,
    fg_tertiary: String,
    border: String,
    border_strong: String,
    sep: String,
    hover: String,
    active: String,
    capsule_bg: String,
    capsule_hover: String,
    field_bg: String,
    highlight: String,
    error: String,
    success: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct RingoThemePayload {
    version: u32,
    appearance: String,
    glass_tint: f64,
    accent_mode: String,
    accent_name: String,
    light: ModeTokens,
    dark: ModeTokens,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct PaletteModeJson {
    #[serde(default)]
    primary: Option<String>,
    #[serde(default)]
    on_primary: Option<String>,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    surface_container_lowest: Option<String>,
    #[serde(default)]
    surface_container_low: Option<String>,
    #[serde(default)]
    surface_container: Option<String>,
    #[serde(default)]
    surface_container_high: Option<String>,
    #[serde(default)]
    on_surface: Option<String>,
    #[serde(default)]
    on_surface_variant: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct MatugenPaletteJson {
    #[serde(default)]
    active: bool,
    #[serde(default)]
    light: Option<PaletteModeJson>,
    #[serde(default)]
    dark: Option<PaletteModeJson>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ManualPaletteJson {
    #[serde(default)]
    light: Option<PaletteModeJson>,
    #[serde(default)]
    dark: Option<PaletteModeJson>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct AccentJson {
    #[serde(default)]
    native: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    light: Option<String>,
    #[serde(default)]
    hex: Option<String>,
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Debug, Clone)]
struct DesktopGSettings {
    appearance: String,
    native_accent: String,
    accent_choice: String,
    multicolor_native: String,
    glass_tint: f64,
    manual_palette_raw: Option<String>,
}

impl Default for DesktopGSettings {
    fn default() -> Self {
        Self {
            appearance: "light".to_string(),
            native_accent: "blue".to_string(),
            accent_choice: "multicolor".to_string(),
            multicolor_native: String::new(),
            glass_tint: DEFAULT_GLASS_TINT,
            manual_palette_raw: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PaletteInput {
    accent: Rgb,
    on_primary: Option<Rgb>,
    window_bg: Rgb,
    view_bg: Rgb,
    surface_chrome: Rgb,
    surface_sidebar: Rgb,
    surface_card: Rgb,
    surface_dialog: Rgb,
    fg: Rgb,
    fg_muted: Rgb,
    error: Rgb,
    success: Rgb,
}

fn round3(v: f64) -> f64 {
    (v.clamp(0.0, 1.0) * 1000.0).round() / 1000.0
}

fn card_alpha(t: f64, dark: bool) -> f64 {
    let u = t.clamp(0.0, 1.0);
    round3(if dark { 0.75 + 0.22 * u } else { 0.62 + 0.35 * u })
}

fn header_alpha(t: f64, dark: bool) -> f64 {
    let u = t.clamp(0.0, 1.0);
    round3(if dark { 0.68 + 0.24 * u } else { 0.58 + 0.32 * u })
}

fn sidebar_alpha(t: f64, dark: bool) -> f64 {
    let u = t.clamp(0.0, 1.0);
    round3(if dark { 0.72 + 0.22 * u } else { 0.64 + 0.30 * u })
}

fn dialog_alpha(t: f64, dark: bool) -> f64 {
    let u = t.clamp(0.0, 1.0);
    round3(if dark { 0.82 + 0.15 * u } else { 0.78 + 0.19 * u })
}

fn normalize_accent_name(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "teal" => "teal",
        "green" => "green",
        "yellow" => "yellow",
        "orange" => "orange",
        "red" => "red",
        "pink" => "pink",
        "purple" => "purple",
        "slate" | "graphite" => "slate",
        _ => "blue",
    }
}

fn fixed_accent_pair(native: &str) -> (Rgb, Rgb) {
    let (light_hex, dark_hex) = match normalize_accent_name(native) {
        "teal" => ("#2190a4", "#5fb0be"),
        "green" => ("#3a944a", "#71b27d"),
        "yellow" => ("#c88800", "#d7a947"),
        "orange" => ("#ed5b00", "#f28947"),
        "red" => ("#e62d42", "#ed6877"),
        "pink" => ("#d56199", "#e18db6"),
        "purple" => ("#9141ac", "#b076c3"),
        "slate" => ("#6f8396", "#97a6b3"),
        _ => ("#3584e4", "#6ea6ec"),
    };
    (
        Rgb::parse_hex(light_hex).expect("valid hex"),
        Rgb::parse_hex(dark_hex).expect("valid hex"),
    )
}

fn compute_on_accent(accent: Rgb, candidate: Option<Rgb>) -> Rgb {
    if let Some(c) = candidate {
        if c.contrast_ratio(accent) >= 4.5 {
            return c;
        }
    }
    if accent.luminance() > 0.36 {
        Rgb(0x1c, 0x1c, 0x1e)
    } else {
        Rgb(0xff, 0xff, 0xff)
    }
}

fn compute_accent_text(accent: Rgb, surface: Rgb, dark: bool) -> Rgb {
    if accent.contrast_ratio(surface) >= 4.5 {
        return accent;
    }
    let target = if dark { Rgb(255, 255, 255) } else { Rgb(0, 0, 0) };
    for step in 1..=20 {
        let candidate = accent.mix(target, step as f64 * 0.05);
        if candidate.contrast_ratio(surface) >= 4.5 {
            return candidate;
        }
    }
    target
}

fn default_palette_input(dark: bool, accent: Rgb) -> PaletteInput {
    if dark {
        PaletteInput {
            accent,
            on_primary: None,
            window_bg: Rgb(18, 20, 27),
            view_bg: Rgb(16, 18, 24),
            surface_chrome: Rgb(38, 41, 51),
            surface_sidebar: Rgb(42, 45, 56),
            surface_card: Rgb(38, 41, 49),
            surface_dialog: Rgb(42, 45, 56),
            fg: Rgb(242, 244, 248),
            fg_muted: Rgb(176, 182, 194),
            error: Rgb(255, 69, 58),
            success: Rgb(48, 209, 88),
        }
    } else {
        PaletteInput {
            accent,
            on_primary: None,
            window_bg: Rgb(245, 245, 247),
            view_bg: Rgb(255, 255, 255),
            surface_chrome: Rgb(246, 246, 248),
            surface_sidebar: Rgb(239, 239, 244),
            surface_card: Rgb(246, 246, 248),
            surface_dialog: Rgb(250, 250, 252),
            fg: Rgb(28, 28, 30),
            fg_muted: Rgb(92, 92, 102),
            error: Rgb(230, 45, 66),
            success: Rgb(40, 167, 69),
        }
    }
}

fn apply_palette_mode(base: PaletteInput, tok: &PaletteModeJson, dark: bool) -> PaletteInput {
    let opt_hex = |s: &Option<String>| s.as_deref().and_then(Rgb::parse_hex);
    let accent = opt_hex(&tok.primary).unwrap_or(base.accent);
    let on_primary = opt_hex(&tok.on_primary).or(base.on_primary);
    let surface = opt_hex(&tok.surface)
        .or_else(|| opt_hex(&tok.background))
        .unwrap_or(base.window_bg);
    let window_bg = opt_hex(&tok.background).unwrap_or(surface);
    let view_bg = if dark {
        opt_hex(&tok.surface_container_lowest).unwrap_or(window_bg)
    } else {
        opt_hex(&tok.surface_container_lowest).unwrap_or(Rgb(255, 255, 255))
    };
    let surface_low = opt_hex(&tok.surface_container_low).unwrap_or(surface);
    let surface_mid = opt_hex(&tok.surface_container).unwrap_or(surface_low);
    let surface_high = opt_hex(&tok.surface_container_high).unwrap_or(surface_mid);

    PaletteInput {
        accent,
        on_primary,
        window_bg,
        view_bg,
        surface_chrome: surface_low,
        surface_sidebar: surface_low,
        surface_card: surface_mid,
        surface_dialog: surface_high,
        fg: opt_hex(&tok.on_surface).unwrap_or(base.fg),
        fg_muted: opt_hex(&tok.on_surface_variant).unwrap_or(base.fg_muted),
        error: opt_hex(&tok.error).unwrap_or(base.error),
        success: base.success,
    }
}

fn build_mode_tokens(dark: bool, glass_tint: f64, input: PaletteInput) -> ModeTokens {
    let on_accent = compute_on_accent(input.accent, input.on_primary);
    let accent_text = compute_accent_text(input.accent, input.surface_card, dark);
    let capsule_bg = Rgb(255, 255, 255).to_rgba(if dark { 0.085 } else { 0.780 });
    let capsule_hover = if dark {
        Rgb(255, 255, 255).to_rgba(0.145)
    } else {
        input.surface_chrome.to_rgba(0.940)
    };

    ModeTokens {
        accent: input.accent.to_hex(),
        on_accent: on_accent.to_hex(),
        accent_text: accent_text.to_hex(),
        accent_soft: input.accent.to_rgba(if dark { 0.200 } else { 0.130 }),
        window_bg: input.window_bg.to_hex(),
        view_bg: input.view_bg.to_hex(),
        header_bg: input.surface_chrome.to_rgba(header_alpha(glass_tint, dark)),
        sidebar_bg: input.surface_sidebar.to_rgba(sidebar_alpha(glass_tint, dark)),
        card_bg: input.surface_card.to_rgba(card_alpha(glass_tint, dark)),
        dialog_bg: input.surface_dialog.to_rgba(dialog_alpha(glass_tint, dark)),
        fg: input.fg.to_hex(),
        fg_muted: input.fg_muted.to_hex(),
        fg_tertiary: input.fg.to_rgba(if dark { 0.360 } else { 0.380 }),
        border: input.fg.to_rgba(if dark { 0.130 } else { 0.100 }),
        border_strong: input.fg.to_rgba(if dark { 0.220 } else { 0.170 }),
        sep: input.fg.to_rgba(if dark { 0.100 } else { 0.080 }),
        hover: input.fg.to_rgba(if dark { 0.075 } else { 0.050 }),
        active: input.fg.to_rgba(if dark { 0.130 } else { 0.090 }),
        capsule_bg,
        capsule_hover,
        field_bg: input.fg.to_rgba(if dark { 0.080 } else { 0.055 }),
        highlight: Rgb(255, 255, 255).to_rgba(if dark { 0.110 } else { 0.820 }),
        error: input.error.to_hex(),
        success: input.success.to_hex(),
    }
}

fn is_multicolor_active(gs: &DesktopGSettings) -> bool {
    if !gs.accent_choice.trim().eq_ignore_ascii_case("multicolor") {
        return false;
    }
    if gs.multicolor_native.trim().is_empty() {
        return true;
    }
    normalize_accent_name(&gs.native_accent) == normalize_accent_name(&gs.multicolor_native)
}

fn is_manual_active(gs: &DesktopGSettings) -> bool {
    if !gs.accent_choice.trim().eq_ignore_ascii_case("manual") {
        return false;
    }
    if gs.multicolor_native.trim().is_empty() {
        return true;
    }
    normalize_accent_name(&gs.native_accent) == normalize_accent_name(&gs.multicolor_native)
}

fn resolve_theme_from_inputs(
    gs: &DesktopGSettings,
    matugen_raw: Option<&str>,
    accent_raw: Option<&str>,
) -> RingoThemePayload {
    let t = if gs.glass_tint.is_finite() {
        gs.glass_tint.clamp(0.0, 1.0)
    } else {
        DEFAULT_GLASS_TINT
    };
    let effective_native = normalize_accent_name(
        if !gs.accent_choice.trim().is_empty()
            && !gs.accent_choice.eq_ignore_ascii_case("multicolor")
            && !gs.accent_choice.eq_ignore_ascii_case("manual")
        {
            &gs.accent_choice
        } else {
            &gs.native_accent
        },
    );
    let (mut light_accent, mut dark_accent) = fixed_accent_pair(effective_native);
    let mut light_in = default_palette_input(false, light_accent);
    let mut dark_in = default_palette_input(true, dark_accent);
    let mut accent_mode = "fixed".to_string();

    if is_multicolor_active(gs) {
        if let Some(raw) = matugen_raw {
            if let Ok(pal) = serde_json::from_str::<MatugenPaletteJson>(raw) {
                if pal.active {
                    accent_mode = "multicolor".to_string();
                    if let Some(ref lt) = pal.light {
                        light_in = apply_palette_mode(light_in, lt, false);
                    }
                    if let Some(ref dk) = pal.dark {
                        dark_in = apply_palette_mode(dark_in, dk, true);
                    }
                }
            }
        }
    } else if is_manual_active(gs) {
        if let Some(raw) = gs.manual_palette_raw.as_deref() {
            if let Ok(pal) = serde_json::from_str::<ManualPaletteJson>(raw) {
                accent_mode = "manual".to_string();
                if let Some(ref lt) = pal.light {
                    light_in = apply_palette_mode(light_in, lt, false);
                }
                if let Some(ref dk) = pal.dark {
                    dark_in = apply_palette_mode(dark_in, dk, true);
                }
            }
        }
    }

    if accent_mode == "fixed" {
        if let Some(raw) = accent_raw {
            if let Ok(acc) = serde_json::from_str::<AccentJson>(raw) {
                let is_dynamic_file = matches!(
                    acc.mode.as_deref().map(str::trim),
                    Some("multicolor" | "manual")
                );
                let native_matches = acc
                    .native
                    .as_deref()
                    .map(normalize_accent_name)
                    == Some(effective_native);
                if !is_dynamic_file && native_matches {
                    if let Some(lt) = acc.light.as_deref().and_then(Rgb::parse_hex) {
                        light_accent = lt;
                    } else if let Some(c) = acc
                        .color
                        .as_deref()
                        .or(acc.hex.as_deref())
                        .and_then(Rgb::parse_hex)
                    {
                        light_accent = c;
                    }
                    if let Some(dk) = acc
                        .color
                        .as_deref()
                        .or(acc.hex.as_deref())
                        .and_then(Rgb::parse_hex)
                    {
                        dark_accent = dk;
                    }
                    light_in.accent = light_accent;
                    dark_in.accent = dark_accent;
                }
            }
        }
    }

    let appearance = if gs.appearance == "dark" {
        "dark".to_string()
    } else {
        "light".to_string()
    };

    RingoThemePayload {
        version: 1,
        appearance,
        glass_tint: round3(t),
        accent_mode,
        accent_name: effective_native.to_string(),
        light: build_mode_tokens(false, t, light_in),
        dark: build_mode_tokens(true, t, dark_in),
    }
}

fn read_regular_file_bounded(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_STATE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"));
            home.join(".local").join("state")
        });
    base.join("ringo-appearance-apply")
}

fn strip_gsettings_quotes(raw: &str) -> &str {
    let s = raw.trim();
    s.strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .unwrap_or(s)
}

fn query_gsettings(schema: &str, key: &str, schema_dir: Option<&str>) -> Option<String> {
    let mut cmd = Command::new("gsettings");
    cmd.args(["get", schema, key]);
    if let Some(dir) = schema_dir.filter(|d| !d.is_empty()) {
        cmd.env("GSETTINGS_SCHEMA_DIR", dir);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let cleaned = strip_gsettings_quotes(&text).to_string();
    Some(cleaned)
}

fn read_live_gsettings() -> DesktopGSettings {
    let mut gs = DesktopGSettings::default();
    let desktop_schema_dir = std::env::var("RINGO_DESKTOP_SCHEMA_DIR").ok();
    let dir_ref = desktop_schema_dir.as_deref();

    if let Some(cs) = query_gsettings("org.gnome.desktop.interface", "color-scheme", None) {
        if cs == "prefer-dark" {
            gs.appearance = "dark".to_string();
        }
    }
    if let Some(ac) = query_gsettings("org.gnome.desktop.interface", "accent-color", None) {
        gs.native_accent = normalize_accent_name(&ac).to_string();
    }
    if let Some(choice) = query_gsettings(
        "org.ringo.shell.extensions.desktop",
        "accent-color-choice",
        dir_ref,
    ) {
        gs.accent_choice = choice;
    }
    if let Some(mc_native) = query_gsettings(
        "org.ringo.shell.extensions.desktop",
        "multicolor-native-accent",
        dir_ref,
    ) {
        gs.multicolor_native = mc_native;
    }
    if let Some(tint_s) = query_gsettings("org.ringo.shell.extensions.desktop", "glass-tint", dir_ref)
    {
        if let Ok(v) = tint_s.parse::<f64>() {
            if v.is_finite() {
                gs.glass_tint = v.clamp(0.0, 1.0);
            }
        }
    }
    if let Some(manual_s) = query_gsettings(
        "org.ringo.shell.extensions.desktop",
        "manual-accent-palette",
        dir_ref,
    ) {
        let trimmed = manual_s.trim();
        if !trimmed.is_empty() {
            gs.manual_palette_raw = Some(trimmed.to_string());
        }
    }
    gs
}

fn resolve_live_theme() -> RingoThemePayload {
    let gs = read_live_gsettings();
    let dir = state_dir();
    let matugen_raw = read_regular_file_bounded(&dir.join("matugen-palette.json"));
    let accent_raw = read_regular_file_bounded(&dir.join("accent.json"));
    resolve_theme_from_inputs(&gs, matugen_raw.as_deref(), accent_raw.as_deref())
}

fn read_native_message<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut len_buf = [0u8; 4];
    let mut filled = 0usize;
    while filled < 4 {
        match reader.read(&mut len_buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(None);
                }
                return Err("truncated native message length header".to_string());
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_NATIVE_MSG_BYTES {
        return Err(format!("native message exceeds {MAX_NATIVE_MSG_BYTES} bytes"));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).map_err(|e| e.to_string())?;
    Ok(Some(payload))
}

fn write_native_message<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), String> {
    if payload.len() > MAX_NATIVE_OUT_BYTES {
        return Err("outgoing native message exceeds limit".to_string());
    }
    let header = (payload.len() as u32).to_le_bytes();
    writer.write_all(&header).map_err(|e| e.to_string())?;
    writer.write_all(payload).map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}

fn run_stdio_loop<R: Read, W: Write>(reader: &mut R, writer: &mut W) -> Result<(), String> {
    while let Some(_req) = read_native_message(reader)? {
        let payload = resolve_live_theme();
        let json = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        write_native_message(writer, &json)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        match first.as_str() {
            "-h" | "--help" => {
                println!("usage: youtube-theme-host [-h] [--version] [--dump]");
                return ExitCode::SUCCESS;
            }
            "--version" => {
                println!("{VERSION}");
                return ExitCode::SUCCESS;
            }
            "--dump" => {
                let theme = resolve_live_theme();
                match serde_json::to_string_pretty(&theme) {
                    Ok(json) => {
                        println!("{json}");
                        return ExitCode::SUCCESS;
                    }
                    Err(err) => {
                        eprintln!("テーマ出力に失敗しました: {err}");
                        return ExitCode::from(1);
                    }
                }
            }
            other => {
                eprintln!("youtube-theme-host: unrecognized arguments: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(stdout.lock());
    match run_stdio_loop(&mut reader, &mut writer) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("youtube-theme-host: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn resolves_matugen_multicolor_palette_and_glass_tint() {
        let matugen = r##"{
          "version": 1,
          "active": true,
          "light": {
            "primary": "#006971",
            "on_primary": "#ffffff",
            "background": "#f5fafb",
            "surface": "#f5fafb",
            "surface_container_lowest": "#ffffff",
            "surface_container_low": "#eff5f5",
            "surface_container": "#e9efef",
            "surface_container_high": "#e3e9ea",
            "on_surface": "#161d1d",
            "on_surface_variant": "#3f4849",
            "error": "#ba1a1a"
          },
          "dark": {
            "primary": "#81d4dc",
            "on_primary": "#00363b",
            "background": "#0e1415",
            "surface": "#0e1415",
            "surface_container_lowest": "#090f10",
            "surface_container_low": "#161d1d",
            "surface_container": "#1a2121",
            "surface_container_high": "#252b2c",
            "on_surface": "#dee4e4",
            "on_surface_variant": "#bec8c9",
            "error": "#ffb4ab"
          }
        }"##;
        let gs = DesktopGSettings {
            appearance: "light".into(),
            native_accent: "teal".into(),
            accent_choice: "multicolor".into(),
            multicolor_native: "teal".into(),
            glass_tint: 0.73,
            manual_palette_raw: None,
        };
        let payload = resolve_theme_from_inputs(&gs, Some(matugen), None);
        assert_eq!(payload.version, 1);
        assert_eq!(payload.appearance, "light");
        assert_eq!(payload.accent_mode, "multicolor");
        assert_eq!(payload.accent_name, "teal");
        assert_eq!(payload.light.accent, "#006971");
        assert_eq!(payload.light.on_accent, "#ffffff");
        assert_eq!(payload.light.window_bg, "#f5fafb");
        assert_eq!(payload.light.view_bg, "#ffffff");
        assert_eq!(payload.dark.accent, "#81d4dc");
        assert_eq!(payload.dark.on_accent, "#00363b");
        assert_eq!(payload.dark.window_bg, "#0e1415");
        assert!(payload.light.card_bg.starts_with("rgba(233, 239, 239, 0.876)"));
        assert!(payload.dark.card_bg.starts_with("rgba(26, 33, 33, 0.911)"));
    }

    #[test]
    fn resolves_manual_palette() {
        let manual = r##"{
          "light": {"primary": "#0079fe", "on_primary": "#ffffff", "surface": "#f5f5f7", "surface_container": "#e9e9ee", "on_surface": "#1c1c1e", "on_surface_variant": "#5c5c66", "error": "#e62d42"},
          "dark": {"primary": "#7aa2f7", "on_primary": "#1a1b26", "surface": "#1a1b26", "surface_container": "#24283b", "on_surface": "#c0caf5", "on_surface_variant": "#565f89", "error": "#f7768e"}
        }"##;
        let gs = DesktopGSettings {
            appearance: "dark".into(),
            native_accent: "blue".into(),
            accent_choice: "manual".into(),
            multicolor_native: String::new(),
            glass_tint: 0.5,
            manual_palette_raw: Some(manual.to_string()),
        };
        let payload = resolve_theme_from_inputs(&gs, None, None);
        assert_eq!(payload.appearance, "dark");
        assert_eq!(payload.accent_mode, "manual");
        assert_eq!(payload.light.accent, "#0079fe");
        assert_eq!(payload.dark.accent, "#7aa2f7");
        assert_eq!(payload.dark.on_accent, "#1a1b26");
        assert_eq!(payload.dark.window_bg, "#1a1b26");
    }

    #[test]
    fn fixed_accent_rejects_stale_accent_json_and_accepts_matching() {
        let gs = DesktopGSettings {
            appearance: "light".into(),
            native_accent: "purple".into(),
            accent_choice: "purple".into(),
            multicolor_native: String::new(),
            glass_tint: 0.0,
            manual_palette_raw: None,
        };
        // Stale multicolor accent.json must be ignored.
        let stale_mc = r##"{"native":"purple","color":"#ff0000","light":"#ff0000","mode":"multicolor"}"##;
        let p1 = resolve_theme_from_inputs(&gs, None, Some(stale_mc));
        assert_eq!(p1.accent_mode, "fixed");
        assert_eq!(p1.light.accent, "#9141ac");
        assert_eq!(p1.dark.accent, "#b076c3");
        // Verify alpha at t=0.0 matches APPEARANCE.md (0.620 light / 0.750 dark).
        assert!(p1.light.card_bg.ends_with("0.620)"));
        assert!(p1.dark.card_bg.ends_with("0.750)"));

        // Matching fixed accent.json is honored.
        let matching = r##"{"native":"purple","color":"#c061cb","light":"#813d9c","mode":"fixed"}"##;
        let p2 = resolve_theme_from_inputs(&gs, None, Some(matching));
        assert_eq!(p2.light.accent, "#813d9c");
        assert_eq!(p2.dark.accent, "#c061cb");
    }

    #[test]
    fn enforces_wcag_contrast_for_accent_text() {
        let bg_light = Rgb(246, 246, 248);
        let bright_yellow = Rgb(255, 220, 40);
        let adjusted = compute_accent_text(bright_yellow, bg_light, false);
        assert!(adjusted.contrast_ratio(bg_light) >= 4.5);

        let bg_dark = Rgb(38, 41, 49);
        let dark_blue = Rgb(20, 40, 120);
        let adjusted_dark = compute_accent_text(dark_blue, bg_dark, true);
        assert!(adjusted_dark.contrast_ratio(bg_dark) >= 4.5);
    }

    #[test]
    fn native_messaging_framing_roundtrips_and_rejects_oversized() {
        let req = br#"{"type":"get-theme"}"#;
        let mut wire = Vec::new();
        write_native_message(&mut wire, req).unwrap();
        let mut cur = Cursor::new(wire);
        let decoded = read_native_message(&mut cur).unwrap().unwrap();
        assert_eq!(decoded, req);
        assert!(read_native_message(&mut cur).unwrap().is_none());

        // Oversized frame (> 65536 bytes) must be rejected.
        let bad_len = ((MAX_NATIVE_MSG_BYTES + 1) as u32).to_le_bytes();
        let mut bad_cur = Cursor::new(bad_len.to_vec());
        assert!(read_native_message(&mut bad_cur).is_err());

        // Partial header must fail cleanly.
        let mut short_cur = Cursor::new(vec![1u8, 0]);
        assert!(read_native_message(&mut short_cur).is_err());
    }
}
