//! Ghostty-compatible configuration, keybindings, themes, CLI `+actions`, and Ringo accent color sync.

pub mod accent;
pub mod cli;
pub mod config;
pub mod keybind;
pub mod state;
pub mod themes;

pub use accent::{
    build_dynamic_bundle, build_fixed_bundle, load_active_accent_bundle,
    render_accent_conf, render_gtk_css, render_theme_file, AccentPaletteBundle,
    TerminalPalette,
};
pub use cli::{CliAction, CliCommand, parse_cli};
pub use config::{
    ClipboardPolicy, Config, CursorStyleCfg, RightClickAction, SubtitleMode,
    TitlebarStyle, DEFAULT_RINGO_TERMINAL_CONFIG,
};
pub use keybind::{Action, KeyBinding, KeyModsCfg, KeySpec, SplitDir, SplitFocus};
pub use state::{
    default_ui_state_path, resolve_sidebar_prefs, ui_state_path, ResolvedSidebarPrefs, UiState,
    MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH,
};
pub use themes::{builtin_theme_names, resolve_theme};
