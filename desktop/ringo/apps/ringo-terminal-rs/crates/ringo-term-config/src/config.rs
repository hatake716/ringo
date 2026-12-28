//! Ghostty-compatible config loader with defaults matching the user's current Ghostty setup.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ringo_vt::Rgb;

use crate::keybind::{default_keybindings, Action, KeyBinding};

/// Default configuration written to `~/.config/ringo-terminal/config` on first launch.
/// Mirrors the user's current `~/.config/ghostty/config` (with duplicate lines cleaned up).
pub const DEFAULT_RINGO_TERMINAL_CONFIG: &str = "\
# ringo-terminal configuration (initialized from current Ghostty defaults).
# Leave `command` unset so fish runs interactiveShellInit (fastfetch).

maximize = false
clipboard-read = allow
window-subtitle = working-directory
window-inherit-working-directory = true
# Background translucency syncs with Ringo System Settings (Appearance -> Transparency)
# when `ringo-glass-tint-sync = true`; `background-opacity` acts as fallback (or set 1.0
# to force a fully opaque terminal).
background-opacity = 0.92
ringo-glass-tint-sync = true
font-size = 11
font-thicken = true
# macOS SF Mono is derived from Fira Mono; Nerd Font adds icons and Migu 1M handles Japanese.
font-family = FiraMono Nerd Font Mono
font-family = Migu 1M
adjust-cell-height = 2
keybind = ctrl+h=goto_split:left
keybind = ctrl+l=goto_split:right
mouse-hide-while-typing = true
mouse-shift-capture = true
right-click-action = context-menu
macos-titlebar-style = tabs

# Sync color palette with Ringo system accent color (fixed 9 colors / Matugen / manual).
ringo-accent-sync = true
config-file = ?ringo-accent.conf
";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClipboardPolicy {
    Deny,
    #[default]
    Allow,
    Ask,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubtitleMode {
    False,
    #[default]
    WorkingDirectory,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RightClickAction {
    #[default]
    ContextMenu,
    Paste,
    Copy,
    CopyOrPaste,
    Ignore,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TitlebarStyle {
    Native,
    #[default]
    Tabs,
    Transparent,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorStyleCfg {
    #[default]
    Block,
    Bar,
    Underline,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub font_families: Vec<String>,
    pub font_size: f64,
    pub font_thicken: bool,
    pub adjust_cell_height: i32,
    pub adjust_cell_width: i32,
    pub theme: Option<String>,
    pub background: Option<Rgb>,
    pub foreground: Option<Rgb>,
    pub cursor_color: Option<Rgb>,
    pub cursor_text: Option<Rgb>,
    pub cursor_style: CursorStyleCfg,
    pub cursor_style_blink: bool,
    pub selection_background: Option<Rgb>,
    pub selection_foreground: Option<Rgb>,
    pub palette: [Option<Rgb>; 16],
    pub background_opacity: f64,
    pub window_padding_x: i32,
    pub window_padding_y: i32,
    pub window_decoration: bool,
    pub window_subtitle: SubtitleMode,
    pub window_inherit_working_directory: bool,
    pub window_width: i32,
    pub window_height: i32,
    pub maximize: bool,
    pub fullscreen: bool,
    pub scrollback_limit: usize,
    pub clipboard_read: ClipboardPolicy,
    pub clipboard_write: ClipboardPolicy,
    pub copy_on_select: bool,
    pub mouse_hide_while_typing: bool,
    pub mouse_shift_capture: bool,
    pub right_click_action: RightClickAction,
    pub confirm_close_surface: bool,
    pub wait_after_command: bool,
    pub command: Option<String>,
    pub working_directory: Option<String>,
    pub term: String,
    pub unfocused_split_opacity: f64,
    pub split_divider_color: Option<Rgb>,
    pub titlebar_style: TitlebarStyle,
    pub gtk_titlebar: bool,
    pub gtk_custom_css: Vec<String>,
    pub ringo_accent_sync: bool,
    pub ringo_glass_tint_sync: bool,
    pub ringo_sidebar: bool,
    pub ringo_sidebar_width: i32,
    pub ringo_sidebar_show_siblings: bool,
    pub cli_background_opacity_override: Option<f64>,
    pub cli_sidebar_override: Option<bool>,
    pub cli_sidebar_width_override: Option<i32>,
    pub cli_sidebar_show_siblings_override: Option<bool>,
    pub keybinds: Vec<KeyBinding>,
    pub config_warnings: Vec<String>,
    pub loaded_files: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_families: vec![
                "FiraMono Nerd Font Mono".to_string(),
                "Migu 1M".to_string(),
            ],
            font_size: 11.0,
            font_thicken: true,
            adjust_cell_height: 2,
            adjust_cell_width: 0,
            theme: None,
            background: None,
            foreground: None,
            cursor_color: None,
            cursor_text: None,
            cursor_style: CursorStyleCfg::Block,
            cursor_style_blink: true,
            selection_background: None,
            selection_foreground: None,
            palette: [None; 16],
            background_opacity: 0.92,
            window_padding_x: 8,
            window_padding_y: 6,
            window_decoration: true,
            window_subtitle: SubtitleMode::WorkingDirectory,
            window_inherit_working_directory: true,
            window_width: 110,
            window_height: 32,
            maximize: false,
            fullscreen: false,
            scrollback_limit: 10_000,
            clipboard_read: ClipboardPolicy::Allow,
            clipboard_write: ClipboardPolicy::Allow,
            copy_on_select: false,
            mouse_hide_while_typing: true,
            mouse_shift_capture: true,
            right_click_action: RightClickAction::ContextMenu,
            confirm_close_surface: false,
            wait_after_command: false,
            command: None,
            working_directory: None,
            term: "xterm-256color".to_string(),
            unfocused_split_opacity: 0.85,
            split_divider_color: None,
            titlebar_style: TitlebarStyle::Tabs,
            gtk_titlebar: true,
            gtk_custom_css: Vec::new(),
            ringo_accent_sync: true,
            ringo_glass_tint_sync: true,
            ringo_sidebar: true,
            ringo_sidebar_width: 240,
            ringo_sidebar_show_siblings: false,
            cli_background_opacity_override: None,
            cli_sidebar_override: None,
            cli_sidebar_width_override: None,
            cli_sidebar_show_siblings_override: None,
            keybinds: default_keybindings(),
            config_warnings: Vec::new(),
            loaded_files: Vec::new(),
        }
    }
}

pub fn default_config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".config")
        })
}

pub fn default_state_home() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".local/state")
        })
}

pub fn main_config_path(config_home: &Path) -> PathBuf {
    config_home.join("ringo-terminal").join("config")
}

/// Seeds `~/.config/ringo-terminal/config` on first run if absent.
pub fn seed_default_config(config_home: &Path) -> std::io::Result<bool> {
    let target = main_config_path(config_home);
    if target.exists() {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&target, DEFAULT_RINGO_TERMINAL_CONFIG)?;
    Ok(true)
}

impl Config {
    pub fn load_default(cli_overrides: &[(String, String)]) -> Self {
        let cfg_home = default_config_home();
        Self::load_from_home(&cfg_home, cli_overrides)
    }

    pub fn load_from_home(config_home: &Path, cli_overrides: &[(String, String)]) -> Self {
        let mut cfg = Self::default();
        let primary = main_config_path(config_home);
        let ghostty_fallback = config_home.join("ghostty").join("config");

        let mut visited = HashSet::new();
        let mut font_overridden = false;

        if primary.is_file() {
            cfg.load_file(&primary, &mut visited, &mut font_overridden);
        } else if ghostty_fallback.is_file() {
            cfg.load_file(&ghostty_fallback, &mut visited, &mut font_overridden);
        }

        for (k, v) in cli_overrides {
            cfg.apply_kv(k, v, None, &mut visited, &mut font_overridden);
            match k.as_str() {
                "background-opacity" => {
                    if v.parse::<f64>().is_ok() {
                        cfg.cli_background_opacity_override = Some(cfg.background_opacity);
                    }
                }
                "ringo-sidebar" => cfg.cli_sidebar_override = Some(cfg.ringo_sidebar),
                "ringo-sidebar-width" => cfg.cli_sidebar_width_override = Some(cfg.ringo_sidebar_width),
                "ringo-sidebar-show-siblings" => {
                    cfg.cli_sidebar_show_siblings_override = Some(cfg.ringo_sidebar_show_siblings)
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn load_file_only(path: &Path) -> Self {
        let mut cfg = Self::default();
        let mut visited = HashSet::new();
        let mut font_overridden = false;
        cfg.load_file(path, &mut visited, &mut font_overridden);
        cfg
    }

    pub fn parse_str(content: &str) -> Self {
        let mut cfg = Self::default();
        let mut visited = HashSet::new();
        let mut font_overridden = false;
        cfg.apply_text(content, None, &mut visited, &mut font_overridden);
        cfg
    }

    fn load_file(&mut self, path: &Path, visited: &mut HashSet<PathBuf>, font_overridden: &mut bool) {
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if !visited.insert(canon.clone()) {
            return;
        }
        let Ok(content) = std::fs::read_to_string(&canon) else {
            return;
        };
        self.loaded_files.push(canon.clone());
        let parent = canon.parent();
        self.apply_text(&content, parent, visited, font_overridden);
    }

    fn apply_text(
        &mut self,
        content: &str,
        base_dir: Option<&Path>,
        visited: &mut HashSet<PathBuf>,
        font_overridden: &mut bool,
    ) {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                self.config_warnings.push(format!("invalid line: {line}"));
                continue;
            };
            let key = k.trim();
            let val = strip_quotes(v.trim());
            self.apply_kv(key, val, base_dir, visited, font_overridden);
        }
    }

    fn apply_kv(
        &mut self,
        key: &str,
        val: &str,
        base_dir: Option<&Path>,
        visited: &mut HashSet<PathBuf>,
        font_overridden: &mut bool,
    ) {
        match key {
            "config-file" => {
                let (optional, raw_path) = match val.strip_prefix('?') {
                    Some(r) => (true, r),
                    None => (false, val),
                };
                if raw_path.is_empty() {
                    return;
                }
                let p = expand_path(raw_path, base_dir);
                if p.is_file() {
                    self.load_file(&p, visited, font_overridden);
                } else if !optional {
                    self.config_warnings
                        .push(format!("missing config-file: {}", p.display()));
                }
            }
            "font-family" => {
                if val.is_empty() {
                    self.font_families.clear();
                    *font_overridden = true;
                } else {
                    if !*font_overridden {
                        self.font_families.clear();
                        *font_overridden = true;
                    }
                    if !self.font_families.iter().any(|f| f == val) {
                        self.font_families.push(val.to_string());
                    }
                }
            }
            "font-size" => {
                if let Ok(n) = val.parse::<f64>() {
                    self.font_size = n.clamp(6.0, 72.0);
                } else if !val.is_empty() {
                    self.config_warnings.push(format!("invalid font-size: {val}"));
                }
            }
            "font-thicken" => self.font_thicken = parse_bool(val, self.font_thicken),
            "adjust-cell-height" => {
                if let Ok(n) = val.trim_end_matches("px").parse::<i32>() {
                    self.adjust_cell_height = n.clamp(-20, 40);
                }
            }
            "adjust-cell-width" => {
                if let Ok(n) = val.trim_end_matches("px").parse::<i32>() {
                    self.adjust_cell_width = n.clamp(-20, 40);
                }
            }
            "theme" => {
                self.theme = if val.is_empty() { None } else { Some(val.to_string()) };
            }
            "background" => self.background = Rgb::parse(val),
            "foreground" => self.foreground = Rgb::parse(val),
            "cursor-color" => self.cursor_color = Rgb::parse(val),
            "cursor-text" => self.cursor_text = Rgb::parse(val),
            "cursor-style" => {
                self.cursor_style = match val.to_ascii_lowercase().as_str() {
                    "bar" => CursorStyleCfg::Bar,
                    "underline" => CursorStyleCfg::Underline,
                    _ => CursorStyleCfg::Block,
                };
            }
            "cursor-style-blink" => self.cursor_style_blink = parse_bool(val, self.cursor_style_blink),
            "selection-background" => self.selection_background = Rgb::parse(val),
            "selection-foreground" => self.selection_foreground = Rgb::parse(val),
            "palette" => {
                if val.is_empty() {
                    self.palette = [None; 16];
                } else if let Some((idx_s, c_s)) = val.split_once('=') {
                    if let Ok(idx) = idx_s.trim().parse::<usize>() {
                        if idx < 16 {
                            self.palette[idx] = Rgb::parse(c_s.trim());
                        }
                    }
                }
            }
            "background-opacity" => {
                if let Ok(n) = val.parse::<f64>() {
                    self.background_opacity = n.clamp(0.1, 1.0);
                }
            }
            "window-padding-x" => {
                let first = val.split(',').next().unwrap_or(val).trim();
                if let Ok(n) = first.parse::<i32>() {
                    self.window_padding_x = n.clamp(0, 128);
                }
            }
            "window-padding-y" => {
                let first = val.split(',').next().unwrap_or(val).trim();
                if let Ok(n) = first.parse::<i32>() {
                    self.window_padding_y = n.clamp(0, 128);
                }
            }
            "window-decoration" => self.window_decoration = val != "none" && parse_bool(val, true),
            "window-subtitle" => {
                self.window_subtitle = match val {
                    "false" | "none" => SubtitleMode::False,
                    _ => SubtitleMode::WorkingDirectory,
                };
            }
            "window-inherit-working-directory" => {
                self.window_inherit_working_directory = parse_bool(val, true);
            }
            "window-width" => if let Ok(n) = val.parse::<i32>() { self.window_width = n.clamp(20, 400); },
            "window-height" => if let Ok(n) = val.parse::<i32>() { self.window_height = n.clamp(5, 200); },
            "maximize" => self.maximize = parse_bool(val, false),
            "fullscreen" => self.fullscreen = parse_bool(val, false),
            "scrollback-limit" => {
                if let Ok(n) = val.parse::<usize>() {
                    self.scrollback_limit = n.min(500_000);
                }
            }
            "clipboard-read" => {
                self.clipboard_read = match val {
                    "deny" => ClipboardPolicy::Deny,
                    "ask" => ClipboardPolicy::Ask,
                    _ => ClipboardPolicy::Allow,
                };
            }
            "clipboard-write" => {
                self.clipboard_write = match val {
                    "deny" => ClipboardPolicy::Deny,
                    "ask" => ClipboardPolicy::Ask,
                    _ => ClipboardPolicy::Allow,
                };
            }
            "copy-on-select" => {
                self.copy_on_select = matches!(val, "true" | "clipboard");
            }
            "mouse-hide-while-typing" => self.mouse_hide_while_typing = parse_bool(val, true),
            "mouse-shift-capture" => self.mouse_shift_capture = parse_bool(val, true),
            "right-click-action" => {
                self.right_click_action = match val {
                    "paste" => RightClickAction::Paste,
                    "copy" => RightClickAction::Copy,
                    "copy-or-paste" => RightClickAction::CopyOrPaste,
                    "ignore" => RightClickAction::Ignore,
                    _ => RightClickAction::ContextMenu,
                };
            }
            "confirm-close-surface" => self.confirm_close_surface = parse_bool(val, false),
            "wait-after-command" => self.wait_after_command = parse_bool(val, false),
            "command" => {
                self.command = if val.is_empty() { None } else { Some(val.to_string()) };
            }
            "working-directory" => {
                self.working_directory = if val.is_empty() { None } else { Some(val.to_string()) };
            }
            "term" => if !val.is_empty() { self.term = val.to_string(); },
            "unfocused-split-opacity" => {
                if let Ok(n) = val.parse::<f64>() {
                    self.unfocused_split_opacity = n.clamp(0.15, 1.0);
                }
            }
            "split-divider-color" => self.split_divider_color = Rgb::parse(val),
            "macos-titlebar-style" | "gtk-tabs-location" => {
                self.titlebar_style = match val {
                    "native" => TitlebarStyle::Native,
                    "transparent" => TitlebarStyle::Transparent,
                    "hidden" => TitlebarStyle::Hidden,
                    _ => TitlebarStyle::Tabs,
                };
            }
            "gtk-titlebar" => self.gtk_titlebar = parse_bool(val, true),
            "gtk-custom-css" => {
                if val.is_empty() {
                    self.gtk_custom_css.clear();
                } else {
                    self.gtk_custom_css.push(val.to_string());
                }
            }
            "ringo-accent-sync" => self.ringo_accent_sync = parse_bool(val, true),
            "ringo-glass-tint-sync" => self.ringo_glass_tint_sync = parse_bool(val, true),
            "ringo-sidebar" => self.ringo_sidebar = parse_bool(val, true),
            "ringo-sidebar-width" => {
                if let Ok(n) = val.parse::<i32>() {
                    self.ringo_sidebar_width = n.clamp(170, 480);
                }
            }
            "ringo-sidebar-show-siblings" => {
                self.ringo_sidebar_show_siblings = parse_bool(val, false);
            }
            "keybind" => {
                if val.is_empty() || val == "clear" {
                    self.keybinds.clear();
                } else if let Some(kb) = KeyBinding::parse(val) {
                    // Replace existing binding for same trigger cleanly (deduplicates user config).
                    self.keybinds.retain(|b| b.spec != kb.spec);
                    if kb.action != Action::Unbind {
                        self.keybinds.push(kb);
                    }
                } else {
                    self.config_warnings.push(format!("invalid keybind: {val}"));
                }
            }
            "window-theme" | "shell-integration" | "shell-integration-features" => {
                // Accepted for full Ghostty config compatibility.
            }
            _ => {}
        }
    }

    pub fn font_description_string(&self) -> String {
        let families = if self.font_families.is_empty() {
            "monospace".to_string()
        } else {
            self.font_families.join(", ")
        };
        format!("{families} {}", self.font_size)
    }

    pub fn format_show_config(&self) -> String {
        let mut out = String::new();
        for f in &self.font_families {
            out.push_str(&format!("font-family = {f}\n"));
        }
        out.push_str(&format!("font-size = {}\n", self.font_size));
        out.push_str(&format!("font-thicken = {}\n", self.font_thicken));
        out.push_str(&format!("adjust-cell-height = {}\n", self.adjust_cell_height));
        out.push_str(&format!("background-opacity = {}\n", self.background_opacity));
        out.push_str(&format!("maximize = {}\n", self.maximize));
        out.push_str(&format!("clipboard-read = {:?}\n", self.clipboard_read).to_ascii_lowercase());
        out.push_str(&format!(
            "window-subtitle = {}\n",
            if self.window_subtitle == SubtitleMode::WorkingDirectory {
                "working-directory"
            } else {
                "false"
            }
        ));
        out.push_str(&format!(
            "window-inherit-working-directory = {}\n",
            self.window_inherit_working_directory
        ));
        out.push_str(&format!(
            "mouse-hide-while-typing = {}\n",
            self.mouse_hide_while_typing
        ));
        out.push_str(&format!(
            "mouse-shift-capture = {}\n",
            self.mouse_shift_capture
        ));
        out.push_str(&format!(
            "right-click-action = {:?}\n",
            self.right_click_action
        ).to_ascii_lowercase());
        out.push_str(&format!(
            "macos-titlebar-style = {}\n",
            match self.titlebar_style {
                TitlebarStyle::Tabs => "tabs",
                TitlebarStyle::Native => "native",
                TitlebarStyle::Transparent => "transparent",
                TitlebarStyle::Hidden => "hidden",
            }
        ));
        out.push_str(&format!("ringo-accent-sync = {}\n", self.ringo_accent_sync));
        out.push_str(&format!(
            "ringo-glass-tint-sync = {}\n",
            self.ringo_glass_tint_sync
        ));
        out.push_str(&format!("ringo-sidebar = {}\n", self.ringo_sidebar));
        out.push_str(&format!(
            "ringo-sidebar-width = {}\n",
            self.ringo_sidebar_width
        ));
        out.push_str(&format!(
            "ringo-sidebar-show-siblings = {}\n",
            self.ringo_sidebar_show_siblings
        ));
        if let Some(ref t) = self.theme {
            out.push_str(&format!("theme = {t}\n"));
        }
        out
    }
}

fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn parse_bool(val: &str, default: bool) -> bool {
    match val.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" => true,
        "false" | "no" | "0" | "off" => false,
        _ => default,
    }
}

fn expand_path(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(dir) = base_dir {
        dir.join(p)
    } else {
        p.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_mirror_current_ghostty_config() {
        let cfg = Config::default();
        assert!(!cfg.maximize);
        assert_eq!(cfg.clipboard_read, ClipboardPolicy::Allow);
        assert_eq!(cfg.window_subtitle, SubtitleMode::WorkingDirectory);
        assert!(cfg.window_inherit_working_directory);
        assert!((cfg.background_opacity - 0.92).abs() < 1e-6);
        assert!((cfg.font_size - 11.0).abs() < 1e-6);
        assert!(cfg.font_thicken);
        assert_eq!(cfg.font_families, vec!["FiraMono Nerd Font Mono", "Migu 1M"]);
        assert_eq!(cfg.adjust_cell_height, 2);
        assert!(cfg.mouse_hide_while_typing);
        assert!(cfg.mouse_shift_capture);
        assert_eq!(cfg.right_click_action, RightClickAction::ContextMenu);
        assert_eq!(cfg.titlebar_style, TitlebarStyle::Tabs);
        assert!(cfg.ringo_accent_sync);
        assert!(cfg.command.is_none());
        assert!(cfg.keybinds.iter().any(|k| k.raw == "ctrl+h=goto_split:left"));
        assert!(cfg.keybinds.iter().any(|k| k.raw == "ctrl+l=goto_split:right"));
    }

    #[test]
    fn config_include_and_dedup_keybinds() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("ringo-terminal");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extra.conf"), "font-size = 13\nbackground-opacity = 0.88\n").unwrap();
        std::fs::write(
            dir.join("config"),
            "font-family = JetBrainsMono Nerd Font\nkeybind = ctrl+h=goto_split:left\nkeybind = ctrl+h=goto_split:left\nconfig-file = ?extra.conf\n",
        )
        .unwrap();
        let cfg = Config::load_from_home(td.path(), &[]);
        assert_eq!(cfg.font_families, vec!["JetBrainsMono Nerd Font"]);
        assert!((cfg.font_size - 13.0).abs() < 1e-6);
        assert!((cfg.background_opacity - 0.88).abs() < 1e-6);
        let ctrl_h_count = cfg
            .keybinds
            .iter()
            .filter(|k| k.spec.mods.ctrl && k.spec.key == "h")
            .count();
        assert_eq!(ctrl_h_count, 1);
    }

    #[test]
    fn seed_default_config_creates_once() {
        let td = tempfile::tempdir().unwrap();
        assert!(seed_default_config(td.path()).unwrap());
        assert!(!seed_default_config(td.path()).unwrap());
        let text = std::fs::read_to_string(main_config_path(td.path())).unwrap();
        assert!(text.contains("font-family = FiraMono Nerd Font Mono"));
        assert!(text.contains("font-family = Migu 1M"));
        assert!(text.contains("macos-titlebar-style = tabs"));
        assert!(text.contains("ringo-accent-sync = true"));
        assert!(text.contains("ringo-glass-tint-sync = true"));
    }

    #[test]
    fn cli_background_opacity_override_is_tracked_separately() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("ringo-terminal");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config"), "background-opacity = 0.85\n").unwrap();

        let from_file = Config::load_from_home(td.path(), &[]);
        assert!((from_file.background_opacity - 0.85).abs() < 1e-6);
        assert_eq!(from_file.cli_background_opacity_override, None);

        let overrides = vec![("background-opacity".to_string(), "0.6".to_string())];
        let with_cli = Config::load_from_home(td.path(), &overrides);
        assert!((with_cli.background_opacity - 0.6).abs() < 1e-6);
        assert_eq!(with_cli.cli_background_opacity_override, Some(0.6));
    }

    #[test]
    fn sidebar_config_defaults_and_parsing() {
        let defaults = Config::default();
        assert!(defaults.ringo_sidebar);
        assert_eq!(defaults.ringo_sidebar_width, 240);
        assert!(!defaults.ringo_sidebar_show_siblings);

        let parsed = Config::parse_str(
            "ringo-sidebar = false\nringo-sidebar-width = 320\nringo-sidebar-show-siblings = true\n",
        );
        assert!(!parsed.ringo_sidebar);
        assert_eq!(parsed.ringo_sidebar_width, 320);
        assert!(parsed.ringo_sidebar_show_siblings);

        let clamped_low = Config::parse_str("ringo-sidebar-width = 50\n");
        assert_eq!(clamped_low.ringo_sidebar_width, 170);
        let clamped_high = Config::parse_str("ringo-sidebar-width = 999\n");
        assert_eq!(clamped_high.ringo_sidebar_width, 480);

        let shown = parsed.format_show_config();
        assert!(shown.contains("ringo-sidebar = false\n"));
        assert!(shown.contains("ringo-sidebar-width = 320\n"));
        assert!(shown.contains("ringo-sidebar-show-siblings = true\n"));
    }

    #[test]
    fn cli_sidebar_overrides_are_tracked_separately() {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path().join("ringo-terminal");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config"), "ringo-sidebar = false\n").unwrap();

        let from_file = Config::load_from_home(td.path(), &[]);
        assert!(!from_file.ringo_sidebar);
        assert_eq!(from_file.cli_sidebar_override, None);
        assert_eq!(from_file.cli_sidebar_width_override, None);
        assert_eq!(from_file.cli_sidebar_show_siblings_override, None);

        let overrides = vec![
            ("ringo-sidebar".to_string(), "true".to_string()),
            ("ringo-sidebar-width".to_string(), "300".to_string()),
            ("ringo-sidebar-show-siblings".to_string(), "true".to_string()),
        ];
        let with_cli = Config::load_from_home(td.path(), &overrides);
        assert_eq!(with_cli.cli_sidebar_override, Some(true));
        assert_eq!(with_cli.cli_sidebar_width_override, Some(300));
        assert_eq!(with_cli.cli_sidebar_show_siblings_override, Some(true));

        let overrides_false = vec![("ringo-sidebar".to_string(), "false".to_string())];
        let with_cli_false = Config::load_from_home(td.path(), &overrides_false);
        assert_eq!(with_cli_false.cli_sidebar_override, Some(false));
    }
}
