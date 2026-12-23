//! Bundled top 100 GitHub `neovim-colorscheme` color themes for manual accent settings.

use std::sync::OnceLock;

use ringo_common::manual_palette::{ManualModeColors, ManualPaletteConfig};
use serde::Deserialize;

const RAW_THEMES_JSON: &str = include_str!("neovim_themes.json");

#[derive(Debug, Clone, Deserialize)]
pub struct NeovimColorTheme {
    pub rank: u32,
    pub id: String,
    pub name: String,
    pub repo: String,
    pub stars: u32,
    pub default_mode: String,
    pub light: ManualModeColors,
    pub dark: ManualModeColors,
}

impl NeovimColorTheme {
    pub fn to_manual_palette(&self) -> ManualPaletteConfig {
        ManualPaletteConfig {
            theme: Some(self.id.clone()),
            light: self.light.clone(),
            dark: self.dark.clone(),
        }
    }

    pub fn colors_for_mode(&self, dark: bool) -> &ManualModeColors {
        if dark {
            &self.dark
        } else {
            &self.light
        }
    }
}

pub fn neovim_themes() -> &'static [NeovimColorTheme] {
    static THEMES: OnceLock<Vec<NeovimColorTheme>> = OnceLock::new();
    THEMES
        .get_or_init(|| {
            serde_json::from_str::<Vec<NeovimColorTheme>>(RAW_THEMES_JSON)
                .expect("bundled neovim_themes.json must be valid")
        })
        .as_slice()
}

pub fn find_theme(id: &str) -> Option<&'static NeovimColorTheme> {
    neovim_themes().iter().find(|t| t.id == id)
}

pub fn format_stars(stars: u32) -> String {
    if stars >= 1000 {
        let tenths = (stars as f64 / 100.0).round() / 10.0;
        format!("{tenths:.1}k")
    } else {
        stars.to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn is_hex6(s: &str) -> bool {
        s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
    }

    fn check_mode(label: &str, c: &ManualModeColors) {
        for role in [
            "primary",
            "on_primary",
            "secondary",
            "tertiary",
            "surface",
            "surface_container",
            "on_surface",
            "on_surface_variant",
            "outline",
            "error",
        ] {
            let val = c.get(role);
            assert!(is_hex6(val), "{label} role {role} invalid hex: {val}");
        }
    }

    #[test]
    fn bundled_themes_have_100_unique_sorted_valid_entries() {
        let themes = neovim_themes();
        assert_eq!(themes.len(), 100, "expected exactly 100 neovim themes");
        let mut ids = HashSet::new();
        let mut repos = HashSet::new();
        let mut prev_stars = u32::MAX;
        for (i, t) in themes.iter().enumerate() {
            assert_eq!(t.rank as usize, i + 1, "rank mismatch at {}", t.id);
            assert!(ids.insert(t.id.as_str()), "duplicate id: {}", t.id);
            assert!(repos.insert(t.repo.as_str()), "duplicate repo: {}", t.repo);
            assert!(
                t.stars <= prev_stars,
                "stars not descending at {}: {} > {}",
                t.repo,
                t.stars,
                prev_stars
            );
            prev_stars = t.stars;
            check_mode(&format!("{}/light", t.id), &t.light);
            check_mode(&format!("{}/dark", t.id), &t.dark);
        }
        assert!(find_theme("tokyonight").is_some());
    }
}
