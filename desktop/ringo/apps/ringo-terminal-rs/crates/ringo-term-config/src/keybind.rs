//! Ghostty-compatible keybinding parser, action enum, and Linux defaults.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitDir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitFocus {
    Left,
    Right,
    Up,
    Down,
    Previous,
    Next,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Ignore,
    Unbind,
    CopyToClipboard,
    PasteFromClipboard,
    PasteFromSelection,
    SelectAll,
    ClearScreen,
    Reset,
    IncreaseFontSize(u32),
    DecreaseFontSize(u32),
    ResetFontSize,
    NewWindow,
    NewTab,
    CloseSurface,
    CloseTab,
    CloseWindow,
    Quit,
    PreviousTab,
    NextTab,
    LastTab,
    GotoTab(usize),
    MoveTab(i32),
    ToggleTabOverview,
    NewSplit(SplitDir),
    GotoSplit(SplitFocus),
    ResizeSplit(SplitDir, i32),
    EqualizeSplits,
    ToggleSplitZoom,
    StartSearch,
    EndSearch,
    NavigateSearch(i32),
    ScrollToTop,
    ScrollToBottom,
    ScrollPageUp,
    ScrollPageDown,
    ScrollPageLines(i32),
    JumpToPrompt(i32),
    ToggleFullscreen,
    ToggleMaximize,
    ToggleCommandPalette,
    ToggleInspector,
    ToggleSidebar,
    OpenConfig,
    ReloadConfig,
    ToggleBackgroundOpacity,
    Text(String),
    Csi(String),
    Esc(String),
}

impl Action {
    pub fn all_names() -> &'static [&'static str] {
        &[
            "ignore",
            "unbind",
            "csi",
            "esc",
            "text",
            "reset",
            "copy_to_clipboard",
            "paste_from_clipboard",
            "paste_from_selection",
            "select_all",
            "clear_screen",
            "increase_font_size",
            "decrease_font_size",
            "reset_font_size",
            "start_search",
            "end_search",
            "navigate_search",
            "scroll_to_top",
            "scroll_to_bottom",
            "scroll_page_up",
            "scroll_page_down",
            "scroll_page_lines",
            "jump_to_prompt",
            "new_window",
            "new_tab",
            "previous_tab",
            "next_tab",
            "last_tab",
            "goto_tab",
            "move_tab",
            "toggle_tab_overview",
            "new_split",
            "goto_split",
            "resize_split",
            "equalize_splits",
            "toggle_split_zoom",
            "close_surface",
            "close_tab",
            "close_window",
            "quit",
            "toggle_maximize",
            "toggle_fullscreen",
            "toggle_command_palette",
            "toggle_inspector",
            "toggle_sidebar",
            "toggle_background_opacity",
            "open_config",
            "reload_config",
        ]
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let (name, arg) = match s.split_once(':') {
            Some((n, a)) => (n.trim(), Some(a.trim())),
            None => (s, None),
        };
        match name {
            "ignore" => Some(Self::Ignore),
            "unbind" => Some(Self::Unbind),
            "copy_to_clipboard" => Some(Self::CopyToClipboard),
            "paste_from_clipboard" => Some(Self::PasteFromClipboard),
            "paste_from_selection" => Some(Self::PasteFromSelection),
            "select_all" => Some(Self::SelectAll),
            "clear_screen" => Some(Self::ClearScreen),
            "reset" => Some(Self::Reset),
            "increase_font_size" => Some(Self::IncreaseFontSize(
                arg.and_then(|v| v.parse().ok()).unwrap_or(1),
            )),
            "decrease_font_size" => Some(Self::DecreaseFontSize(
                arg.and_then(|v| v.parse().ok()).unwrap_or(1),
            )),
            "reset_font_size" => Some(Self::ResetFontSize),
            "new_window" => Some(Self::NewWindow),
            "new_tab" => Some(Self::NewTab),
            "close_surface" => Some(Self::CloseSurface),
            "close_tab" => Some(Self::CloseTab),
            "close_window" => Some(Self::CloseWindow),
            "quit" => Some(Self::Quit),
            "previous_tab" => Some(Self::PreviousTab),
            "next_tab" => Some(Self::NextTab),
            "last_tab" => Some(Self::LastTab),
            "goto_tab" => Some(Self::GotoTab(arg?.parse().ok()?)),
            "move_tab" => Some(Self::MoveTab(arg.and_then(|v| v.parse().ok()).unwrap_or(1))),
            "toggle_tab_overview" => Some(Self::ToggleTabOverview),
            "new_split" => {
                let d = match arg.unwrap_or("right") {
                    "left" => SplitDir::Left,
                    "right" | "auto" => SplitDir::Right,
                    "up" => SplitDir::Up,
                    "down" => SplitDir::Down,
                    _ => return None,
                };
                Some(Self::NewSplit(d))
            }
            "goto_split" => {
                let f = match arg? {
                    "left" => SplitFocus::Left,
                    "right" => SplitFocus::Right,
                    "up" | "top" => SplitFocus::Up,
                    "down" | "bottom" => SplitFocus::Down,
                    "previous" => SplitFocus::Previous,
                    "next" => SplitFocus::Next,
                    _ => return None,
                };
                Some(Self::GotoSplit(f))
            }
            "resize_split" => {
                let (d_str, amt_str) = arg?.split_once(',')?;
                let d = match d_str.trim() {
                    "left" => SplitDir::Left,
                    "right" => SplitDir::Right,
                    "up" => SplitDir::Up,
                    "down" => SplitDir::Down,
                    _ => return None,
                };
                Some(Self::ResizeSplit(d, amt_str.trim().parse().ok()?))
            }
            "equalize_splits" => Some(Self::EqualizeSplits),
            "toggle_split_zoom" => Some(Self::ToggleSplitZoom),
            "start_search" => Some(Self::StartSearch),
            "end_search" => Some(Self::EndSearch),
            "navigate_search" => Some(Self::NavigateSearch(match arg.unwrap_or("next") {
                "previous" | "prev" => -1,
                _ => 1,
            })),
            "scroll_to_top" => Some(Self::ScrollToTop),
            "scroll_to_bottom" => Some(Self::ScrollToBottom),
            "scroll_page_up" => Some(Self::ScrollPageUp),
            "scroll_page_down" => Some(Self::ScrollPageDown),
            "scroll_page_lines" => Some(Self::ScrollPageLines(arg?.parse().ok()?)),
            "jump_to_prompt" => Some(Self::JumpToPrompt(
                arg.and_then(|v| v.parse().ok()).unwrap_or(-1),
            )),
            "toggle_fullscreen" => Some(Self::ToggleFullscreen),
            "toggle_maximize" => Some(Self::ToggleMaximize),
            "toggle_command_palette" => Some(Self::ToggleCommandPalette),
            "toggle_inspector" => Some(Self::ToggleInspector),
            "toggle_sidebar" => Some(Self::ToggleSidebar),
            "toggle_background_opacity" => Some(Self::ToggleBackgroundOpacity),
            "open_config" => Some(Self::OpenConfig),
            "reload_config" => Some(Self::ReloadConfig),
            "text" => Some(Self::Text(unescape_text(arg?))),
            "csi" => Some(Self::Csi(arg?.to_string())),
            "esc" => Some(Self::Esc(arg?.to_string())),
            _ => None,
        }
    }
}

fn unescape_text(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('e') => out.push('\x1b'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct KeyModsCfg {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeySpec {
    pub mods: KeyModsCfg,
    pub key: String,
}

impl KeySpec {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut mods = KeyModsCfg::default();
        let mut key_name = None;
        for part in raw.split('+') {
            let p = part.trim().to_ascii_lowercase();
            if p.is_empty() {
                // Handle `ctrl++`
                key_name = Some("plus".to_string());
                continue;
            }
            match p.as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" | "opt" | "option" => mods.alt = true,
                "super" | "cmd" | "command" | "meta" | "logo" => mods.super_key = true,
                "plus" => key_name = Some("plus".to_string()),
                "equal" | "=" => key_name = Some("equal".to_string()),
                "minus" | "-" => key_name = Some("minus".to_string()),
                "comma" | "," => key_name = Some("comma".to_string()),
                "enter" | "return" => key_name = Some("return".to_string()),
                "esc" | "escape" => key_name = Some("escape".to_string()),
                "page_up" | "pageup" => key_name = Some("page_up".to_string()),
                "page_down" | "pagedown" => key_name = Some("page_down".to_string()),
                "bracket_left" | "[" => key_name = Some("bracketleft".to_string()),
                "bracket_right" | "]" => key_name = Some("bracketright".to_string()),
                other => key_name = Some(other.to_string()),
            }
        }
        Some(Self {
            mods,
            key: key_name?,
        })
    }

    pub fn display(&self) -> String {
        let mut parts = Vec::new();
        if self.mods.ctrl { parts.push("Ctrl"); }
        if self.mods.alt { parts.push("Alt"); }
        if self.mods.shift { parts.push("Shift"); }
        if self.mods.super_key { parts.push("Super"); }
        let k = match self.key.as_str() {
            "return" => "Enter",
            "plus" => "+",
            "minus" => "-",
            "equal" => "=",
            "comma" => ",",
            "page_up" => "PgUp",
            "page_down" => "PgDn",
            "bracketleft" => "[",
            "bracketright" => "]",
            other => other,
        };
        parts.push(k);
        parts.join("+")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    pub spec: KeySpec,
    pub action: Action,
    pub raw: String,
}

impl KeyBinding {
    pub fn parse(raw: &str) -> Option<Self> {
        let (trigger, action_str) = raw.split_once('=')?;
        let spec = KeySpec::parse(trigger.trim())?;
        let action = Action::parse(action_str.trim())?;
        Some(Self {
            spec,
            action,
            raw: raw.trim().to_string(),
        })
    }
}

/// Default Ghostty Linux keybindings + Ringo user's `ctrl+h`/`ctrl+l` split navigation.
pub fn default_keybindings() -> Vec<KeyBinding> {
    let entries = [
        "ctrl+shift+c=copy_to_clipboard",
        "ctrl+shift+v=paste_from_clipboard",
        "shift+insert=paste_from_selection",
        "ctrl+shift+a=select_all",
        "ctrl+shift+f=start_search",
        "ctrl+shift+n=new_window",
        "ctrl+shift+t=new_tab",
        "ctrl+shift+w=close_surface",
        "ctrl+shift+q=quit",
        "ctrl+comma=open_config",
        "ctrl+shift+comma=reload_config",
        "ctrl+shift+p=toggle_command_palette",
        "ctrl+shift+i=toggle_inspector",
        "ctrl+shift+b=toggle_sidebar",
        "ctrl+plus=increase_font_size:1",
        "ctrl+equal=increase_font_size:1",
        "ctrl+minus=decrease_font_size:1",
        "ctrl+0=reset_font_size",
        "ctrl+return=toggle_fullscreen",
        "ctrl+tab=next_tab",
        "ctrl+shift+tab=previous_tab",
        "alt+1=goto_tab:1",
        "alt+2=goto_tab:2",
        "alt+3=goto_tab:3",
        "alt+4=goto_tab:4",
        "alt+5=goto_tab:5",
        "alt+6=goto_tab:6",
        "alt+7=goto_tab:7",
        "alt+8=goto_tab:8",
        "alt+9=last_tab",
        "ctrl+shift+o=new_split:right",
        "ctrl+shift+e=new_split:down",
        "ctrl+shift+return=toggle_split_zoom",
        "ctrl+super+bracketleft=goto_split:previous",
        "ctrl+super+bracketright=goto_split:next",
        "ctrl+shift+super+up=resize_split:up,20",
        "ctrl+shift+super+down=resize_split:down,20",
        "ctrl+shift+super+left=resize_split:left,20",
        "ctrl+shift+super+right=resize_split:right,20",
        "shift+page_up=scroll_page_up",
        "shift+page_down=scroll_page_down",
        "shift+home=scroll_to_top",
        "shift+end=scroll_to_bottom",
        "ctrl+shift+page_up=jump_to_prompt:-1",
        "ctrl+shift+page_down=jump_to_prompt:1",
        // User's Ghostty split navigation bindings
        "ctrl+h=goto_split:left",
        "ctrl+l=goto_split:right",
    ];
    entries
        .iter()
        .filter_map(|e| KeyBinding::parse(e))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_sidebar_action_and_default_keybind() {
        assert_eq!(Action::parse("toggle_sidebar"), Some(Action::ToggleSidebar));
        assert!(Action::all_names().contains(&"toggle_sidebar"));
        assert!(default_keybindings().iter().any(|kb| {
            kb.raw == "ctrl+shift+b=toggle_sidebar" && kb.action == Action::ToggleSidebar
        }));
    }
}
