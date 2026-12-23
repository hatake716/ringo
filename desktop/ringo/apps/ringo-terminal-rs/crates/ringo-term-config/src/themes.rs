//! Built-in color themes and lookup from `~/.config/ringo-terminal/themes/` / `~/.config/ghostty/themes/`.

use std::path::Path;

use ringo_vt::Rgb;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeColors {
    pub name: String,
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor_color: Rgb,
    pub cursor_text: Rgb,
    pub selection_background: Rgb,
    pub selection_foreground: Rgb,
    pub palette: [Rgb; 16],
}

fn h(s: &str) -> Rgb {
    Rgb::parse(s).unwrap_or(Rgb::new(0, 0, 0))
}

pub fn builtin_theme_names() -> &'static [&'static str] {
    &[
        "TokyoNight",
        "Catppuccin Mocha",
        "Catppuccin Latte",
        "Dracula",
        "Gruvbox Dark",
        "Gruvbox Light",
        "Nord",
        "Solarized Dark",
        "Solarized Light",
        "One Dark",
        "Rose Pine",
        "Kanagawa",
    ]
}

fn builtin_theme(name: &str) -> Option<ThemeColors> {
    let norm = name.trim().to_ascii_lowercase().replace(['-', '_'], " ");
    match norm.as_str() {
        "tokyonight" | "tokyo night" => Some(ThemeColors {
            name: "TokyoNight".into(),
            background: h("#1a1b26"),
            foreground: h("#c0caf5"),
            cursor_color: h("#c0caf5"),
            cursor_text: h("#1a1b26"),
            selection_background: h("#283457"),
            selection_foreground: h("#c0caf5"),
            palette: [
                h("#15161e"), h("#f7768e"), h("#9ece6a"), h("#e0af68"),
                h("#7aa2f7"), h("#bb9af7"), h("#7dcfff"), h("#a9b1d6"),
                h("#414868"), h("#f7768e"), h("#9ece6a"), h("#e0af68"),
                h("#7aa2f7"), h("#bb9af7"), h("#7dcfff"), h("#c0caf5"),
            ],
        }),
        "catppuccin mocha" => Some(ThemeColors {
            name: "Catppuccin Mocha".into(),
            background: h("#1e1e2e"),
            foreground: h("#cdd6f4"),
            cursor_color: h("#f5e0dc"),
            cursor_text: h("#1e1e2e"),
            selection_background: h("#585b70"),
            selection_foreground: h("#cdd6f4"),
            palette: [
                h("#45475a"), h("#f38ba8"), h("#a6e3a1"), h("#f9e2af"),
                h("#89b4fa"), h("#f5c2e7"), h("#94e2d5"), h("#bac2de"),
                h("#585b70"), h("#f38ba8"), h("#a6e3a1"), h("#f9e2af"),
                h("#89b4fa"), h("#f5c2e7"), h("#94e2d5"), h("#a6adc8"),
            ],
        }),
        "catppuccin latte" => Some(ThemeColors {
            name: "Catppuccin Latte".into(),
            background: h("#eff1f5"),
            foreground: h("#4c4f69"),
            cursor_color: h("#dc8a78"),
            cursor_text: h("#eff1f5"),
            selection_background: h("#acb0be"),
            selection_foreground: h("#4c4f69"),
            palette: [
                h("#5c5f77"), h("#d20f39"), h("#40a02b"), h("#df8e1d"),
                h("#1e66f5"), h("#ea76cb"), h("#179299"), h("#acb0be"),
                h("#6c6f85"), h("#d20f39"), h("#40a02b"), h("#df8e1d"),
                h("#1e66f5"), h("#ea76cb"), h("#179299"), h("#bcc0cc"),
            ],
        }),
        "dracula" => Some(ThemeColors {
            name: "Dracula".into(),
            background: h("#282a36"),
            foreground: h("#f8f8f2"),
            cursor_color: h("#f8f8f2"),
            cursor_text: h("#282a36"),
            selection_background: h("#44475a"),
            selection_foreground: h("#f8f8f2"),
            palette: [
                h("#21222c"), h("#ff5555"), h("#50fa7b"), h("#f1fa8c"),
                h("#bd93f9"), h("#ff79c6"), h("#8be9fd"), h("#f8f8f2"),
                h("#6272a4"), h("#ff6e6e"), h("#69ff94"), h("#ffffa5"),
                h("#d6acff"), h("#ff92df"), h("#a4ffff"), h("#ffffff"),
            ],
        }),
        "gruvbox dark" => Some(ThemeColors {
            name: "Gruvbox Dark".into(),
            background: h("#282828"),
            foreground: h("#ebdbb2"),
            cursor_color: h("#ebdbb2"),
            cursor_text: h("#282828"),
            selection_background: h("#504945"),
            selection_foreground: h("#ebdbb2"),
            palette: [
                h("#282828"), h("#cc241d"), h("#98971a"), h("#d79921"),
                h("#458588"), h("#b16286"), h("#689d6a"), h("#a89984"),
                h("#928374"), h("#fb4934"), h("#b8bb26"), h("#fabd2f"),
                h("#83a598"), h("#d3869b"), h("#8ec07c"), h("#ebdbb2"),
            ],
        }),
        "gruvbox light" => Some(ThemeColors {
            name: "Gruvbox Light".into(),
            background: h("#fbf1c7"),
            foreground: h("#3c3836"),
            cursor_color: h("#3c3836"),
            cursor_text: h("#fbf1c7"),
            selection_background: h("#d5c4a1"),
            selection_foreground: h("#3c3836"),
            palette: [
                h("#fbf1c7"), h("#cc241d"), h("#98971a"), h("#d79921"),
                h("#458588"), h("#b16286"), h("#689d6a"), h("#7c6f64"),
                h("#928374"), h("#9d0006"), h("#79740e"), h("#b57614"),
                h("#076678"), h("#8f3f71"), h("#427b58"), h("#3c3836"),
            ],
        }),
        "nord" => Some(ThemeColors {
            name: "Nord".into(),
            background: h("#2e3440"),
            foreground: h("#d8dee9"),
            cursor_color: h("#d8dee9"),
            cursor_text: h("#2e3440"),
            selection_background: h("#4c566a"),
            selection_foreground: h("#eceff4"),
            palette: [
                h("#3b4252"), h("#bf616a"), h("#a3be8c"), h("#ebcb8b"),
                h("#81a1c1"), h("#b48ead"), h("#88c0d0"), h("#e5e9f0"),
                h("#4c566a"), h("#bf616a"), h("#a3be8c"), h("#ebcb8b"),
                h("#81a1c1"), h("#b48ead"), h("#8fbcbb"), h("#eceff4"),
            ],
        }),
        "solarized dark" => Some(ThemeColors {
            name: "Solarized Dark".into(),
            background: h("#002b36"),
            foreground: h("#839496"),
            cursor_color: h("#93a1a1"),
            cursor_text: h("#002b36"),
            selection_background: h("#073642"),
            selection_foreground: h("#93a1a1"),
            palette: [
                h("#073642"), h("#dc322f"), h("#859900"), h("#b58900"),
                h("#268bd2"), h("#d33682"), h("#2aa198"), h("#eee8d5"),
                h("#586e75"), h("#cb4b16"), h("#586e75"), h("#657b83"),
                h("#839496"), h("#6c71c4"), h("#93a1a1"), h("#fdf6e3"),
            ],
        }),
        "solarized light" => Some(ThemeColors {
            name: "Solarized Light".into(),
            background: h("#fdf6e3"),
            foreground: h("#657b83"),
            cursor_color: h("#586e75"),
            cursor_text: h("#fdf6e3"),
            selection_background: h("#eee8d5"),
            selection_foreground: h("#586e75"),
            palette: [
                h("#073642"), h("#dc322f"), h("#859900"), h("#b58900"),
                h("#268bd2"), h("#d33682"), h("#2aa198"), h("#eee8d5"),
                h("#002b36"), h("#cb4b16"), h("#586e75"), h("#657b83"),
                h("#839496"), h("#6c71c4"), h("#93a1a1"), h("#fdf6e3"),
            ],
        }),
        "one dark" => Some(ThemeColors {
            name: "One Dark".into(),
            background: h("#282c34"),
            foreground: h("#abb2bf"),
            cursor_color: h("#528bff"),
            cursor_text: h("#282c34"),
            selection_background: h("#3e4451"),
            selection_foreground: h("#ffffff"),
            palette: [
                h("#282c34"), h("#e06c75"), h("#98c379"), h("#e5c07b"),
                h("#61afef"), h("#c678dd"), h("#56b6c2"), h("#abb2bf"),
                h("#5c6370"), h("#e06c75"), h("#98c379"), h("#e5c07b"),
                h("#61afef"), h("#c678dd"), h("#56b6c2"), h("#ffffff"),
            ],
        }),
        "rose pine" => Some(ThemeColors {
            name: "Rose Pine".into(),
            background: h("#191724"),
            foreground: h("#e0def4"),
            cursor_color: h("#524f67"),
            cursor_text: h("#e0def4"),
            selection_background: h("#403d52"),
            selection_foreground: h("#e0def4"),
            palette: [
                h("#26233a"), h("#eb6f92"), h("#31748f"), h("#f6c177"),
                h("#9ccfd8"), h("#c4a7e7"), h("#ebbcba"), h("#e0def4"),
                h("#6e6a86"), h("#eb6f92"), h("#31748f"), h("#f6c177"),
                h("#9ccfd8"), h("#c4a7e7"), h("#ebbcba"), h("#e0def4"),
            ],
        }),
        "kanagawa" => Some(ThemeColors {
            name: "Kanagawa".into(),
            background: h("#1f1f28"),
            foreground: h("#dcd7ba"),
            cursor_color: h("#c8c093"),
            cursor_text: h("#1f1f28"),
            selection_background: h("#2d4f67"),
            selection_foreground: h("#c8c093"),
            palette: [
                h("#090618"), h("#c34043"), h("#76946a"), h("#c0a36e"),
                h("#7e9cd8"), h("#957fb8"), h("#6a9589"), h("#c8c093"),
                h("#727169"), h("#e82424"), h("#98bb6c"), h("#e6c384"),
                h("#7fb4ca"), h("#938aa9"), h("#7aa89f"), h("#dcd7ba"),
            ],
        }),
        _ => None,
    }
}

fn parse_theme_file(name: &str, path: &Path) -> Option<ThemeColors> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut theme = ThemeColors {
        name: name.to_string(),
        background: h("#16171c"),
        foreground: h("#f4f5f8"),
        cursor_color: h("#3584e4"),
        cursor_text: h("#ffffff"),
        selection_background: h("#3584e4"),
        selection_foreground: h("#ffffff"),
        palette: [
            h("#1e1f26"), h("#c01c28"), h("#2ec27e"), h("#f5c211"),
            h("#1e78e4"), h("#9841bb"), h("#0ab9dc"), h("#dedede"),
            h("#777777"), h("#ed333b"), h("#57e389"), h("#f8e45c"),
            h("#51a1ff"), h("#c061cb"), h("#4fd2fd"), h("#f4f5f8"),
        ],
    };

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"');
        match key {
            "background" => if let Some(c) = Rgb::parse(val) { theme.background = c; },
            "foreground" => if let Some(c) = Rgb::parse(val) { theme.foreground = c; },
            "cursor-color" => if let Some(c) = Rgb::parse(val) { theme.cursor_color = c; },
            "cursor-text" => if let Some(c) = Rgb::parse(val) { theme.cursor_text = c; },
            "selection-background" => if let Some(c) = Rgb::parse(val) { theme.selection_background = c; },
            "selection-foreground" => if let Some(c) = Rgb::parse(val) { theme.selection_foreground = c; },
            "palette" => {
                if let Some((idx_s, color_s)) = val.split_once('=') {
                    if let Ok(idx) = idx_s.trim().parse::<usize>() {
                        if idx < 16 {
                            if let Some(c) = Rgb::parse(color_s.trim()) {
                                theme.palette[idx] = c;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(theme)
}

/// Resolves a theme name (including Ghostty's `light:A,dark:B` syntax).
pub fn resolve_theme(spec: &str, dark: bool, config_home: &Path) -> Option<ThemeColors> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chosen = if trimmed.contains(',') || trimmed.starts_with("light:") || trimmed.starts_with("dark:") {
        let mut light_name = None;
        let mut dark_name = None;
        for part in trimmed.split(',') {
            let p = part.trim();
            if let Some(n) = p.strip_prefix("light:") {
                light_name = Some(n.trim());
            } else if let Some(n) = p.strip_prefix("dark:") {
                dark_name = Some(n.trim());
            }
        }
        if dark {
            dark_name.or(light_name)?
        } else {
            light_name.or(dark_name)?
        }
    } else {
        trimmed
    };

    for dir in [
        config_home.join("ringo-terminal").join("themes"),
        config_home.join("ghostty").join("themes"),
    ] {
        let p = dir.join(chosen);
        if p.is_file() {
            if let Some(t) = parse_theme_file(chosen, &p) {
                return Some(t);
            }
        }
    }
    builtin_theme(chosen)
}
