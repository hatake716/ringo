//! Shared Omarchy 4.0-aligned Ringo keyboard shortcut catalog, accelerator
//! parser/formatter, and `~/.config/ringo/keybindings.json` persistence layer.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const KEYBINDINGS_DIR: &str = "ringo";
pub const KEYBINDINGS_FILE: &str = "keybindings.json";

pub fn config_path_in(config_home: &Path) -> PathBuf {
    config_home.join(KEYBINDINGS_DIR).join(KEYBINDINGS_FILE)
}

pub fn config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(config_path_in(Path::new(&xdg)));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(config_path_in(&PathBuf::from(home).join(".config")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAccel {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub key: String,
}

/// Normalizes ASCII letters, Shift-modified US/JIS symbols, and common keysym aliases
/// into canonical accelerator key names accepted by both `ringo-comp` and `system-settings`.
pub fn normalize_key_name(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.len() == 1 {
        let b = s.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return Some((b.to_ascii_lowercase() as char).to_string());
        }
        if b.is_ascii_digit() {
            return Some((b as char).to_string());
        }
        return match b {
            b'!' => Some("1".to_string()),
            b'"' | b'@' => Some("2".to_string()),
            b'#' => Some("3".to_string()),
            b'$' => Some("4".to_string()),
            b'%' => Some("5".to_string()),
            b'&' => Some("6".to_string()),
            b'\'' => Some("7".to_string()),
            b'(' => Some("8".to_string()),
            b')' => Some("9".to_string()),
            b'_' => Some("minus".to_string()),
            b'~' | b'+' | b'=' => Some("equal".to_string()),
            b'^' => Some("asciicircum".to_string()),
            b'?' | b'/' => Some("slash".to_string()),
            b'<' | b',' => Some("comma".to_string()),
            b'>' | b'.' => Some("period".to_string()),
            b'-' => Some("minus".to_string()),
            _ => None,
        };
    }

    let mapped = match s {
        "ISO_Left_Tab" | "Tab" => "Tab",
        "exclam" => "1",
        "quotedbl" | "at" => "2",
        "numbersign" => "3",
        "dollar" => "4",
        "percent" => "5",
        "ampersand" => "6",
        "apostrophe" => "7",
        "parenleft" => "8",
        "parenright" => "9",
        "underscore" => "minus",
        "asciitilde" | "plus" | "equal" => "equal",
        "asciicircum" => "asciicircum",
        "question" | "slash" => "slash",
        "less" | "comma" => "comma",
        "greater" | "period" => "period",
        "minus" => "minus",
        "Return" | "KP_Enter" => "Return",
        "space" => "space",
        "Escape" => "Escape",
        "BackSpace" => "BackSpace",
        "Delete" => "Delete",
        "Home" => "Home",
        "End" => "End",
        "Page_Up" => "Page_Up",
        "Page_Down" => "Page_Down",
        "Left" => "Left",
        "Right" => "Right",
        "Up" => "Up",
        "Down" => "Down",
        "Print" => "Print",
        "KP_0" | "KP_Insert" => "KP_0",
        "KP_1" | "KP_End" => "KP_1",
        "KP_2" | "KP_Down" => "KP_2",
        "KP_3" | "KP_Next" | "KP_Page_Down" => "KP_3",
        "KP_4" | "KP_Left" => "KP_4",
        "KP_5" | "KP_Begin" => "KP_5",
        "KP_6" | "KP_Right" => "KP_6",
        "KP_7" | "KP_Home" => "KP_7",
        "KP_8" | "KP_Up" => "KP_8",
        "KP_9" | "KP_Prior" | "KP_Page_Up" => "KP_9",
        "F1" => "F1",
        "F2" => "F2",
        "F3" => "F3",
        "F4" => "F4",
        "F5" => "F5",
        "F6" => "F6",
        "F7" => "F7",
        "F8" => "F8",
        "F9" => "F9",
        "F10" => "F10",
        "F11" => "F11",
        "F12" => "F12",
        _ => return None,
    };
    Some(mapped.to_string())
}

/// Parses an accelerator string such as `<Super><Control>l`, `<Super><Alt>Left`, or `Print`.
pub fn parse_accel(spec: &str) -> Option<ParsedAccel> {
    let mut s = spec.trim();
    if s.is_empty() {
        return None;
    }
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut super_key = false;
    while let Some(rest) = s.strip_prefix('<') {
        let end = rest.find('>')?;
        match rest[..end].to_ascii_lowercase().as_str() {
            "control" | "ctrl" | "primary" => ctrl = true,
            "alt" | "mod1" => alt = true,
            "shift" => shift = true,
            "super" | "meta" | "mod4" => super_key = true,
            _ => return None,
        }
        s = &rest[end + 1..];
    }
    let key = normalize_key_name(s)?;
    Some(ParsedAccel {
        ctrl,
        alt,
        shift,
        super_key,
        key,
    })
}

/// Formats modifiers + key name into canonical `<Super><Shift><Control><Alt><key>` form.
pub fn canonicalize_accel(
    ctrl: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
    key: &str,
) -> Option<String> {
    let norm = normalize_key_name(key)?;
    let mut out = String::new();
    if super_key {
        out.push_str("<Super>");
    }
    if shift {
        out.push_str("<Shift>");
    }
    if ctrl {
        out.push_str("<Control>");
    }
    if alt {
        out.push_str("<Alt>");
    }
    out.push_str(&norm);
    Some(out)
}

/// Returns the canonicalized representation of an existing accelerator string, if valid.
pub fn normalize_accel(spec: &str) -> Option<String> {
    let p = parse_accel(spec)?;
    canonicalize_accel(p.ctrl, p.alt, p.shift, p.super_key, &p.key)
}

fn format_key_display(key: &str) -> String {
    match key {
        "Left" => "←".to_string(),
        "Right" => "→".to_string(),
        "Up" => "↑".to_string(),
        "Down" => "↓".to_string(),
        "Page_Up" => "PageUp".to_string(),
        "Page_Down" => "PageDown".to_string(),
        "space" => "Space".to_string(),
        "Escape" => "Esc".to_string(),
        "comma" => ",".to_string(),
        "period" => ".".to_string(),
        "minus" => "-".to_string(),
        "equal" => "=".to_string(),
        "asciicircum" => "^".to_string(),
        "slash" => "/".to_string(),
        other if other.len() == 1 && other.as_bytes()[0].is_ascii_alphabetic() => {
            other.to_ascii_uppercase()
        }
        other => other.to_string(),
    }
}

/// Formats a single accelerator string for display in UI lists and key pills.
pub fn format_accel_display(spec: &str) -> String {
    let Some(p) = parse_accel(spec) else {
        return spec.trim().to_string();
    };
    let mut parts: Vec<String> = Vec::with_capacity(5);
    if p.super_key {
        parts.push("Super".to_string());
    }
    if p.shift {
        parts.push("Shift".to_string());
    }
    if p.ctrl {
        parts.push("Ctrl".to_string());
    }
    if p.alt {
        parts.push("Alt".to_string());
    }
    parts.push(format_key_display(&p.key));
    parts.join(" + ")
}

/// Formats an action's binding list for display (`無効` when empty).
pub fn format_bindings_display(bindings: &[String]) -> String {
    if bindings.is_empty() {
        return "無効".to_string();
    }
    bindings
        .iter()
        .map(|b| format_accel_display(b))
        .collect::<Vec<_>>()
        .join(" / ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutDef {
    pub id: &'static str,
    pub category: &'static str,
    pub label: &'static str,
    pub default_bindings: &'static [&'static str],
    pub default_command: Option<&'static str>,
}

pub const SHORTCUT_CATEGORIES: &[&str] = &[
    "コア",
    "アプリ",
    "ウィンドウ",
    "ワークスペース",
    "モニター",
    "パネル・設定",
    "通知",
    "キャプチャ",
];

pub const BUILTIN_SHORTCUTS: &[ShortcutDef] = &[
    // --- コア ---
    ShortcutDef {
        id: "open_terminal",
        category: "コア",
        label: "端末を開く",
        default_bindings: &["<Super>Return"],
        default_command: Some("ringo-terminal"),
    },
    ShortcutDef {
        id: "launch_spotlight",
        category: "コア",
        label: "Ringo Spotlight ランチャー",
        default_bindings: &["<Super>space"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_app_grid",
        category: "コア",
        label: "アプリ一覧 (Ringo Spotlight)",
        default_bindings: &["<Super><Alt>space"],
        default_command: Some("nix-spotlight --all-apps"),
    },
    ShortcutDef {
        id: "show_keybindings",
        category: "コア",
        label: "キーボードショートカット一覧",
        default_bindings: &["<Super>k"],
        default_command: None,
    },
    ShortcutDef {
        id: "show_tmux_keybindings",
        category: "コア",
        label: "Tmux ショートカット一覧",
        default_bindings: &["<Super><Alt>k"],
        default_command: None,
    },
    ShortcutDef {
        id: "show_system_menu",
        category: "コア",
        label: "システムメニュー",
        default_bindings: &["<Super>Escape"],
        default_command: None,
    },
    ShortcutDef {
        id: "show_force_quit",
        category: "コア",
        label: "強制終了ダイアログ",
        default_bindings: &["<Super><Alt>Escape"],
        default_command: None,
    },
    ShortcutDef {
        id: "lock_screen",
        category: "コア",
        label: "画面をロック",
        default_bindings: &["<Super><Control>l"],
        default_command: None,
    },
    ShortcutDef {
        id: "close_window",
        category: "コア",
        label: "ウィンドウを閉じる",
        default_bindings: &["<Super>w", "<Super>q", "<Alt>F4"],
        default_command: None,
    },
    ShortcutDef {
        id: "close_all_windows",
        category: "コア",
        label: "現在のスペースのウィンドウをすべて閉じる",
        default_bindings: &["<Control><Alt>Delete"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_ime",
        category: "コア",
        label: "日本語入力切替 (Fcitx5)",
        default_bindings: &["<Super>i", "<Super><Shift>i"],
        default_command: Some("fcitx5-remote -t"),
    },
    // --- アプリ ---
    ShortcutDef {
        id: "app_browser",
        category: "アプリ",
        label: "Google Chrome",
        default_bindings: &["<Super><Shift>Return", "<Super><Shift>b"],
        default_command: Some("flatpak run com.google.Chrome"),
    },
    ShortcutDef {
        id: "app_browser_private",
        category: "アプリ",
        label: "Google Chrome (シークレット)",
        default_bindings: &["<Super><Shift><Alt>b"],
        default_command: Some("flatpak run com.google.Chrome --incognito"),
    },
    ShortcutDef {
        id: "app_tmux",
        category: "アプリ",
        label: "Tmux",
        default_bindings: &["<Super><Alt>Return"],
        default_command: Some("ringo-terminal -e tmux"),
    },
    ShortcutDef {
        id: "app_antigravity_primary",
        category: "アプリ",
        label: "Antigravity (起動)",
        default_bindings: &["<Super><Control>Return"],
        default_command: Some("antigravity"),
    },
    ShortcutDef {
        id: "app_files_rs",
        category: "アプリ",
        label: "Files(RS)",
        default_bindings: &["<Super><Shift>f"],
        default_command: Some("files-rs"),
    },
    ShortcutDef {
        id: "app_files_rs_new",
        category: "アプリ",
        label: "Files(RS) (新しいウィンドウ)",
        default_bindings: &["<Super><Shift><Alt>f"],
        default_command: Some("files-rs --new-window"),
    },
    ShortcutDef {
        id: "app_nvim",
        category: "アプリ",
        label: "Neovim",
        default_bindings: &["<Super><Shift>n"],
        default_command: Some("ringo-terminal -e nvim"),
    },
    ShortcutDef {
        id: "app_text_editor",
        category: "アプリ",
        label: "テキストエディター",
        default_bindings: &["<Super><Shift>w"],
        default_command: Some("ringo-text-editor"),
    },
    ShortcutDef {
        id: "app_calculator",
        category: "アプリ",
        label: "電卓",
        default_bindings: &["<Super><Shift>q"],
        default_command: Some("ringo-calculator"),
    },
    ShortcutDef {
        id: "app_activity",
        category: "アプリ",
        label: "htop (アクティビティ)",
        default_bindings: &["<Super><Shift>t"],
        default_command: Some("ringo-terminal -e htop"),
    },
    ShortcutDef {
        id: "app_system_manager",
        category: "アプリ",
        label: "システム管理",
        default_bindings: &["<Super><Shift>d"],
        default_command: Some("system-manager"),
    },
    ShortcutDef {
        id: "app_music",
        category: "アプリ",
        label: "ミュージック",
        default_bindings: &["<Super><Shift>m"],
        default_command: Some("cliamp-music"),
    },
    ShortcutDef {
        id: "app_music_tui",
        category: "アプリ",
        label: "cliamp (音楽 TUI)",
        default_bindings: &["<Super><Shift><Alt>m"],
        default_command: Some("ringo-terminal -e cliamp"),
    },
    ShortcutDef {
        id: "app_obsidian",
        category: "アプリ",
        label: "Obsidian",
        default_bindings: &["<Super><Shift>o"],
        default_command: Some("flatpak run md.obsidian.Obsidian"),
    },
    ShortcutDef {
        id: "app_chatgpt",
        category: "アプリ",
        label: "ChatGPT",
        default_bindings: &["<Super><Shift>a"],
        default_command: Some("chatgpt"),
    },
    ShortcutDef {
        id: "app_claude",
        category: "アプリ",
        label: "Claude Desktop",
        default_bindings: &["<Super><Shift><Alt>a"],
        default_command: Some("claude-desktop"),
    },
    ShortcutDef {
        id: "app_calendar",
        category: "アプリ",
        label: "カレンダー",
        default_bindings: &["<Super><Shift>c"],
        default_command: Some("google-calendar"),
    },
    ShortcutDef {
        id: "app_mail",
        category: "アプリ",
        label: "Thunderbird",
        default_bindings: &["<Super><Shift>e"],
        default_command: Some("flatpak run org.mozilla.thunderbird"),
    },
    ShortcutDef {
        id: "app_mail_compose",
        category: "アプリ",
        label: "Thunderbird (新規メール)",
        default_bindings: &["<Super><Shift><Alt>e"],
        default_command: Some("flatpak run org.mozilla.thunderbird -compose"),
    },
    ShortcutDef {
        id: "app_discord",
        category: "アプリ",
        label: "Discord",
        default_bindings: &["<Super><Shift>g"],
        default_command: Some("flatpak run com.discordapp.Discord"),
    },
    ShortcutDef {
        id: "app_youtube",
        category: "アプリ",
        label: "YouTube",
        default_bindings: &["<Super><Shift>y"],
        default_command: Some("youtube-desktop"),
    },
    ShortcutDef {
        id: "app_photos",
        category: "アプリ",
        label: "Google フォト",
        default_bindings: &["<Super><Shift>p"],
        default_command: Some("google-photos"),
    },
    ShortcutDef {
        id: "app_maps",
        category: "アプリ",
        label: "Google マップ",
        default_bindings: &["<Super><Shift>s"],
        default_command: Some("google-maps"),
    },
    ShortcutDef {
        id: "app_x_viewer",
        category: "アプリ",
        label: "X ビューアー",
        default_bindings: &["<Super><Shift>x"],
        default_command: Some("x-viewer"),
    },
    ShortcutDef {
        id: "app_privacy_settings",
        category: "アプリ",
        label: "プライバシー設定",
        default_bindings: &["<Super><Shift>slash"],
        default_command: Some("nixos-system-settings --panel privacy"),
    },
    // --- ウィンドウ ---
    ShortcutDef {
        id: "focus_west",
        category: "ウィンドウ",
        label: "左のウィンドウへフォーカス",
        default_bindings: &["<Super>Left"],
        default_command: None,
    },
    ShortcutDef {
        id: "focus_east",
        category: "ウィンドウ",
        label: "右のウィンドウへフォーカス",
        default_bindings: &["<Super>Right"],
        default_command: None,
    },
    ShortcutDef {
        id: "focus_north",
        category: "ウィンドウ",
        label: "上のウィンドウへフォーカス",
        default_bindings: &["<Super>Up"],
        default_command: None,
    },
    ShortcutDef {
        id: "focus_south",
        category: "ウィンドウ",
        label: "下のウィンドウへフォーカス",
        default_bindings: &["<Super>Down"],
        default_command: None,
    },
    ShortcutDef {
        id: "swap_snap_west",
        category: "ウィンドウ",
        label: "左へ入れ替え / 左半分スナップ",
        default_bindings: &["<Super><Shift>Left"],
        default_command: None,
    },
    ShortcutDef {
        id: "swap_snap_east",
        category: "ウィンドウ",
        label: "右へ入れ替え / 右半分スナップ",
        default_bindings: &["<Super><Shift>Right"],
        default_command: None,
    },
    ShortcutDef {
        id: "swap_snap_north",
        category: "ウィンドウ",
        label: "上へ入れ替え / 最大化",
        default_bindings: &["<Super><Shift>Up"],
        default_command: None,
    },
    ShortcutDef {
        id: "swap_snap_south",
        category: "ウィンドウ",
        label: "下へ入れ替え / 復元",
        default_bindings: &["<Super><Shift>Down"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_left_half",
        category: "ウィンドウ",
        label: "左半分タイル",
        default_bindings: &["<Super><Alt>Left", "<Super>KP_4"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_right_half",
        category: "ウィンドウ",
        label: "右半分タイル",
        default_bindings: &["<Super><Alt>Right", "<Super>KP_6"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_top_half",
        category: "ウィンドウ",
        label: "上半分タイル",
        default_bindings: &["<Super><Alt>Up", "<Super>KP_8"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_bottom_half",
        category: "ウィンドウ",
        label: "下半分タイル",
        default_bindings: &["<Super><Alt>Down", "<Super>KP_2"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_top_left",
        category: "ウィンドウ",
        label: "左上 1/4 タイル",
        default_bindings: &["<Super>KP_7"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_top_right",
        category: "ウィンドウ",
        label: "右上 1/4 タイル",
        default_bindings: &["<Super>KP_9"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_bottom_left",
        category: "ウィンドウ",
        label: "左下 1/4 タイル",
        default_bindings: &["<Super>KP_1"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_bottom_right",
        category: "ウィンドウ",
        label: "右下 1/4 タイル",
        default_bindings: &["<Super>KP_3"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_maximize",
        category: "ウィンドウ",
        label: "最大化 (タイル)",
        default_bindings: &["<Super><Alt>f", "<Super>KP_5"],
        default_command: None,
    },
    ShortcutDef {
        id: "tile_restore",
        category: "ウィンドウ",
        label: "タイル復元",
        default_bindings: &["<Super>KP_0"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_fullscreen",
        category: "ウィンドウ",
        label: "フルスクリーン Space",
        default_bindings: &["<Super>f", "<Super><Control>f"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_floating",
        category: "ウィンドウ",
        label: "フローティング / タイリング切替",
        default_bindings: &["<Super>t"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_split",
        category: "ウィンドウ",
        label: "分割方向切替",
        default_bindings: &["<Super>j"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_tiling_mode",
        category: "ウィンドウ",
        label: "タイリングウィンドウモード切替",
        default_bindings: &["<Super>l", "<Super><Alt>l", "<Super><Control><Alt>f"],
        default_command: None,
    },
    ShortcutDef {
        id: "pop_window_out",
        category: "ウィンドウ",
        label: "ピン留め (全スペース表示)",
        default_bindings: &["<Super>o"],
        default_command: None,
    },
    ShortcutDef {
        id: "minimize_window",
        category: "ウィンドウ",
        label: "ウィンドウを最小化",
        default_bindings: &["<Super>m"],
        default_command: None,
    },
    ShortcutDef {
        id: "show_desktop",
        category: "ウィンドウ",
        label: "デスクトップを表示",
        default_bindings: &["<Super>d"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_scratchpad",
        category: "ウィンドウ",
        label: "スクラッチパッド表示切替",
        default_bindings: &["<Super>s"],
        default_command: None,
    },
    ShortcutDef {
        id: "move_to_scratchpad",
        category: "ウィンドウ",
        label: "スクラッチパッドへ移動 / 解除",
        default_bindings: &["<Super><Alt>s"],
        default_command: None,
    },
    ShortcutDef {
        id: "open_snap_layouts",
        category: "ウィンドウ",
        label: "スナップレイアウト選択",
        default_bindings: &["<Super>z"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_window_gaps",
        category: "ウィンドウ",
        label: "ウィンドウ間隔 0px / 8px 切替",
        default_bindings: &["<Super><Shift>BackSpace"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_w_dec",
        category: "ウィンドウ",
        label: "幅を縮小 (100px)",
        default_bindings: &["<Super>minus"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_w_inc",
        category: "ウィンドウ",
        label: "幅を拡大 (100px)",
        default_bindings: &["<Super>equal", "<Super>asciicircum"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_h_dec",
        category: "ウィンドウ",
        label: "高さを縮小 (100px)",
        default_bindings: &["<Super><Shift>minus"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_h_inc",
        category: "ウィンドウ",
        label: "高さを拡大 (100px)",
        default_bindings: &["<Super><Shift>equal", "<Super><Shift>asciicircum"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_w_dec_fine",
        category: "ウィンドウ",
        label: "幅を縮小 (25px)",
        default_bindings: &["<Super><Alt>minus"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_w_inc_fine",
        category: "ウィンドウ",
        label: "幅を拡大 (25px)",
        default_bindings: &["<Super><Alt>equal", "<Super><Alt>asciicircum"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_h_dec_fine",
        category: "ウィンドウ",
        label: "高さを縮小 (25px)",
        default_bindings: &["<Super><Shift><Alt>minus"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_h_inc_fine",
        category: "ウィンドウ",
        label: "高さを拡大 (25px)",
        default_bindings: &["<Super><Shift><Alt>equal", "<Super><Shift><Alt>asciicircum"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_w_dec_large",
        category: "ウィンドウ",
        label: "幅を縮小 (300px)",
        default_bindings: &["<Super><Control>minus"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_w_inc_large",
        category: "ウィンドウ",
        label: "幅を拡大 (300px)",
        default_bindings: &["<Super><Control>equal", "<Super><Control>asciicircum"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_h_dec_large",
        category: "ウィンドウ",
        label: "高さを縮小 (300px)",
        default_bindings: &["<Super><Shift><Control>minus"],
        default_command: None,
    },
    ShortcutDef {
        id: "resize_h_inc_large",
        category: "ウィンドウ",
        label: "高さを拡大 (300px)",
        default_bindings: &["<Super><Shift><Control>equal", "<Super><Shift><Control>asciicircum"],
        default_command: None,
    },
    // --- ワークスペース ---
    ShortcutDef {
        id: "ws_next",
        category: "ワークスペース",
        label: "次のスペースへ",
        default_bindings: &["<Super>Tab", "<Super>Page_Down", "<Control><Alt>Right"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_prev",
        category: "ワークスペース",
        label: "前のスペースへ",
        default_bindings: &["<Super><Shift>Tab", "<Super>Page_Up", "<Control><Alt>Left"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_former",
        category: "ワークスペース",
        label: "直前のスペースへ戻る",
        default_bindings: &["<Super><Control>Tab"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_next",
        category: "ワークスペース",
        label: "ウィンドウを次のスペースへ移動",
        default_bindings: &["<Super><Shift>Page_Down", "<Control><Shift><Alt>Right"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_prev",
        category: "ワークスペース",
        label: "ウィンドウを前のスペースへ移動",
        default_bindings: &["<Super><Shift>Page_Up", "<Control><Shift><Alt>Left"],
        default_command: None,
    },
    ShortcutDef {
        id: "switcher_next",
        category: "ワークスペース",
        label: "次のウィンドウへ切替",
        default_bindings: &["<Alt>Tab"],
        default_command: None,
    },
    ShortcutDef {
        id: "switcher_prev",
        category: "ワークスペース",
        label: "前のウィンドウへ切替",
        default_bindings: &["<Shift><Alt>Tab"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_1",
        category: "ワークスペース",
        label: "スペース 1 へ切替",
        default_bindings: &["<Super>1", "<Super>Home"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_2",
        category: "ワークスペース",
        label: "スペース 2 へ切替",
        default_bindings: &["<Super>2"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_3",
        category: "ワークスペース",
        label: "スペース 3 へ切替",
        default_bindings: &["<Super>3"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_4",
        category: "ワークスペース",
        label: "スペース 4 へ切替",
        default_bindings: &["<Super>4"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_5",
        category: "ワークスペース",
        label: "スペース 5 へ切替",
        default_bindings: &["<Super>5"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_6",
        category: "ワークスペース",
        label: "スペース 6 へ切替",
        default_bindings: &["<Super>6"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_7",
        category: "ワークスペース",
        label: "スペース 7 へ切替",
        default_bindings: &["<Super>7"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_8",
        category: "ワークスペース",
        label: "スペース 8 へ切替",
        default_bindings: &["<Super>8"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_9",
        category: "ワークスペース",
        label: "スペース 9 へ切替",
        default_bindings: &["<Super>9"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_10",
        category: "ワークスペース",
        label: "スペース 10 へ切替",
        default_bindings: &["<Super>0"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_1",
        category: "ワークスペース",
        label: "スペース 1 へ移動 (追従)",
        default_bindings: &["<Super><Shift>1"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_2",
        category: "ワークスペース",
        label: "スペース 2 へ移動 (追従)",
        default_bindings: &["<Super><Shift>2"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_3",
        category: "ワークスペース",
        label: "スペース 3 へ移動 (追従)",
        default_bindings: &["<Super><Shift>3"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_4",
        category: "ワークスペース",
        label: "スペース 4 へ移動 (追従)",
        default_bindings: &["<Super><Shift>4"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_5",
        category: "ワークスペース",
        label: "スペース 5 へ移動 (追従)",
        default_bindings: &["<Super><Shift>5"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_6",
        category: "ワークスペース",
        label: "スペース 6 へ移動 (追従)",
        default_bindings: &["<Super><Shift>6"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_7",
        category: "ワークスペース",
        label: "スペース 7 へ移動 (追従)",
        default_bindings: &["<Super><Shift>7"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_8",
        category: "ワークスペース",
        label: "スペース 8 へ移動 (追従)",
        default_bindings: &["<Super><Shift>8"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_9",
        category: "ワークスペース",
        label: "スペース 9 へ移動 (追従)",
        default_bindings: &["<Super><Shift>9"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_10",
        category: "ワークスペース",
        label: "スペース 10 へ移動 (追従)",
        default_bindings: &["<Super><Shift>0"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_1",
        category: "ワークスペース",
        label: "スペース 1 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>1"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_2",
        category: "ワークスペース",
        label: "スペース 2 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>2"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_3",
        category: "ワークスペース",
        label: "スペース 3 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>3"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_4",
        category: "ワークスペース",
        label: "スペース 4 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>4"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_5",
        category: "ワークスペース",
        label: "スペース 5 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>5"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_6",
        category: "ワークスペース",
        label: "スペース 6 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>6"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_7",
        category: "ワークスペース",
        label: "スペース 7 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>7"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_8",
        category: "ワークスペース",
        label: "スペース 8 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>8"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_9",
        category: "ワークスペース",
        label: "スペース 9 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>9"],
        default_command: None,
    },
    ShortcutDef {
        id: "ws_move_silent_10",
        category: "ワークスペース",
        label: "スペース 10 へ移動 (静か)",
        default_bindings: &["<Super><Shift><Alt>0"],
        default_command: None,
    },
    // --- モニター ---
    ShortcutDef {
        id: "monitor_focus_next",
        category: "モニター",
        label: "次のモニターへフォーカス",
        default_bindings: &["<Control><Alt>Tab"],
        default_command: None,
    },
    ShortcutDef {
        id: "monitor_focus_prev",
        category: "モニター",
        label: "前のモニターへフォーカス",
        default_bindings: &["<Shift><Control><Alt>Tab"],
        default_command: None,
    },
    ShortcutDef {
        id: "monitor_move_west",
        category: "モニター",
        label: "左のモニターへ移動",
        default_bindings: &["<Super><Shift><Control>Left"],
        default_command: None,
    },
    ShortcutDef {
        id: "monitor_move_east",
        category: "モニター",
        label: "右のモニターへ移動",
        default_bindings: &["<Super><Shift><Control>Right"],
        default_command: None,
    },
    ShortcutDef {
        id: "monitor_move_north",
        category: "モニター",
        label: "上のモニターへ移動",
        default_bindings: &["<Super><Shift><Control>Up"],
        default_command: None,
    },
    ShortcutDef {
        id: "monitor_move_south",
        category: "モニター",
        label: "下のモニターへ移動",
        default_bindings: &["<Super><Shift><Control>Down"],
        default_command: None,
    },
    // --- パネル・設定 ---
    ShortcutDef {
        id: "toggle_top_bar",
        category: "パネル・設定",
        label: "トップバー表示切替",
        default_bindings: &["<Super><Shift>space"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_appearance",
        category: "パネル・設定",
        label: "ライト / ダーク切替",
        default_bindings: &["<Super><Shift><Control>space"],
        default_command: None,
    },
    ShortcutDef {
        id: "settings_appearance",
        category: "パネル・設定",
        label: "外観・壁紙・テーマ設定",
        default_bindings: &[
            "<Super><Control>space",
            "<Super><Control>w",
            "<Super><Control>t",
        ],
        default_command: Some("nixos-system-settings --panel appearance"),
    },
    ShortcutDef {
        id: "show_clipboard",
        category: "パネル・設定",
        label: "クリップボード履歴",
        default_bindings: &["<Super><Control>v"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_control_center",
        category: "パネル・設定",
        label: "コントロールセンター",
        default_bindings: &["<Super><Control>o"],
        default_command: None,
    },
    ShortcutDef {
        id: "panel_system_manager",
        category: "パネル・設定",
        label: "システム管理",
        default_bindings: &["<Super><Control>h"],
        default_command: Some("system-manager"),
    },
    ShortcutDef {
        id: "panel_airdrop",
        category: "パネル・設定",
        label: "AirDrop (共有)",
        default_bindings: &["<Super><Control>s"],
        default_command: Some("airdrop"),
    },
    ShortcutDef {
        id: "settings_sound",
        category: "パネル・設定",
        label: "サウンド設定",
        default_bindings: &["<Super><Control>a"],
        default_command: Some("nixos-system-settings --panel sound"),
    },
    ShortcutDef {
        id: "settings_bluetooth",
        category: "パネル・設定",
        label: "Bluetooth 設定",
        default_bindings: &["<Super><Control>b"],
        default_command: Some("nixos-system-settings --panel bluetooth"),
    },
    ShortcutDef {
        id: "settings_display",
        category: "パネル・設定",
        label: "ディスプレイ設定",
        default_bindings: &["<Super><Control>d"],
        default_command: Some("nixos-system-settings --panel display"),
    },
    ShortcutDef {
        id: "settings_network",
        category: "パネル・設定",
        label: "ネットワーク設定",
        default_bindings: &["<Super><Control>n"],
        default_command: Some("nixos-system-settings --panel network"),
    },
    ShortcutDef {
        id: "settings_power",
        category: "パネル・設定",
        label: "電源設定",
        default_bindings: &["<Super><Control>p"],
        default_command: Some("nixos-system-settings --panel power"),
    },
    ShortcutDef {
        id: "panel_opencode",
        category: "パネル・設定",
        label: "OpenCode",
        default_bindings: &["<Super><Control>x"],
        default_command: Some("opencode-desktop"),
    },
    ShortcutDef {
        id: "panel_antigravity",
        category: "パネル・設定",
        label: "Antigravity (エージェント)",
        default_bindings: &["<Super><Shift><Control>a"],
        default_command: Some("antigravity"),
    },
    ShortcutDef {
        id: "panel_calendar",
        category: "パネル・設定",
        label: "カレンダー (クイック)",
        default_bindings: &["<Super><Control><Alt>d"],
        default_command: Some("google-calendar"),
    },
    ShortcutDef {
        id: "show_time_osd",
        category: "パネル・設定",
        label: "現在時刻を表示 (OSD)",
        default_bindings: &["<Super><Control><Alt>t"],
        default_command: None,
    },
    // --- 通知 ---
    ShortcutDef {
        id: "notif_dismiss_latest",
        category: "通知",
        label: "最新の通知を閉じる",
        default_bindings: &["<Super>comma", "<Super><Alt>comma"],
        default_command: None,
    },
    ShortcutDef {
        id: "notif_dismiss_all",
        category: "通知",
        label: "すべての通知を閉じる",
        default_bindings: &["<Super><Shift>comma"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_notification_center",
        category: "通知",
        label: "通知センター",
        default_bindings: &["<Super><Shift><Alt>comma", "<Super><Control><Alt>w"],
        default_command: None,
    },
    ShortcutDef {
        id: "toggle_dnd",
        category: "通知",
        label: "おやすみモード切替",
        default_bindings: &["<Super><Control><Alt>comma"],
        default_command: None,
    },
    // --- キャプチャ ---
    ShortcutDef {
        id: "screenshot_full",
        category: "キャプチャ",
        label: "全画面スクリーンショット",
        default_bindings: &["Print", "<Super><Control><Alt>c"],
        default_command: None,
    },
    ShortcutDef {
        id: "screenshot_ocr",
        category: "キャプチャ",
        label: "範囲選択 / 囲んで検索 (OCR)",
        default_bindings: &[
            "<Shift>Print",
            "<Super>Print",
            "<Super><Control>Print",
            "<Super><Control>c",
        ],
        default_command: None,
    },
    ShortcutDef {
        id: "screen_record",
        category: "キャプチャ",
        label: "画面録画 (GPU Screen Recorder)",
        default_bindings: &["<Alt>Print", "<Super><Shift><Control><Alt>c"],
        default_command: Some("gpu-screen-recorder-gtk"),
    },
];

pub fn find_builtin(id: &str) -> Option<&'static ShortcutDef> {
    BUILTIN_SHORTCUTS.iter().find(|d| d.id == id)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomShortcut {
    pub id: String,
    pub label: String,
    pub command: String,
    pub bindings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindingsConfig {
    #[serde(default)]
    pub overrides: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub command_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub custom: Vec<CustomShortcut>,
}

fn canonicalize_list(bindings: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for b in bindings {
        if let Some(norm) = normalize_accel(b) {
            if !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

impl KeybindingsConfig {
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn load() -> Self {
        config_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let encoded = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, encoded)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn save(&self) -> io::Result<()> {
        let path = config_path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME/XDG_CONFIG_HOME unset"))?;
        self.save_to(&path)
    }

    pub fn effective_bindings(&self, id: &str) -> Vec<String> {
        if let Some(over) = self.overrides.get(id) {
            return canonicalize_list(over);
        }
        if let Some(def) = find_builtin(id) {
            return def
                .default_bindings
                .iter()
                .filter_map(|b| normalize_accel(b))
                .collect();
        }
        self.custom
            .iter()
            .find(|c| c.id == id)
            .map(|c| canonicalize_list(&c.bindings))
            .unwrap_or_default()
    }

    pub fn effective_command(&self, id: &str) -> Option<String> {
        if let Some(def) = find_builtin(id) {
            if let Some(over) = self.command_overrides.get(id) {
                let t = over.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
            return def.default_command.map(|s| s.to_string());
        }
        self.custom
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.command.clone())
    }

    pub fn is_modified(&self, id: &str) -> bool {
        self.overrides.contains_key(id) || self.command_overrides.contains_key(id)
    }

    pub fn set_bindings(&mut self, id: &str, bindings: Vec<String>) {
        let clean = canonicalize_list(&bindings);
        if let Some(def) = find_builtin(id) {
            let defaults: Vec<String> = def
                .default_bindings
                .iter()
                .filter_map(|b| normalize_accel(b))
                .collect();
            if clean == defaults {
                self.overrides.remove(id);
            } else {
                self.overrides.insert(id.to_string(), clean);
            }
        } else if let Some(c) = self.custom.iter_mut().find(|c| c.id == id) {
            c.bindings = clean;
        }
    }

    pub fn set_command(&mut self, id: &str, cmd: String) {
        let trimmed = cmd.trim().to_string();
        if let Some(def) = find_builtin(id) {
            if trimmed.is_empty() || def.default_command == Some(trimmed.as_str()) {
                self.command_overrides.remove(id);
            } else {
                self.command_overrides.insert(id.to_string(), trimmed);
            }
        } else if let Some(c) = self.custom.iter_mut().find(|c| c.id == id) {
            c.command = trimmed;
        }
    }

    pub fn reset_id(&mut self, id: &str) {
        self.overrides.remove(id);
        self.command_overrides.remove(id);
    }

    pub fn reset_all(&mut self) {
        self.overrides.clear();
        self.command_overrides.clear();
    }

    /// Finds an existing action holding `accel`, ignoring `ignore_id`.
    pub fn find_conflict(&self, accel: &str, ignore_id: Option<&str>) -> Option<(String, String)> {
        let target = normalize_accel(accel)?;
        for def in BUILTIN_SHORTCUTS {
            if ignore_id == Some(def.id) {
                continue;
            }
            if self.effective_bindings(def.id).iter().any(|b| b == &target) {
                return Some((def.id.to_string(), def.label.to_string()));
            }
        }
        for c in &self.custom {
            if ignore_id == Some(c.id.as_str()) {
                continue;
            }
            if canonicalize_list(&c.bindings).iter().any(|b| b == &target) {
                return Some((c.id.clone(), c.label.clone()));
            }
        }
        None
    }

    /// Removes only `accel` from the binding list of `id` (preserving any alternate keys).
    pub fn remove_accel_from(&mut self, id: &str, accel: &str) {
        let Some(target) = normalize_accel(accel) else {
            return;
        };
        let remaining: Vec<String> = self
            .effective_bindings(id)
            .into_iter()
            .filter(|b| b != &target)
            .collect();
        self.set_bindings(id, remaining);
    }

    pub fn add_custom(
        &mut self,
        label: String,
        command: String,
        bindings: Vec<String>,
    ) -> String {
        let mut used: HashSet<&str> = self.custom.iter().map(|c| c.id.as_str()).collect();
        for def in BUILTIN_SHORTCUTS {
            used.insert(def.id);
        }
        let mut n = 1usize;
        let id = loop {
            let cand = format!("custom_{n}");
            if !used.contains(cand.as_str()) {
                break cand;
            }
            n += 1;
        };
        self.custom.push(CustomShortcut {
            id: id.clone(),
            label: label.trim().to_string(),
            command: command.trim().to_string(),
            bindings: canonicalize_list(&bindings),
        });
        id
    }

    pub fn update_custom(
        &mut self,
        id: &str,
        label: String,
        command: String,
        bindings: Vec<String>,
    ) {
        if let Some(c) = self.custom.iter_mut().find(|c| c.id == id) {
            c.label = label.trim().to_string();
            c.command = command.trim().to_string();
            c.bindings = canonicalize_list(&bindings);
        }
    }

    pub fn remove_custom(&mut self, id: &str) {
        self.custom.retain(|c| c.id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_ids_categories_and_bindings_are_valid() {
        let mut ids = HashSet::new();
        for def in BUILTIN_SHORTCUTS {
            assert!(ids.insert(def.id), "duplicate builtin shortcut id: {}", def.id);
            assert!(
                SHORTCUT_CATEGORIES.contains(&def.category),
                "unknown category for {}: {}",
                def.id,
                def.category
            );
            assert!(!def.default_bindings.is_empty(), "empty defaults for {}", def.id);
            for b in def.default_bindings {
                let parsed = parse_accel(b)
                    .unwrap_or_else(|| panic!("invalid default binding {b} on {}", def.id));
                let canon = canonicalize_accel(
                    parsed.ctrl,
                    parsed.alt,
                    parsed.shift,
                    parsed.super_key,
                    &parsed.key,
                )
                .unwrap();
                assert_eq!(
                    canon, *b,
                    "default binding on {} should already be canonical",
                    def.id
                );
            }
        }
    }

    #[test]
    fn accel_parse_normalize_and_display_round_trip() {
        assert_eq!(
            normalize_accel("<Control><Super>L").as_deref(),
            Some("<Super><Control>l")
        );
        assert_eq!(
            normalize_accel("<Super><Shift>exclam").as_deref(),
            Some("<Super><Shift>1")
        );
        assert_eq!(format_accel_display("<Super><Control>l"), "Super + Ctrl + L");
        assert_eq!(format_accel_display("<Super><Alt>Left"), "Super + Alt + ←");
        assert_eq!(format_accel_display("<Super>asciicircum"), "Super + ^");
        assert_eq!(format_accel_display("Print"), "Print");
        assert_eq!(format_bindings_display(&[]), "無効");
    }

    #[test]
    fn conflict_detection_and_override_persistence_work() {
        let mut cfg = KeybindingsConfig::default();
        assert_eq!(
            cfg.find_conflict("<Control><Super>l", None).map(|(id, _)| id),
            Some("lock_screen".to_string())
        );
        assert!(cfg.find_conflict("<Super><Control>l", Some("lock_screen")).is_none());

        cfg.remove_accel_from("close_window", "<Super>q");
        assert_eq!(
            cfg.effective_bindings("close_window"),
            vec!["<Super>w", "<Alt>F4"]
        );
        assert!(cfg.is_modified("close_window"));

        cfg.set_command("open_terminal", "alacritty".to_string());
        assert_eq!(cfg.effective_command("open_terminal").as_deref(), Some("alacritty"));

        let cid = cfg.add_custom(
            "My Script".to_string(),
            "echo hi".to_string(),
            vec!["<Super><Alt>r".to_string()],
        );
        assert_eq!(
            cfg.find_conflict("<Super><Alt>r", None).map(|(id, _)| id),
            Some(cid.clone())
        );

        let dir = std::env::temp_dir().join(format!(
            "ringo-kb-test-{}-{}",
            std::process::id(),
            cid
        ));
        let path = config_path_in(&dir);
        cfg.save_to(&path).unwrap();
        let loaded = KeybindingsConfig::load_from(&path);
        assert_eq!(loaded, cfg);
        let _ = fs::remove_dir_all(&dir);
    }
}
