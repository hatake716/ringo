//! Input routing: XKB `jp`/`jp106`, Super-tap Overview, all Ringo & Tile Assistant keybindings,
//! Snap Assist (Tiling Popup) + Snap Layouts (`Super+Z`) navigation, drag-to-untile,
//! complementing tile-group resize, `zwp_keyboard_shortcuts_inhibit_v1`, and 3-finger gestures.

use ringo_common::gestures::{
    config_path as gestures_config_path, GestureBinding, GesturesConfig, StrokeRecognizer,
    GESTURE_ACTIONS,
};
use ringo_common::keybindings::{
    config_path as keybindings_config_path, parse_accel, KeybindingsConfig, BUILTIN_SHORTCUTS,
};
use ringo_ipc::{
    CompositorCommand, CompositorEvent, OsdEvent, OsdKind, RectI32, ScreenshotMode, TiledState,
    TilingSettings,
};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
    GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent,
    KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::input::keyboard::{keysyms, FilterResult, Keysym, ModifiersState};
use smithay::input::SeatHandler;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, Focus as PointerGrabFocus,
    GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent as PointerGesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent as PointerGestureSwipeUpdateEvent,
    GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::{RectangleKind, RegionAttributes};
use smithay::wayland::pointer_constraints::{with_pointer_constraint, PointerConstraint};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use crate::render::decorations::{
    hit_test_ssd, is_in_traffic_light_cluster, ssd_hit_cursor, SsdButton, SsdHit,
};
use crate::render::MouseGestureOverlay;
use crate::session::spawn_detached_scoped;
use crate::state::{InteractiveGrab, RingoState};
use crate::wm::{
    compute_snap_layout_bar_geometry, compute_tiling_popup_geometry, rect_add_gaps, Direction,
    TileAction, SNAP_LAYOUTS, UNTAB_DRAG_DEADZONE_PX,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    None,
    VtSwitch(i32),
    SuperTap,
    ToggleOverview,
    ToggleAppGrid,
    LaunchSpotlight,
    LaunchCommand(String),
    SwitcherStep(i32),
    FocusDirection(Direction),
    FocusMonitorDelta(i32),
    MoveFocusedToMonitor(Direction),
    Tile(TiledState),
    TileAction(TileAction),
    SwapOrSnap(Direction),
    ToggleFloatingTiling,
    ToggleWindowSplit,
    ToggleTilingWindowMode,
    PopWindowOut,
    ToggleScratchpad,
    MoveFocusedToScratchpad,
    ResizeFocused(i32, i32),
    ToggleWindowGaps,
    StepWorkspace(i32),
    StepWorkspaceRow(i32),
    SwitchFormerWorkspace,
    MoveFocusedToWorkspaceDelta(i32),
    MoveFocusedToWorkspace { index: usize, follow: bool },
    SwitchWorkspace(usize),
    ToggleFullscreenSpace,
    ToggleShowDesktop,
    ShowForceQuit,
    ShowSystemMenu,
    PowerButton,
    ShowKeybindings { tmux_only: bool },
    ShowClipboardManager,
    ToggleControlCenter,
    ToggleNotificationCenter,
    ToggleTopBar,
    ToggleAppearanceMode,
    ToggleDnd,
    NotificationDismissLatest,
    NotificationDismissAll,
    ShowTimeOsd,
    LockScreen,
    CloseFocused,
    CloseAllWindows,
    MinimizeFocused,
    Screenshot(ScreenshotMode),
    VolumeStep(i32),
    VolumeMute,
    MicMute,
    MediaAction(&'static str),
    BrightnessStep(i32),
}

/// Maps a canonical key name from `ringo_common::keybindings` to an XKB keysym.
pub fn key_name_to_keysym(name: &str) -> Option<u32> {
    let sym = match name {
        "Left" => keysyms::KEY_Left,
        "Right" => keysyms::KEY_Right,
        "Up" => keysyms::KEY_Up,
        "Down" => keysyms::KEY_Down,
        "KP_0" | "KP_Insert" => keysyms::KEY_KP_0,
        "KP_1" | "KP_End" => keysyms::KEY_KP_1,
        "KP_2" | "KP_Down" => keysyms::KEY_KP_2,
        "KP_3" | "KP_Next" | "KP_Page_Down" => keysyms::KEY_KP_3,
        "KP_4" | "KP_Left" => keysyms::KEY_KP_4,
        "KP_5" | "KP_Begin" => keysyms::KEY_KP_5,
        "KP_6" | "KP_Right" => keysyms::KEY_KP_6,
        "KP_7" | "KP_Home" => keysyms::KEY_KP_7,
        "KP_8" | "KP_Up" => keysyms::KEY_KP_8,
        "KP_9" | "KP_Prior" | "KP_Page_Up" => keysyms::KEY_KP_9,
        "Page_Up" => keysyms::KEY_Page_Up,
        "Page_Down" => keysyms::KEY_Page_Down,
        "space" => keysyms::KEY_space,
        "Return" => keysyms::KEY_Return,
        "Tab" => keysyms::KEY_Tab,
        "Home" => keysyms::KEY_Home,
        "End" => keysyms::KEY_End,
        "Escape" => keysyms::KEY_Escape,
        "BackSpace" => keysyms::KEY_BackSpace,
        "Delete" => keysyms::KEY_Delete,
        "Print" => keysyms::KEY_Print,
        "comma" => keysyms::KEY_comma,
        "period" => keysyms::KEY_period,
        "minus" => keysyms::KEY_minus,
        "equal" => keysyms::KEY_equal,
        "asciicircum" => keysyms::KEY_asciicircum,
        "slash" => keysyms::KEY_slash,
        "F1" => keysyms::KEY_F1,
        "F2" => keysyms::KEY_F2,
        "F3" => keysyms::KEY_F3,
        "F4" => keysyms::KEY_F4,
        "F5" => keysyms::KEY_F5,
        "F6" => keysyms::KEY_F6,
        "F7" => keysyms::KEY_F7,
        "F8" => keysyms::KEY_F8,
        "F9" => keysyms::KEY_F9,
        "F10" => keysyms::KEY_F10,
        "F11" => keysyms::KEY_F11,
        "F12" => keysyms::KEY_F12,
        other if other.len() == 1 => {
            let b = other.as_bytes()[0];
            if b.is_ascii_alphabetic() {
                b.to_ascii_lowercase() as u32
            } else if b.is_ascii_digit() {
                b as u32
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(sym)
}

/// Parses a GNOME accelerator string such as `<Super>Left`, `<Control><Super>c`, or `<Super>KP_7`.
pub fn parse_accelerator(spec: &str) -> Option<(bool, bool, bool, bool, u32)> {
    let parsed = parse_accel(spec)?;
    let sym = key_name_to_keysym(&parsed.key)?;
    Some((parsed.ctrl, parsed.alt, parsed.shift, parsed.super_key, sym))
}

fn matches_accel_list(mods: ModifiersState, sym: Keysym, list: &[String]) -> bool {
    let raw = sym.raw();
    let lower_raw = if (keysyms::KEY_A..=keysyms::KEY_Z).contains(&raw) {
        raw + 32
    } else {
        raw
    };
    for spec in list {
        if let Some((ctrl, alt, shift, super_key, target)) = parse_accelerator(spec) {
            let sym_match = raw == target || lower_raw == target;
            if sym_match
                && mods.ctrl == ctrl
                && mods.alt == alt
                && mods.shift == shift
                && mods.logo == super_key
            {
                return true;
            }
        }
    }
    false
}

/// Pre-parsed tiling shortcut table to avoid allocating/parsing accelerator strings per keypress.
#[derive(Debug, Clone, Default)]
pub struct PrecompiledTilingBindings {
    entries: Vec<(bool, bool, bool, bool, u32, TileAction)>,
}

impl PrecompiledTilingBindings {
    pub fn from_settings(settings: &TilingSettings) -> Self {
        let table: &[(&[String], TileAction)] = &[
            (&settings.key_tile_left_half, TileAction::LeftHalf),
            (&settings.key_tile_right_half, TileAction::RightHalf),
            (&settings.key_tile_top_half, TileAction::TopHalf),
            (&settings.key_tile_bottom_half, TileAction::BottomHalf),
            (&settings.key_tile_topleft_quarter, TileAction::TopLeft),
            (&settings.key_tile_topright_quarter, TileAction::TopRight),
            (&settings.key_tile_bottomleft_quarter, TileAction::BottomLeft),
            (&settings.key_tile_bottomright_quarter, TileAction::BottomRight),
            (&settings.key_tile_maximize, TileAction::Maximize),
            (&settings.key_tile_maximize_vertically, TileAction::MaximizeVertically),
            (&settings.key_tile_maximize_horizontally, TileAction::MaximizeHorizontally),
            (&settings.key_restore_window, TileAction::Restore),
            (&settings.key_center_window, TileAction::Center),
            (&settings.key_auto_tile, TileAction::AutoTile),
            (&settings.key_toggle_tiling_popup, TileAction::ToggleTilingPopup),
        ];
        let mut entries = Vec::with_capacity(24);
        for &(list, action) in table {
            for spec in list {
                if let Some((ctrl, alt, shift, super_key, target)) = parse_accelerator(spec) {
                    entries.push((ctrl, alt, shift, super_key, target, action));
                }
            }
        }
        Self { entries }
    }

    pub fn match_key(&self, mods: ModifiersState, sym: Keysym) -> Option<TileAction> {
        let raw = sym.raw();
        let lower_raw = if (keysyms::KEY_A..=keysyms::KEY_Z).contains(&raw) {
            raw + 32
        } else {
            raw
        };
        for &(ctrl, alt, shift, super_key, target, action) in &self.entries {
            if (raw == target || lower_raw == target)
                && mods.ctrl == ctrl
                && mods.alt == alt
                && mods.shift == shift
                && mods.logo == super_key
            {
                return Some(action);
            }
        }
        None
    }
}

/// Matches user-configured Tile Assistant dconf shortcuts before falling back to standard keybindings.
pub fn match_tiling_keybinding(
    mods: ModifiersState,
    sym: Keysym,
    settings: &TilingSettings,
) -> Option<TileAction> {
    let table: &[(&[String], TileAction)] = &[
        (&settings.key_tile_left_half, TileAction::LeftHalf),
        (&settings.key_tile_right_half, TileAction::RightHalf),
        (&settings.key_tile_top_half, TileAction::TopHalf),
        (&settings.key_tile_bottom_half, TileAction::BottomHalf),
        (&settings.key_tile_topleft_quarter, TileAction::TopLeft),
        (&settings.key_tile_topright_quarter, TileAction::TopRight),
        (&settings.key_tile_bottomleft_quarter, TileAction::BottomLeft),
        (&settings.key_tile_bottomright_quarter, TileAction::BottomRight),
        (&settings.key_tile_maximize, TileAction::Maximize),
        (&settings.key_tile_maximize_vertically, TileAction::MaximizeVertically),
        (&settings.key_tile_maximize_horizontally, TileAction::MaximizeHorizontally),
        (&settings.key_restore_window, TileAction::Restore),
        (&settings.key_center_window, TileAction::Center),
        (&settings.key_auto_tile, TileAction::AutoTile),
        (&settings.key_toggle_tiling_popup, TileAction::ToggleTilingPopup),
    ];
    for &(list, action) in table {
        if matches_accel_list(mods, sym, list) {
            return Some(action);
        }
    }
    None
}

/// Normalizes ASCII uppercase and JIS/US shifted punctuation symbols back to base keysyms.
fn normalize_shifted_sym(raw: u32) -> u32 {
    if (keysyms::KEY_A..=keysyms::KEY_Z).contains(&raw) {
        return raw + 32;
    }
    match raw {
        keysyms::KEY_exclam => keysyms::KEY_1,
        keysyms::KEY_quotedbl | keysyms::KEY_at => keysyms::KEY_2,
        keysyms::KEY_numbersign => keysyms::KEY_3,
        keysyms::KEY_dollar => keysyms::KEY_4,
        keysyms::KEY_percent => keysyms::KEY_5,
        keysyms::KEY_ampersand => keysyms::KEY_6,
        keysyms::KEY_apostrophe => keysyms::KEY_7,
        keysyms::KEY_parenleft => keysyms::KEY_8,
        keysyms::KEY_parenright => keysyms::KEY_9,
        keysyms::KEY_asciitilde => keysyms::KEY_equal,
        keysyms::KEY_plus => keysyms::KEY_equal,
        keysyms::KEY_underscore => keysyms::KEY_minus,
        keysyms::KEY_question => keysyms::KEY_slash,
        keysyms::KEY_less => keysyms::KEY_comma,
        keysyms::KEY_greater => keysyms::KEY_period,
        _ => raw,
    }
}

/// Maps a `ringo_common::keybindings::BUILTIN_SHORTCUTS` ID to its compositor `KeyAction`.
pub fn action_from_builtin_id(id: &str, command: Option<&str>) -> Option<KeyAction> {
    if let Some(cmd) = command.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(KeyAction::LaunchCommand(cmd.to_string()));
    }
    let act = match id {
        "launch_spotlight" => KeyAction::LaunchSpotlight,
        "toggle_app_grid" => KeyAction::ToggleAppGrid,
        "show_keybindings" => KeyAction::ShowKeybindings { tmux_only: false },
        "show_tmux_keybindings" => KeyAction::ShowKeybindings { tmux_only: true },
        "show_system_menu" => KeyAction::ShowSystemMenu,
        "show_force_quit" => KeyAction::ShowForceQuit,
        "lock_screen" => KeyAction::LockScreen,
        "close_window" => KeyAction::CloseFocused,
        "close_all_windows" => KeyAction::CloseAllWindows,
        "focus_west" => KeyAction::FocusDirection(Direction::West),
        "focus_east" => KeyAction::FocusDirection(Direction::East),
        "focus_north" => KeyAction::FocusDirection(Direction::North),
        "focus_south" => KeyAction::FocusDirection(Direction::South),
        "swap_snap_west" => KeyAction::SwapOrSnap(Direction::West),
        "swap_snap_east" => KeyAction::SwapOrSnap(Direction::East),
        "swap_snap_north" => KeyAction::SwapOrSnap(Direction::North),
        "swap_snap_south" => KeyAction::SwapOrSnap(Direction::South),
        "tile_left_half" => KeyAction::TileAction(TileAction::LeftHalf),
        "tile_right_half" => KeyAction::TileAction(TileAction::RightHalf),
        "tile_top_half" => KeyAction::TileAction(TileAction::TopHalf),
        "tile_bottom_half" => KeyAction::TileAction(TileAction::BottomHalf),
        "tile_top_left" => KeyAction::TileAction(TileAction::TopLeft),
        "tile_top_right" => KeyAction::TileAction(TileAction::TopRight),
        "tile_bottom_left" => KeyAction::TileAction(TileAction::BottomLeft),
        "tile_bottom_right" => KeyAction::TileAction(TileAction::BottomRight),
        "tile_maximize" => KeyAction::Tile(TiledState::Maximized),
        "tile_restore" => KeyAction::TileAction(TileAction::Restore),
        "toggle_fullscreen" => KeyAction::ToggleFullscreenSpace,
        "toggle_floating" => KeyAction::ToggleFloatingTiling,
        "toggle_split" => KeyAction::ToggleWindowSplit,
        "toggle_tiling_mode" => KeyAction::ToggleTilingWindowMode,
        "pop_window_out" => KeyAction::PopWindowOut,
        "minimize_window" => KeyAction::MinimizeFocused,
        "show_desktop" => KeyAction::ToggleShowDesktop,
        "toggle_scratchpad" => KeyAction::ToggleScratchpad,
        "move_to_scratchpad" => KeyAction::MoveFocusedToScratchpad,
        "open_snap_layouts" => KeyAction::TileAction(TileAction::OpenSnapLayouts),
        "toggle_window_gaps" => KeyAction::ToggleWindowGaps,
        "resize_w_dec" => KeyAction::ResizeFocused(-100, 0),
        "resize_w_inc" => KeyAction::ResizeFocused(100, 0),
        "resize_h_dec" => KeyAction::ResizeFocused(0, -100),
        "resize_h_inc" => KeyAction::ResizeFocused(0, 100),
        "resize_w_dec_fine" => KeyAction::ResizeFocused(-25, 0),
        "resize_w_inc_fine" => KeyAction::ResizeFocused(25, 0),
        "resize_h_dec_fine" => KeyAction::ResizeFocused(0, -25),
        "resize_h_inc_fine" => KeyAction::ResizeFocused(0, 25),
        "resize_w_dec_large" => KeyAction::ResizeFocused(-300, 0),
        "resize_w_inc_large" => KeyAction::ResizeFocused(300, 0),
        "resize_h_dec_large" => KeyAction::ResizeFocused(0, -300),
        "resize_h_inc_large" => KeyAction::ResizeFocused(0, 300),
        "ws_next" => KeyAction::StepWorkspace(1),
        "ws_prev" => KeyAction::StepWorkspace(-1),
        "ws_former" => KeyAction::SwitchFormerWorkspace,
        "ws_move_next" => KeyAction::MoveFocusedToWorkspaceDelta(1),
        "ws_move_prev" => KeyAction::MoveFocusedToWorkspaceDelta(-1),
        "switcher_next" => KeyAction::SwitcherStep(1),
        "switcher_prev" => KeyAction::SwitcherStep(-1),
        "monitor_focus_next" => KeyAction::FocusMonitorDelta(1),
        "monitor_focus_prev" => KeyAction::FocusMonitorDelta(-1),
        "monitor_move_west" => KeyAction::MoveFocusedToMonitor(Direction::West),
        "monitor_move_east" => KeyAction::MoveFocusedToMonitor(Direction::East),
        "monitor_move_north" => KeyAction::MoveFocusedToMonitor(Direction::North),
        "monitor_move_south" => KeyAction::MoveFocusedToMonitor(Direction::South),
        "toggle_top_bar" => KeyAction::ToggleTopBar,
        "toggle_appearance" => KeyAction::ToggleAppearanceMode,
        "show_clipboard" => KeyAction::ShowClipboardManager,
        "toggle_control_center" => KeyAction::ToggleControlCenter,
        "show_time_osd" => KeyAction::ShowTimeOsd,
        "notif_dismiss_latest" => KeyAction::NotificationDismissLatest,
        "notif_dismiss_all" => KeyAction::NotificationDismissAll,
        "toggle_notification_center" => KeyAction::ToggleNotificationCenter,
        "toggle_dnd" => KeyAction::ToggleDnd,
        "screenshot_full" => KeyAction::Screenshot(ScreenshotMode::Full),
        "screenshot_ocr" => KeyAction::Screenshot(ScreenshotMode::CircleToSearch),
        _ => {
            if let Some(n) = id.strip_prefix("ws_move_silent_").and_then(|s| s.parse::<usize>().ok()) {
                if (1..=10).contains(&n) {
                    return Some(KeyAction::MoveFocusedToWorkspace {
                        index: n - 1,
                        follow: false,
                    });
                }
            } else if let Some(n) = id.strip_prefix("ws_move_").and_then(|s| s.parse::<usize>().ok()) {
                if (1..=10).contains(&n) {
                    return Some(KeyAction::MoveFocusedToWorkspace {
                        index: n - 1,
                        follow: true,
                    });
                }
            } else if let Some(n) = id.strip_prefix("ws_").and_then(|s| s.parse::<usize>().ok()) {
                if (1..=10).contains(&n) {
                    return Some(KeyAction::SwitchWorkspace(n - 1));
                }
            }
            return None;
        }
    };
    Some(act)
}

#[derive(Debug, Clone)]
struct CompiledBinding {
    ctrl: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
    sym: u32,
    action: KeyAction,
}

/// Live-reloading keybinding matcher backed by `~/.config/ringo/keybindings.json`.
pub struct KeybindingsRuntime {
    config: KeybindingsConfig,
    compiled: Vec<CompiledBinding>,
    path: Option<PathBuf>,
    last_mtime: Option<SystemTime>,
    last_check: Instant,
}

fn compile_bindings(config: &KeybindingsConfig) -> Vec<CompiledBinding> {
    let mut compiled = Vec::new();
    // Custom shortcuts are matched ahead of builtins so user additions feel authoritative.
    for c in &config.custom {
        let cmd = c.command.trim();
        if cmd.is_empty() {
            continue;
        }
        let action = KeyAction::LaunchCommand(cmd.to_string());
        for spec in &c.bindings {
            if let Some((ctrl, alt, shift, super_key, sym)) = parse_accelerator(spec) {
                compiled.push(CompiledBinding {
                    ctrl,
                    alt,
                    shift,
                    super_key,
                    sym,
                    action: action.clone(),
                });
            }
        }
    }
    for def in BUILTIN_SHORTCUTS {
        let cmd = config.effective_command(def.id);
        let Some(action) = action_from_builtin_id(def.id, cmd.as_deref()) else {
            continue;
        };
        for spec in config.effective_bindings(def.id) {
            if let Some((ctrl, alt, shift, super_key, sym)) = parse_accelerator(&spec) {
                compiled.push(CompiledBinding {
                    ctrl,
                    alt,
                    shift,
                    super_key,
                    sym,
                    action: action.clone(),
                });
            }
        }
    }
    compiled
}

fn file_mtime(path: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

impl KeybindingsRuntime {
    pub fn from_config(config: KeybindingsConfig) -> Self {
        let compiled = compile_bindings(&config);
        Self {
            config,
            compiled,
            path: None,
            last_mtime: None,
            last_check: Instant::now(),
        }
    }

    pub fn load() -> Self {
        let path = keybindings_config_path();
        let last_mtime = path.as_ref().and_then(file_mtime);
        let config = path
            .as_deref()
            .map(KeybindingsConfig::load_from)
            .unwrap_or_default();
        let compiled = compile_bindings(&config);
        Self {
            config,
            compiled,
            path,
            last_mtime,
            last_check: Instant::now(),
        }
    }

    pub fn reload_if_changed(&mut self) -> bool {
        let Some(path) = self.path.clone() else {
            return false;
        };
        let now = Instant::now();
        if now.saturating_duration_since(self.last_check) < Duration::from_millis(250) {
            return false;
        }
        self.last_check = now;
        let cur_mtime = file_mtime(&path);
        if cur_mtime == self.last_mtime {
            return false;
        }
        self.last_mtime = cur_mtime;
        self.config = KeybindingsConfig::load_from(&path);
        self.compiled = compile_bindings(&self.config);
        true
    }

    pub fn match_key(&self, mods: ModifiersState, sym: Keysym, raw_sym: Option<Keysym>) -> KeyAction {
        let hw = match_hardware_or_vt(mods, sym);
        if hw != KeyAction::None {
            return hw;
        }
        let mod_raw = sym.raw();
        let base = raw_sym
            .map(|s| normalize_shifted_sym(s.raw()))
            .unwrap_or_else(|| normalize_shifted_sym(mod_raw));
        let mod_norm = normalize_shifted_sym(mod_raw);
        for b in &self.compiled {
            let sym_match = b.sym == base || b.sym == mod_norm || b.sym == mod_raw;
            if sym_match
                && b.ctrl == mods.ctrl
                && b.alt == mods.alt
                && b.shift == mods.shift
                && b.super_key == mods.logo
            {
                return b.action.clone();
            }
        }
        KeyAction::None
    }
}

fn is_power_button_sym(raw: u32) -> bool {
    matches!(raw, keysyms::KEY_XF86PowerOff | keysyms::KEY_XF86PowerDown)
}

/// Hardware media/search/power/display/VT keys that bypass user keybinding overrides.
fn match_hardware_or_vt(mods: ModifiersState, sym: Keysym) -> KeyAction {
    let mod_raw = sym.raw();

    if mods.ctrl && mods.alt && !mods.logo && !mods.shift {
        if (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&mod_raw) {
            let vt = (mod_raw - keysyms::KEY_XF86Switch_VT_1 + 1) as i32;
            return KeyAction::VtSwitch(vt);
        }
        if (keysyms::KEY_F1..=keysyms::KEY_F12).contains(&mod_raw) {
            let vt = (mod_raw - keysyms::KEY_F1 + 1) as i32;
            return KeyAction::VtSwitch(vt);
        }
    }

    match mod_raw {
        keysyms::KEY_XF86Search => KeyAction::LaunchSpotlight,
        keysyms::KEY_XF86Calculator => KeyAction::LaunchCommand("ringo-calculator".to_string()),
        raw if is_power_button_sym(raw) => KeyAction::PowerButton,
        keysyms::KEY_XF86Display => KeyAction::ToggleTilingWindowMode,
        0x1008_ffb3 /* XKB_KEY_XF86Keyboard */ => {
            KeyAction::LaunchCommand("fcitx5-remote -t".to_string())
        }
        keysyms::KEY_XF86AudioRaiseVolume => KeyAction::VolumeStep(if mods.alt { 1 } else { 5 }),
        keysyms::KEY_XF86AudioLowerVolume => KeyAction::VolumeStep(if mods.alt { -1 } else { -5 }),
        keysyms::KEY_XF86AudioMute => KeyAction::VolumeMute,
        keysyms::KEY_XF86AudioMicMute => KeyAction::MicMute,
        keysyms::KEY_XF86AudioPlay | keysyms::KEY_XF86AudioPause => {
            if mods.alt && mods.shift {
                KeyAction::MediaAction("previous")
            } else if mods.alt {
                KeyAction::MediaAction("next")
            } else {
                KeyAction::MediaAction("play-pause")
            }
        }
        keysyms::KEY_XF86AudioNext => KeyAction::MediaAction("next"),
        keysyms::KEY_XF86AudioPrev => KeyAction::MediaAction("previous"),
        keysyms::KEY_XF86MonBrightnessUp => KeyAction::BrightnessStep(if mods.shift {
            100
        } else if mods.alt {
            1
        } else {
            5
        }),
        keysyms::KEY_XF86MonBrightnessDown => KeyAction::BrightnessStep(if mods.shift {
            -99
        } else if mods.alt {
            -1
        } else {
            -5
        }),
        _ => KeyAction::None,
    }
}

fn default_runtime() -> &'static KeybindingsRuntime {
    static DEFAULT: OnceLock<KeybindingsRuntime> = OnceLock::new();
    DEFAULT.get_or_init(|| KeybindingsRuntime::from_config(KeybindingsConfig::default()))
}

/// Pure keybinding matcher against default Omarchy 4.0 bindings (unit-test friendly).
pub fn match_keybinding(mods: ModifiersState, sym: Keysym) -> KeyAction {
    default_runtime().match_key(mods, sym, None)
}

/// Pure default matcher preferring `raw_sym` for JIS/US Shift-symbol parity.
pub fn match_keybinding_with_raw(
    mods: ModifiersState,
    sym: Keysym,
    raw_sym: Option<Keysym>,
) -> KeyAction {
    default_runtime().match_key(mods, sym, raw_sym)
}

/// Live-reloading trackpad & mouse gesture matcher backed by `~/.config/ringo/gestures.json`.
pub struct GesturesRuntime {
    config: GesturesConfig,
    path: Option<PathBuf>,
    last_mtime: Option<SystemTime>,
    last_check: Instant,
}

impl GesturesRuntime {
    pub fn from_config(config: GesturesConfig) -> Self {
        Self {
            config,
            path: None,
            last_mtime: None,
            last_check: Instant::now(),
        }
    }

    pub fn load() -> Self {
        let path = gestures_config_path();
        let last_mtime = path.as_ref().and_then(file_mtime);
        let config = path
            .as_deref()
            .map(GesturesConfig::load_from)
            .unwrap_or_default();
        Self {
            config,
            path,
            last_mtime,
            last_check: Instant::now(),
        }
    }

    pub fn reload_if_changed(&mut self) -> bool {
        let Some(path) = self.path.clone() else {
            return false;
        };
        let now = Instant::now();
        if now.saturating_duration_since(self.last_check) < Duration::from_millis(250) {
            return false;
        }
        self.last_check = now;
        let cur_mtime = file_mtime(&path);
        if cur_mtime == self.last_mtime {
            return false;
        }
        self.last_mtime = cur_mtime;
        self.config = GesturesConfig::load_from(&path);
        true
    }

    pub fn config(&self) -> &GesturesConfig {
        &self.config
    }

    #[cfg(test)]
    pub(crate) fn set_config_for_test(&mut self, config: GesturesConfig) {
        self.config = config;
    }
}

pub struct ActiveMouseGesture {
    pub button: u32,
    pub press_time: u32,
    pub recognizer: StrokeRecognizer,
    pub wheel_triggered: bool,
}

const XKB_KEY_TAB: u32 = 23;
const XKB_KEY_W: u32 = 25;
const XKB_KEY_R: u32 = 27;
const XKB_KEY_T: u32 = 28;
const XKB_KEY_CTRL_L: u32 = 37;
const XKB_KEY_SHIFT_L: u32 = 50;
const XKB_KEY_Z: u32 = 52;
const XKB_KEY_C: u32 = 54;
const XKB_KEY_V: u32 = 55;
const XKB_KEY_ALT_L: u32 = 64;
const XKB_KEY_KP_MINUS: u32 = 82;
const XKB_KEY_KP_PLUS: u32 = 86;
const XKB_KEY_0: u32 = 19;
const XKB_KEY_LEFT: u32 = 113;
const XKB_KEY_RIGHT: u32 = 114;

fn send_synthetic_key_chord(state: &mut RingoState, mod_xkb_codes: &[u32], key_xkb_code: u32) {
    if state.overlays.locked {
        return;
    }
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    if keyboard.current_focus().is_none() {
        return;
    }
    let pressed = keyboard.pressed_keys();
    let cur_mods = keyboard.modifier_state();
    let mut pressed_mods: Vec<u32> = Vec::with_capacity(mod_xkb_codes.len());
    let time = state.start_time.elapsed().as_millis() as u32;
    for &mc in mod_xkb_codes {
        let already_active = match mc {
            XKB_KEY_CTRL_L => cur_mods.ctrl,
            XKB_KEY_SHIFT_L => cur_mods.shift,
            XKB_KEY_ALT_L => cur_mods.alt,
            _ => false,
        };
        let kc = smithay::backend::input::Keycode::new(mc);
        if !already_active && !pressed.contains(&kc) {
            keyboard.input::<(), _>(
                state,
                kc,
                KeyState::Pressed,
                SERIAL_COUNTER.next_serial(),
                time,
                |_, _, _| FilterResult::Forward,
            );
            pressed_mods.push(mc);
        }
    }
    let main_kc = smithay::backend::input::Keycode::new(key_xkb_code);
    keyboard.input::<(), _>(
        state,
        main_kc,
        KeyState::Pressed,
        SERIAL_COUNTER.next_serial(),
        time,
        |_, _, _| FilterResult::Forward,
    );
    keyboard.input::<(), _>(
        state,
        main_kc,
        KeyState::Released,
        SERIAL_COUNTER.next_serial(),
        time,
        |_, _, _| FilterResult::Forward,
    );
    for &mc in pressed_mods.iter().rev() {
        keyboard.input::<(), _>(
            state,
            smithay::backend::input::Keycode::new(mc),
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }
}

fn focus_cycle_window(state: &mut RingoState, delta: i32) {
    let mut ids: Vec<u64> = state
        .windows
        .iter()
        .filter(|w| {
            let app_id = w.app_id();
            if w.is_hidden_helper()
                || crate::wm::is_desktop_icons_window(&app_id)
                || crate::wm::is_spotlight_window(&app_id)
            {
                return false;
            }
            w.meta
                .lock()
                .ok()
                .is_some_and(|m| !m.minimized && (state.is_workspace_visible(m.workspace) || m.sticky))
        })
        .map(|w| w.id)
        .collect();
    if ids.is_empty() {
        return;
    }
    ids.sort_unstable();
    let cur_idx = state
        .focused_window_id
        .and_then(|fid| ids.iter().position(|&id| id == fid));
    let next_idx = match cur_idx {
        Some(i) => (i as isize + delta as isize).rem_euclid(ids.len() as isize) as usize,
        None => 0,
    };
    if let Some(&target_id) = ids.get(next_idx) {
        state.focus_window(target_id);
    }
}

pub(crate) fn is_supported_gesture_action_id(id: &str) -> bool {
    matches!(
        id,
        "none"
            | "overview"
            | "ws_next"
            | "ws_prev"
            | "ws_row_up"
            | "ws_row_down"
            | "ws_former"
            | "show_desktop"
            | "launch_spotlight"
            | "toggle_app_grid"
            | "close_window"
            | "minimize_window"
            | "toggle_maximize"
            | "toggle_fullscreen"
            | "tile_left_half"
            | "tile_right_half"
            | "tile_top_half"
            | "tile_bottom_half"
            | "toggle_floating"
            | "focus_next_window"
            | "focus_prev_window"
            | "move_ws_next"
            | "move_ws_prev"
            | "browser_back"
            | "browser_forward"
            | "browser_reload"
            | "tab_new"
            | "tab_close"
            | "tab_reopen"
            | "tab_next"
            | "tab_prev"
            | "zoom_in"
            | "zoom_out"
            | "zoom_reset"
            | "edit_copy"
            | "edit_paste"
            | "edit_undo"
            | "volume_up"
            | "volume_down"
            | "volume_mute"
            | "media_play_pause"
            | "media_next"
            | "media_prev"
            | "toggle_control_center"
            | "toggle_notification_center"
            | "show_clipboard"
            | "screenshot_full"
            | "screenshot_ocr"
            | "lock_screen"
            | "custom"
    )
}

pub(crate) fn execute_gesture_action(
    state: &mut RingoState,
    binding: &GestureBinding,
    osd_title: &str,
    show_osd: bool,
    icon_name: &str,
) -> bool {
    let canon = binding.canonicalized();
    if canon.is_none() {
        return false;
    }
    match canon.action.as_str() {
        "overview" => execute_key_action(state, KeyAction::ToggleOverview),
        "ws_next" => execute_key_action(state, KeyAction::StepWorkspace(1)),
        "ws_prev" => execute_key_action(state, KeyAction::StepWorkspace(-1)),
        "ws_row_up" => execute_key_action(state, KeyAction::StepWorkspaceRow(-1)),
        "ws_row_down" => execute_key_action(state, KeyAction::StepWorkspaceRow(1)),
        "ws_former" => execute_key_action(state, KeyAction::SwitchFormerWorkspace),
        "show_desktop" => execute_key_action(state, KeyAction::ToggleShowDesktop),
        "launch_spotlight" => execute_key_action(state, KeyAction::LaunchSpotlight),
        "toggle_app_grid" => execute_key_action(state, KeyAction::ToggleAppGrid),
        "close_window" => execute_key_action(state, KeyAction::CloseFocused),
        "minimize_window" => execute_key_action(state, KeyAction::MinimizeFocused),
        "toggle_maximize" => {
            if let Some(id) = state.focused_window_id {
                let is_max = state
                    .windows
                    .iter()
                    .find(|w| w.id == id)
                    .and_then(|w| w.meta.lock().ok().map(|m| m.tiled == TiledState::Maximized))
                    .unwrap_or(false);
                let next = if is_max {
                    TiledState::None
                } else {
                    TiledState::Maximized
                };
                state.apply_tile_state(id, next);
            }
        }
        "toggle_fullscreen" => execute_key_action(state, KeyAction::ToggleFullscreenSpace),
        "tile_left_half" => execute_key_action(state, KeyAction::TileAction(TileAction::LeftHalf)),
        "tile_right_half" => execute_key_action(state, KeyAction::TileAction(TileAction::RightHalf)),
        "tile_top_half" => execute_key_action(state, KeyAction::TileAction(TileAction::TopHalf)),
        "tile_bottom_half" => {
            execute_key_action(state, KeyAction::TileAction(TileAction::BottomHalf))
        }
        "toggle_floating" => execute_key_action(state, KeyAction::ToggleFloatingTiling),
        "focus_next_window" => focus_cycle_window(state, 1),
        "focus_prev_window" => focus_cycle_window(state, -1),
        "move_ws_next" => execute_key_action(state, KeyAction::MoveFocusedToWorkspaceDelta(1)),
        "move_ws_prev" => execute_key_action(state, KeyAction::MoveFocusedToWorkspaceDelta(-1)),
        "browser_back" => send_synthetic_key_chord(state, &[XKB_KEY_ALT_L], XKB_KEY_LEFT),
        "browser_forward" => send_synthetic_key_chord(state, &[XKB_KEY_ALT_L], XKB_KEY_RIGHT),
        "browser_reload" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_R),
        "tab_new" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_T),
        "tab_close" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_W),
        "tab_reopen" => {
            send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L, XKB_KEY_SHIFT_L], XKB_KEY_T)
        }
        "tab_next" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_TAB),
        "tab_prev" => {
            send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L, XKB_KEY_SHIFT_L], XKB_KEY_TAB)
        }
        "zoom_in" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_KP_PLUS),
        "zoom_out" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_KP_MINUS),
        "zoom_reset" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_0),
        "edit_copy" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_C),
        "edit_paste" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_V),
        "edit_undo" => send_synthetic_key_chord(state, &[XKB_KEY_CTRL_L], XKB_KEY_Z),
        "volume_up" => execute_key_action(state, KeyAction::VolumeStep(5)),
        "volume_down" => execute_key_action(state, KeyAction::VolumeStep(-5)),
        "volume_mute" => execute_key_action(state, KeyAction::VolumeMute),
        "media_play_pause" => execute_key_action(state, KeyAction::MediaAction("play-pause")),
        "media_next" => execute_key_action(state, KeyAction::MediaAction("next")),
        "media_prev" => execute_key_action(state, KeyAction::MediaAction("previous")),
        "toggle_control_center" => execute_key_action(state, KeyAction::ToggleControlCenter),
        "toggle_notification_center" => {
            execute_key_action(state, KeyAction::ToggleNotificationCenter)
        }
        "show_clipboard" => execute_key_action(state, KeyAction::ShowClipboardManager),
        "screenshot_full" => {
            execute_key_action(state, KeyAction::Screenshot(ScreenshotMode::Full))
        }
        "screenshot_ocr" => {
            execute_key_action(state, KeyAction::Screenshot(ScreenshotMode::CircleToSearch))
        }
        "lock_screen" => execute_key_action(state, KeyAction::LockScreen),
        "custom" => {
            if let Some(cmd) = canon.command.as_deref() {
                execute_key_action(state, KeyAction::LaunchCommand(cmd.to_string()));
            } else {
                return false;
            }
        }
        _ => return false,
    }

    if show_osd
        && !matches!(
            canon.action.as_str(),
            "volume_up" | "volume_down" | "volume_mute" | "lock_screen"
        )
    {
        let label = if osd_title.is_empty() {
            canon.display_label()
        } else {
            format!("{osd_title} · {}", canon.display_label())
        };
        state.emit_event(CompositorEvent::Osd(OsdEvent {
            kind: OsdKind::Custom,
            level: None,
            max_level: None,
            muted: false,
            icon_name: Some(icon_name.to_string()),
            label: Some(label),
        }));
    }
    true
}

pub(crate) fn process_gesture_swipe_begin(state: &mut RingoState, fingers: u32, time: u32) {
    state.reload_gestures_if_changed();
    state.swipe_fingers = fingers;
    state.swipe_accum = (0.0, 0.0);
    let capture = {
        let tp = &state.gestures.config().trackpad;
        tp.enabled
            && !state.overlays.locked
            && !input_shortcuts_inhibited(state)
            && tp.has_swipe_binding(fingers)
    };
    state.swipe_consumed = capture;
    if !capture && !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_swipe_begin(
                state,
                &GestureSwipeBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            );
        }
    }
}

pub(crate) fn process_gesture_swipe_update(
    state: &mut RingoState,
    delta: Point<f64, Logical>,
    time: u32,
) {
    if state.swipe_consumed {
        state.swipe_accum.0 += delta.x;
        state.swipe_accum.1 += delta.y;
    } else if !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_swipe_update(
                state,
                &PointerGestureSwipeUpdateEvent { time, delta },
            );
        }
    }
}

pub(crate) fn process_gesture_swipe_end(state: &mut RingoState, cancelled: bool, time: u32) {
    let fingers = state.swipe_fingers;
    let accum = state.swipe_accum;
    let consumed = state.swipe_consumed;
    state.swipe_fingers = 0;
    state.swipe_accum = (0.0, 0.0);
    state.swipe_consumed = false;

    if consumed {
        if !cancelled && !state.overlays.locked && !input_shortcuts_inhibited(state) {
            let tp = state.gestures.config().trackpad.clone();
            let threshold = tp.clamped_swipe_threshold();
            let (dx, dy) = accum;
            let slot_opt = if dx.abs() >= dy.abs() && dx.abs() >= threshold {
                let mut is_left = dx < 0.0;
                if tp.invert_horizontal {
                    is_left = !is_left;
                }
                match (fingers, is_left) {
                    (3, true) => Some("swipe_3_left"),
                    (3, false) => Some("swipe_3_right"),
                    (4, true) => Some("swipe_4_left"),
                    (4, false) => Some("swipe_4_right"),
                    _ => None,
                }
            } else if dy.abs() > dx.abs() && dy.abs() >= threshold {
                let is_up = dy < 0.0;
                match (fingers, is_up) {
                    (3, true) => Some("swipe_3_up"),
                    (3, false) => Some("swipe_3_down"),
                    (4, true) => Some("swipe_4_up"),
                    (4, false) => Some("swipe_4_down"),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(slot_id) = slot_opt {
                let binding = tp.effective_binding(slot_id);
                execute_gesture_action(
                    state,
                    &binding,
                    &format!("{fingers}本指スワイプ"),
                    tp.show_osd,
                    "input-touchpad-symbolic",
                );
            }
        }
    } else if !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_swipe_end(
                state,
                &GestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            );
        }
    }
}

pub(crate) fn process_gesture_pinch_begin(state: &mut RingoState, fingers: u32, time: u32) {
    state.reload_gestures_if_changed();
    state.pinch_fingers = fingers;
    state.pinch_scale = 1.0;
    // Always preserve 2-finger pinch-to-zoom for applications (browsers, image/PDF viewers).
    let capture = {
        let tp = &state.gestures.config().trackpad;
        fingers >= 3
            && tp.enabled
            && !state.overlays.locked
            && !input_shortcuts_inhibited(state)
            && tp.has_pinch_binding(fingers)
    };
    state.pinch_consumed = capture;
    if !capture && !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_pinch_begin(
                state,
                &GesturePinchBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            );
        }
    }
}

pub(crate) fn process_gesture_pinch_update(
    state: &mut RingoState,
    delta: Point<f64, Logical>,
    scale: f64,
    rotation: f64,
    time: u32,
) {
    if state.pinch_consumed {
        state.pinch_scale = scale;
    } else if !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_pinch_update(
                state,
                &PointerGesturePinchUpdateEvent {
                    time,
                    delta,
                    scale,
                    rotation,
                },
            );
        }
    }
}

pub(crate) fn process_gesture_pinch_end(state: &mut RingoState, cancelled: bool, time: u32) {
    let fingers = state.pinch_fingers;
    let scale = state.pinch_scale;
    let consumed = state.pinch_consumed;
    state.pinch_fingers = 0;
    state.pinch_scale = 1.0;
    state.pinch_consumed = false;

    if consumed {
        if !cancelled && !state.overlays.locked && !input_shortcuts_inhibited(state) {
            let tp = state.gestures.config().trackpad.clone();
            let thresh = tp.clamped_pinch_threshold();
            let slot_opt = match fingers {
                3 if scale <= 1.0 - thresh => Some("pinch_3_in"),
                3 if scale >= 1.0 + thresh => Some("pinch_3_out"),
                4 if scale <= 1.0 - thresh => Some("pinch_4_in"),
                4 if scale >= 1.0 + thresh => Some("pinch_4_out"),
                _ => None,
            };
            if let Some(slot_id) = slot_opt {
                let binding = tp.effective_binding(slot_id);
                execute_gesture_action(
                    state,
                    &binding,
                    &format!("{fingers}本指ピンチ"),
                    tp.show_osd,
                    "input-touchpad-symbolic",
                );
            }
        }
    } else if !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_pinch_end(
                state,
                &GesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            );
        }
    }
}

pub(crate) fn process_gesture_hold_begin(state: &mut RingoState, fingers: u32, time: u32) {
    state.reload_gestures_if_changed();
    state.hold_fingers = fingers;
    state.hold_started_at = Some(Instant::now());
    let capture = {
        let tp = &state.gestures.config().trackpad;
        fingers >= 3
            && tp.enabled
            && !state.overlays.locked
            && !input_shortcuts_inhibited(state)
            && tp.has_hold_binding(fingers)
    };
    state.hold_consumed = capture;
    if !capture && !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_hold_begin(
                state,
                &GestureHoldBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            );
        }
    }
}

pub(crate) fn process_gesture_hold_end(state: &mut RingoState, cancelled: bool, time: u32) {
    let elapsed = state
        .hold_started_at
        .map(|t| t.elapsed())
        .unwrap_or_default();
    process_gesture_hold_end_with_elapsed(state, cancelled, time, elapsed);
}

pub(crate) fn process_gesture_hold_end_with_elapsed(
    state: &mut RingoState,
    cancelled: bool,
    time: u32,
    elapsed: Duration,
) {
    let fingers = state.hold_fingers;
    let consumed = state.hold_consumed;
    state.hold_fingers = 0;
    state.hold_started_at = None;
    state.hold_consumed = false;

    if consumed {
        if !cancelled
            && elapsed >= Duration::from_millis(220)
            && !state.overlays.locked
            && !input_shortcuts_inhibited(state)
        {
            let tp = state.gestures.config().trackpad.clone();
            let slot_opt = match fingers {
                3 => Some("hold_3"),
                4 => Some("hold_4"),
                _ => None,
            };
            if let Some(slot_id) = slot_opt {
                let binding = tp.effective_binding(slot_id);
                execute_gesture_action(
                    state,
                    &binding,
                    &format!("{fingers}本指ホールド"),
                    tp.show_osd,
                    "input-touchpad-symbolic",
                );
            }
        }
    } else if !state.overlays.locked {
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.gesture_hold_end(
                state,
                &GestureHoldEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            );
        }
    }
}

fn update_mouse_gesture_trail_overlay(state: &mut RingoState) {
    let show_trail = state.gestures.config().mouse.show_trail;
    let active_data = state.mouse_gesture.as_ref().and_then(|mg| {
        if !show_trail || mg.wheel_triggered || !mg.recognizer.is_active() {
            return None;
        }
        Some((
            mg.recognizer.points().to_vec(),
            mg.recognizer.pattern(),
            mg.recognizer.arrows(),
        ))
    });
    let Some((points, pattern, stroke_arrows)) = active_data else {
        if state.overlays.mouse_gesture.take().is_some() {
            state.overlays.bump();
            state.overlays.clear_cache_if_idle();
            state.needs_redraw = true;
        }
        return;
    };

    let monitor_name = state
        .active_output()
        .or_else(|| state.outputs.first().cloned())
        .map(|o| o.name())
        .unwrap_or_default();
    let matched_binding = state.gestures.config().mouse.match_stroke(&pattern);
    let action_label = matched_binding
        .as_ref()
        .map(|b| b.display_label())
        .unwrap_or_else(|| {
            if pattern.is_empty() {
                String::new()
            } else {
                "未割り当て".to_string()
            }
        });
    state.overlays.mouse_gesture = Some(MouseGestureOverlay {
        monitor_name,
        points,
        stroke_arrows,
        action_label,
        matched: matched_binding.is_some(),
    });
    state.overlays.bump();
    state.needs_redraw = true;
}

fn handle_mouse_gesture_motion(state: &mut RingoState) {
    let pos = (state.pointer_location.x, state.pointer_location.y);
    if let Some(mg) = state.mouse_gesture.as_mut() {
        mg.recognizer.update(pos);
    }
    update_mouse_gesture_trail_overlay(state);
    if let Some(out) = state.active_output() {
        state.mark_output_dirty(&out.name());
    }
    state.needs_redraw = true;
}

pub fn process_input_event<B: InputBackend>(state: &mut RingoState, event: InputEvent<B>) {
    state.notify_user_activity();
    match event {
        InputEvent::Keyboard { event } => handle_keyboard::<B>(state, event),
        InputEvent::PointerMotion { event } => handle_pointer_motion::<B>(state, event),
        InputEvent::PointerMotionAbsolute { event } => handle_pointer_abs::<B>(state, event),
        InputEvent::PointerButton { event } => handle_pointer_button::<B>(state, event),
        InputEvent::PointerAxis { event } => handle_pointer_axis::<B>(state, event),
        InputEvent::GestureSwipeBegin { event } => {
            process_gesture_swipe_begin(state, event.fingers(), event.time_msec());
        }
        InputEvent::GestureSwipeUpdate { event } => {
            process_gesture_swipe_update(state, event.delta(), event.time_msec());
        }
        InputEvent::GestureSwipeEnd { event } => {
            process_gesture_swipe_end(state, event.cancelled(), event.time_msec());
        }
        InputEvent::GesturePinchBegin { event } => {
            process_gesture_pinch_begin(state, event.fingers(), event.time_msec());
        }
        InputEvent::GesturePinchUpdate { event } => {
            process_gesture_pinch_update(
                state,
                event.delta(),
                event.scale(),
                event.rotation(),
                event.time_msec(),
            );
        }
        InputEvent::GesturePinchEnd { event } => {
            process_gesture_pinch_end(state, event.cancelled(), event.time_msec());
        }
        InputEvent::GestureHoldBegin { event } => {
            process_gesture_hold_begin(state, event.fingers(), event.time_msec());
        }
        InputEvent::GestureHoldEnd { event } => {
            process_gesture_hold_end(state, event.cancelled(), event.time_msec());
        }
        _ => {}
    }
}

enum ModalKeyOutcome {
    ConfirmPopup { shift: bool, alt: bool },
    ConfirmSnapLayout,
    Dismiss,
    PowerButton,
    Consumed,
}

fn handle_keyboard<B: InputBackend>(state: &mut RingoState, event: B::KeyboardKeyEvent) {
    process_keyboard_key(state, event.key_code(), event.state(), event.time_msec());
}

pub(crate) fn process_keyboard_key(
    state: &mut RingoState,
    keycode: smithay::backend::input::Keycode,
    key_state: KeyState,
    time: u32,
) {
    let serial = SERIAL_COUNTER.next_serial();
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };

    // Route all keys to compositor lock screen while locked (except hardware power button).
    if state.overlays.locked {
        let action = keyboard.input::<KeyAction, _>(
            state,
            keycode,
            key_state,
            serial,
            time,
            |st, _mods, handle| {
                let sym = handle.modified_sym();
                if is_power_button_sym(sym.raw()) {
                    return FilterResult::Intercept(if key_state == KeyState::Pressed {
                        KeyAction::PowerButton
                    } else {
                        KeyAction::None
                    });
                }
                if key_state == KeyState::Pressed {
                    match sym.raw() {
                        keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                            st.overlays.submit_lock_password();
                            st.needs_redraw = true;
                        }
                        keysyms::KEY_BackSpace => {
                            st.overlays.lock_password.pop();
                            st.overlays.bump();
                            st.needs_redraw = true;
                        }
                        keysyms::KEY_Escape => {
                            st.overlays.lock_password.clear();
                            st.overlays.bump();
                            st.needs_redraw = true;
                        }
                        _ => {
                            let ch = sym.key_char();
                            if let Some(c) = ch {
                                if !c.is_control() {
                                    st.overlays.lock_password.push(c);
                                    st.overlays.bump();
                                    st.needs_redraw = true;
                                }
                            }
                        }
                    }
                }
                FilterResult::Intercept(KeyAction::None)
            },
        );
        if let Some(act) = action {
            if act != KeyAction::None {
                execute_key_action(state, act);
            }
        }
        return;
    }

    // Route keyboard input to active Snap Assist (Tiling Popup) or Snap Layouts Modal (`Super+Z`).
    if state.tiling.popup.is_some() || state.tiling.snap_layouts_modal.is_some() {
        let outcome = keyboard.input::<ModalKeyOutcome, _>(
            state,
            keycode,
            key_state,
            serial,
            time,
            |st, mods, handle| {
                let sym = handle.modified_sym();
                let raw = sym.raw();

                if is_power_button_sym(raw) {
                    return FilterResult::Intercept(if key_state == KeyState::Pressed {
                        ModalKeyOutcome::PowerButton
                    } else {
                        ModalKeyOutcome::Consumed
                    });
                }

                if st.tiling.popup.is_some() {
                    let mut changed = false;
                    let mut early: Option<ModalKeyOutcome> = None;
                    if let Some(popup) = &mut st.tiling.popup {
                        let prev_mod = (popup.shift_held, popup.alt_held);
                        popup.shift_held = mods.shift;
                        popup.alt_held = mods.alt;
                        if prev_mod != (popup.shift_held, popup.alt_held) {
                            changed = true;
                        }
                        if key_state == KeyState::Pressed {
                            let count = popup.candidates.len();
                            let geom = compute_tiling_popup_geometry(popup.free_rect, count);
                            let cols = geom.cols.max(1);
                            match raw {
                                keysyms::KEY_Escape => early = Some(ModalKeyOutcome::Dismiss),
                                keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                                    early = Some(ModalKeyOutcome::ConfirmPopup {
                                        shift: mods.shift,
                                        alt: mods.alt,
                                    });
                                }
                                keysyms::KEY_Left | keysyms::KEY_a | keysyms::KEY_A | keysyms::KEY_h | keysyms::KEY_H => {
                                    if count > 0 {
                                        popup.selected_index = (popup.selected_index + count - 1) % count;
                                        changed = true;
                                    }
                                }
                                keysyms::KEY_Right | keysyms::KEY_d | keysyms::KEY_D | keysyms::KEY_l | keysyms::KEY_L => {
                                    if count > 0 {
                                        popup.selected_index = (popup.selected_index + 1) % count;
                                        changed = true;
                                    }
                                }
                                keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => {
                                    if count > 0 {
                                        if mods.shift || raw == keysyms::KEY_ISO_Left_Tab {
                                            popup.selected_index = (popup.selected_index + count - 1) % count;
                                        } else {
                                            popup.selected_index = (popup.selected_index + 1) % count;
                                        }
                                        changed = true;
                                    }
                                }
                                keysyms::KEY_Up | keysyms::KEY_w | keysyms::KEY_W | keysyms::KEY_k | keysyms::KEY_K => {
                                    if count > cols {
                                        popup.selected_index = if popup.selected_index >= cols {
                                            popup.selected_index - cols
                                        } else {
                                            let col = popup.selected_index % cols;
                                            let last_row = (count - 1) / cols;
                                            (last_row * cols + col).min(count - 1)
                                        };
                                        changed = true;
                                    }
                                }
                                keysyms::KEY_Down | keysyms::KEY_s | keysyms::KEY_S | keysyms::KEY_j | keysyms::KEY_J => {
                                    if count > cols {
                                        popup.selected_index = if popup.selected_index + cols < count {
                                            popup.selected_index + cols
                                        } else {
                                            popup.selected_index % cols
                                        };
                                        changed = true;
                                    }
                                }
                                keysyms::KEY_1..=keysyms::KEY_9 => {
                                    let idx = (raw - keysyms::KEY_1) as usize;
                                    if idx < count {
                                        popup.selected_index = idx;
                                        early = Some(ModalKeyOutcome::ConfirmPopup {
                                            shift: mods.shift,
                                            alt: mods.alt,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    if changed {
                        st.sync_tiling_overlays();
                        st.needs_redraw = true;
                    }
                    return FilterResult::Intercept(early.unwrap_or(ModalKeyOutcome::Consumed));
                }

                if st.tiling.snap_layouts_modal.is_some() {
                    if key_state != KeyState::Pressed {
                        return FilterResult::Intercept(ModalKeyOutcome::Consumed);
                    }
                    let mut changed = false;
                    let mut early: Option<ModalKeyOutcome> = None;
                    if let Some(modal) = &mut st.tiling.snap_layouts_modal {
                        match raw {
                            keysyms::KEY_Escape => early = Some(ModalKeyOutcome::Dismiss),
                            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                                early = Some(ModalKeyOutcome::ConfirmSnapLayout);
                            }
                            keysyms::KEY_Left | keysyms::KEY_a | keysyms::KEY_h => {
                                modal.step_zone(-1);
                                changed = true;
                            }
                            keysyms::KEY_Right | keysyms::KEY_d | keysyms::KEY_l => {
                                modal.step_zone(1);
                                changed = true;
                            }
                            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => {
                                let d = if mods.shift || raw == keysyms::KEY_ISO_Left_Tab { -1 } else { 1 };
                                modal.step_zone(d);
                                changed = true;
                            }
                            keysyms::KEY_Up | keysyms::KEY_w | keysyms::KEY_k => {
                                modal.step_layout(-3);
                                changed = true;
                            }
                            keysyms::KEY_Down | keysyms::KEY_s | keysyms::KEY_j => {
                                modal.step_layout(3);
                                changed = true;
                            }
                            keysyms::KEY_1..=keysyms::KEY_6 => {
                                let li = (raw - keysyms::KEY_1) as usize;
                                if li < SNAP_LAYOUTS.len() {
                                    modal.selected_layout = li;
                                    modal.selected_zone = 0;
                                    changed = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    if changed {
                        st.sync_tiling_overlays();
                        st.needs_redraw = true;
                    }
                    return FilterResult::Intercept(early.unwrap_or(ModalKeyOutcome::Consumed));
                }

                FilterResult::Forward
            },
        );

        match outcome {
            Some(ModalKeyOutcome::ConfirmPopup { shift, alt }) => {
                state.confirm_tiling_popup(None, shift, alt);
            }
            Some(ModalKeyOutcome::ConfirmSnapLayout) => {
                state.confirm_snap_layouts_modal();
            }
            Some(ModalKeyOutcome::Dismiss) => {
                state.dismiss_tiling_modals();
            }
            Some(ModalKeyOutcome::PowerButton) => {
                execute_key_action(state, KeyAction::PowerButton);
            }
            _ => {}
        }
        return;
    }

    let focused_surface = keyboard
        .current_focus()
        .and_then(|f| f.wl_surface_owned());
    let shortcuts_inhibited = focused_surface
        .as_ref()
        .is_some_and(|s| state.shortcut_inhibitors.contains(s));

    let action = keyboard.input::<KeyAction, _>(
        state,
        keycode,
        key_state,
        serial,
        time,
        |st, mods, handle| {
            let sym = handle.modified_sym();
            let raw = sym.raw();
            let is_super = raw == keysyms::KEY_Super_L || raw == keysyms::KEY_Super_R;

            if key_state == KeyState::Pressed {
                if is_super {
                    st.super_pressed_alone = true;
                } else {
                    st.super_pressed_alone = false;
                }

                // Close active mouse gesture, overlays, or open xdg_popups on Escape.
                if raw == keysyms::KEY_Escape {
                    if st.mouse_gesture.is_some() {
                        st.cancel_mouse_gesture();
                        return FilterResult::Intercept(KeyAction::None);
                    }
                    if st.overlays.overview_drag.as_ref().is_some_and(|d| d.dragging) {
                        st.overlays.clear_overview_drag();
                        st.cursor_status = CursorImageStatus::default_named();
                        st.needs_redraw = true;
                        return FilterResult::Intercept(KeyAction::None);
                    }
                    if st.overlays.overview_active || st.overlays.app_grid_active || st.overlays.switcher_active {
                        st.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);
                        st.overlays.app_grid_active = false;
                        st.overlays.switcher_active = false;
                        st.overlays.bump();
                        st.overlays.clear_cache_if_idle();
                        st.cursor_status = CursorImageStatus::default_named();
                        st.animations
                            .set_overview_state(ringo_ipc::OverviewMode::Closed);
                        st.animations.set_overlay_target(st.overlays.any_active());
                        st.snapshot_dirty = true;
                        st.needs_redraw = true;
                        return FilterResult::Intercept(KeyAction::None);
                    }
                    if st.dismiss_open_popups(None) {
                        return FilterResult::Intercept(KeyAction::None);
                    }
                }

                if st.overlays.overview_active
                    && !shortcuts_inhibited
                    && !mods.ctrl
                    && !mods.alt
                    && !mods.logo
                    && !mods.shift
                {
                    match raw {
                        keysyms::KEY_Left => return FilterResult::Intercept(KeyAction::StepWorkspace(-1)),
                        keysyms::KEY_Right => return FilterResult::Intercept(KeyAction::StepWorkspace(1)),
                        keysyms::KEY_Up => return FilterResult::Intercept(KeyAction::StepWorkspaceRow(-1)),
                        keysyms::KEY_Down => return FilterResult::Intercept(KeyAction::StepWorkspaceRow(1)),
                        keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                            st.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);
                            st.overlays.clear_cache_if_idle();
                            st.cursor_status = CursorImageStatus::default_named();
                            st.animations
                                .set_overview_state(ringo_ipc::OverviewMode::Closed);
                            st.animations.set_overlay_target(st.overlays.any_active());
                            st.snapshot_dirty = true;
                            st.needs_redraw = true;
                            return FilterResult::Intercept(KeyAction::None);
                        }
                        _ => {}
                    }
                }

                st.reload_keybindings_if_changed();
                let raw_sym = handle.raw_syms().first().copied();
                let mut matched = st.keybindings.match_key(*mods, sym, raw_sym);
                if matches!(matched, KeyAction::VtSwitch(_) | KeyAction::PowerButton) {
                    return FilterResult::Intercept(matched);
                }
                if !shortcuts_inhibited {
                    if matched == KeyAction::None {
                        if let Some(ta) = st.precompiled_tiling_keys.match_key(*mods, sym) {
                            matched = KeyAction::TileAction(ta);
                        }
                    }
                    if matched != KeyAction::None {
                        return FilterResult::Intercept(matched);
                    }
                }
            } else if key_state == KeyState::Released {
                if is_super && st.super_pressed_alone && !shortcuts_inhibited {
                    st.super_pressed_alone = false;
                    return FilterResult::Intercept(KeyAction::SuperTap);
                }
                if st.overlays.switcher_active && (is_super || raw == keysyms::KEY_Alt_L || raw == keysyms::KEY_Alt_R) {
                    st.overlays.switcher_active = false;
                    let idx = st.overlays.switcher_index;
                    st.overlays.clear_cache_if_idle();
                    st.animations.set_overlay_target(st.overlays.any_active());
                    st.needs_redraw = true;
                    let mru = st.mru_ordered_windows();
                    if let Some(w) = mru.get(idx % mru.len().max(1)).cloned() {
                        st.focus_window(w.id);
                    }
                    return FilterResult::Intercept(KeyAction::None);
                }
                if is_power_button_sym(raw) {
                    return FilterResult::Intercept(KeyAction::None);
                }
            }

            FilterResult::Forward
        },
    );

    // If a move drag is active, modifier changes (e.g. pressing/releasing Ctrl for Adaptive Tiling
    // or Super for multi-tile spanning) should immediately refresh the tile preview.
    if matches!(state.interactive_grab, Some(InteractiveGrab::Move { drag_untiled: true, .. })) {
        refresh_active_drag_preview(state);
    }

    if let Some(act) = action {
        execute_key_action(state, act);
    }
}

fn execute_key_action(state: &mut RingoState, action: KeyAction) {
    match action {
        KeyAction::None => {}
        KeyAction::VtSwitch(vt) => state.vt_switch_request = Some(vt),
        KeyAction::SuperTap => state.handle_super_tap_at(Instant::now()),
        KeyAction::ToggleOverview => state.apply_ipc_command(CompositorCommand::ToggleOverview),
        KeyAction::ToggleAppGrid => state.apply_ipc_command(CompositorCommand::ToggleAppGrid),
        KeyAction::LaunchSpotlight => {
            spawn_detached_scoped(
                "nix-spotlight",
                "nix-spotlight",
                &[("WAYLAND_DISPLAY", state.socket_name.as_str())],
            );
        }
        KeyAction::LaunchCommand(cmd) => {
            let hint = cmd.split_whitespace().next().unwrap_or("app");
            spawn_detached_scoped(hint, &cmd, &[("WAYLAND_DISPLAY", state.socket_name.as_str())]);
        }
        KeyAction::SwitcherStep(delta) => {
            deactivate_active_pointer_constraint(state);
            let mru = state.mru_ordered_windows();
            if !mru.is_empty() {
                if !state.overlays.switcher_active {
                    state.overlays.switcher_index = 0;
                }
                state.overlays.switcher_active = true;
                let len = mru.len() as isize;
                let next = (state.overlays.switcher_index as isize + delta as isize).rem_euclid(len) as usize;
                state.overlays.switcher_index = next;
                state.overlays.bump();
                state.animations.set_overlay_target(true);
                state.needs_redraw = true;
            }
        }
        KeyAction::FocusDirection(dir) => state.focus_window_in_direction(dir),
        KeyAction::FocusMonitorDelta(delta) => state.focus_monitor_delta(delta),
        KeyAction::MoveFocusedToMonitor(dir) => state.move_focused_to_monitor_direction(dir),
        KeyAction::Tile(tiled) => {
            let ta = TileAction::from_tiled_state(tiled);
            state.execute_tile_action(state.focused_window_id, ta);
        }
        KeyAction::TileAction(ta) => {
            state.execute_tile_action(state.focused_window_id, ta);
        }
        KeyAction::SwapOrSnap(dir) => state.swap_or_snap_in_direction(dir),
        KeyAction::ToggleFloatingTiling => state.toggle_floating_tiling(),
        KeyAction::ToggleWindowSplit => state.toggle_window_split(),
        KeyAction::ToggleTilingWindowMode => state.toggle_tiling_window_mode(),
        KeyAction::PopWindowOut => state.pop_window_out(),
        KeyAction::ToggleScratchpad => state.toggle_scratchpad(),
        KeyAction::MoveFocusedToScratchpad => state.move_focused_to_scratchpad(),
        KeyAction::ResizeFocused(dw, dh) => state.resize_focused_window(dw, dh),
        KeyAction::ToggleWindowGaps => state.toggle_window_gaps(),
        KeyAction::StepWorkspace(d) => state.apply_ipc_command(CompositorCommand::StepWorkspace(d)),
        KeyAction::StepWorkspaceRow(d) => {
            state.apply_ipc_command(CompositorCommand::StepWorkspaceRow(d))
        }
        KeyAction::SwitchFormerWorkspace => state.switch_former_workspace(),
        KeyAction::MoveFocusedToWorkspaceDelta(d) => {
            if let Some(id) = state.focused_window_id {
                let win_ws = state
                    .windows
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| w.workspace())
                    .unwrap_or_else(|| state.workspaces.active());
                let (row, col) = state
                    .workspaces
                    .coords_of(win_ws)
                    .unwrap_or_else(|| (state.workspaces.active_row(), state.workspaces.active_col()));
                let max_col = state.workspaces.row_len(row).saturating_sub(1);
                let target_col = if d > 0 {
                    col.saturating_add(d as usize).min(max_col)
                } else {
                    col.saturating_sub(d.unsigned_abs() as usize)
                };
                let target = state.workspaces.flat_index_clamped(row, target_col);
                state.apply_ipc_command(CompositorCommand::MoveWindowToWorkspace {
                    window_id: id,
                    workspace: target,
                });
                let vis = state.visible_monitor_count();
                if !state.is_workspace_visible(target) {
                    if let Some(desired_vp) = state.workspaces.viewport_for_workspace(target, vis) {
                        state.apply_ipc_command(CompositorCommand::SwitchWorkspace(desired_vp));
                    }
                }
            }
        }
        KeyAction::MoveFocusedToWorkspace { index, follow } => {
            if let Some(id) = state.focused_window_id {
                let win_ws = state
                    .windows
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| w.workspace())
                    .unwrap_or_else(|| state.workspaces.active());
                let row = state
                    .workspaces
                    .coords_of(win_ws)
                    .map(|(r, _)| r)
                    .unwrap_or_else(|| state.workspaces.active_row());
                let target = state.workspaces.flat_index_clamped(row, index);
                state.apply_ipc_command(CompositorCommand::MoveWindowToWorkspace {
                    window_id: id,
                    workspace: target,
                });
                if follow {
                    let vis = state.visible_monitor_count();
                    if let Some(desired_vp) = state.workspaces.viewport_for_workspace(target, vis) {
                        state.apply_ipc_command(CompositorCommand::SwitchWorkspace(desired_vp));
                    }
                }
            }
        }
        KeyAction::SwitchWorkspace(idx) => {
            let target = state
                .workspaces
                .flat_index_clamped(state.workspaces.active_row(), idx);
            state.apply_ipc_command(CompositorCommand::SwitchWorkspace(target));
        }
        KeyAction::ToggleFullscreenSpace => {
            if let Some(id) = state.focused_window_id {
                state.toggle_fullscreen_space(id);
            }
        }
        KeyAction::ToggleShowDesktop => {
            state.toggle_show_desktop();
        }
        KeyAction::ShowForceQuit => {
            state.emit_event(CompositorEvent::ShowForceQuit);
        }
        KeyAction::ShowSystemMenu => {
            state.emit_event(CompositorEvent::ShowSystemMenu);
        }
        KeyAction::PowerButton => {
            let action = ringo_ipc::read_power_button_action()
                .unwrap_or(state.settings.power_button_action);
            state.settings.power_button_action = action;
            state.execute_power_button(action, Instant::now());
        }
        KeyAction::ShowKeybindings { tmux_only } => {
            state.emit_event(CompositorEvent::ShowKeybindings { tmux_only });
        }
        KeyAction::ShowClipboardManager => {
            state.emit_event(CompositorEvent::ShowClipboardManager);
        }
        KeyAction::ToggleControlCenter => {
            state.emit_event(CompositorEvent::ToggleControlCenter);
        }
        KeyAction::ToggleNotificationCenter => {
            state.emit_event(CompositorEvent::ToggleNotificationCenter);
        }
        KeyAction::ToggleTopBar => {
            state.emit_event(CompositorEvent::ToggleTopBar);
        }
        KeyAction::ToggleAppearanceMode => {
            state.emit_event(CompositorEvent::ToggleAppearanceMode);
        }
        KeyAction::ToggleDnd => {
            state.emit_event(CompositorEvent::ToggleDnd);
        }
        KeyAction::NotificationDismissLatest => {
            state.emit_event(CompositorEvent::NotificationDismissLatest);
        }
        KeyAction::NotificationDismissAll => {
            state.emit_event(CompositorEvent::NotificationDismissAll);
        }
        KeyAction::ShowTimeOsd => state.show_time_osd(),
        KeyAction::LockScreen => state.apply_ipc_command(CompositorCommand::LockScreen),
        KeyAction::CloseFocused => {
            if let Some(id) = state.focused_window_id {
                state.apply_ipc_command(CompositorCommand::CloseWindow(id));
            }
        }
        KeyAction::CloseAllWindows => state.close_all_windows(),
        KeyAction::MinimizeFocused => {
            if let Some(id) = state.focused_window_id {
                state.minimize_window(id);
            }
        }
        KeyAction::Screenshot(mode) => {
            state.apply_ipc_command(CompositorCommand::TriggerScreenshot { mode });
        }
        KeyAction::VolumeStep(pct) => {
            state.request_audio_control(AudioControlRequest::VolumeStep(pct));
        }
        KeyAction::VolumeMute => {
            state.request_audio_control(AudioControlRequest::VolumeMute);
        }
        KeyAction::MicMute => {
            state.request_audio_control(AudioControlRequest::MicMute);
        }
        KeyAction::MediaAction(cmd) => {
            let method = match cmd {
                "next" => "Next",
                "previous" => "Previous",
                _ => "PlayPause",
            };
            std::thread::spawn(move || {
                send_mpris_player_method(method);
            });
        }
        KeyAction::BrightnessStep(pct) => {
            let sign = if pct >= 0 { "+" } else { "-" };
            let abs = pct.unsigned_abs();
            let new_level = step_backlight_percent(pct).or_else(|| {
                let next = crate::state::clamp_brightness(
                    state.global_brightness + (pct as f64 / 100.0),
                );
                state.set_brightness(None, next);
                Some(next)
            });
            state.emit_event(CompositorEvent::Osd(OsdEvent {
                kind: OsdKind::Brightness,
                level: new_level,
                max_level: Some(1.0),
                muted: false,
                icon_name: Some("display-brightness-symbolic".into()),
                label: Some(
                    new_level
                        .map(|v| format!("{}%", (v * 100.0).round() as i32))
                        .unwrap_or_else(|| format!("{sign}{abs}%")),
                ),
            }));
        }
    }
}

/// Ordered keyboard audio control request handled by the compositor's background audio worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioControlRequest {
    VolumeStep(i32),
    VolumeMute,
    MicMute,
}

/// Parses `wpctl get-volume <target>` stdout such as `Volume: 0.45` or `Volume: 0.45 [MUTED]`.
pub(crate) fn parse_wpctl_volume_output(text: &str) -> Option<(f64, bool)> {
    let muted = text.contains("[MUTED]");
    let raw = text.split_whitespace().nth(1)?.parse::<f64>().ok()?;
    if !raw.is_finite() || raw < 0.0 {
        return None;
    }
    Some((raw.clamp(0.0, 1.5), muted))
}

fn read_wpctl_volume(target: &str) -> Option<(f64, bool)> {
    let out = std::process::Command::new("wpctl")
        .args(["get-volume", target])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_wpctl_volume_output(&text)
}

fn read_allow_overamplification() -> bool {
    std::process::Command::new("dconf")
        .args(["read", "/org/gnome/desktop/sound/allow-volume-above-100-percent"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .is_some_and(|s| s.trim() == "true")
}

pub(crate) fn build_volume_osd_event(
    state: Option<(f64, bool)>,
    max_level: f64,
    fallback_label: Option<String>,
    fallback_muted: bool,
) -> OsdEvent {
    let max_level = if max_level.is_finite() && max_level >= 1.0 {
        max_level
    } else {
        1.0
    };
    if let Some((volume, muted)) = state {
        OsdEvent {
            kind: OsdKind::Volume,
            level: Some(volume),
            max_level: Some(max_level),
            muted,
            icon_name: None,
            label: Some(if muted {
                "消音".to_string()
            } else {
                format!("{}%", (volume * 100.0).round() as i32)
            }),
        }
    } else {
        OsdEvent {
            kind: OsdKind::Volume,
            level: None,
            max_level: Some(max_level),
            muted: fallback_muted,
            icon_name: None,
            label: fallback_label,
        }
    }
}

pub(crate) fn build_mic_osd_event(state: Option<(f64, bool)>) -> OsdEvent {
    if let Some((volume, muted)) = state {
        OsdEvent {
            kind: OsdKind::Microphone,
            level: Some(volume),
            max_level: Some(1.0),
            muted,
            icon_name: None,
            label: Some(if muted {
                "マイク消音".to_string()
            } else {
                format!("{}%", (volume * 100.0).round() as i32)
            }),
        }
    } else {
        OsdEvent {
            kind: OsdKind::Microphone,
            level: None,
            max_level: Some(1.0),
            muted: true,
            icon_name: Some("microphone-sensitivity-muted-symbolic".into()),
            label: Some("マイク消音切替".into()),
        }
    }
}

/// Applies a keyboard volume/mute command synchronously via `wpctl` on the audio worker thread
/// and returns the resulting `OsdEvent` populated with the live percentage bar level.
pub(crate) fn execute_audio_control_request(req: AudioControlRequest) -> OsdEvent {
    match req {
        AudioControlRequest::VolumeStep(pct) => {
            let max_level = if read_allow_overamplification() { 1.5 } else { 1.0 };
            let limit_arg = format!("{max_level:.1}");
            let sign = if pct >= 0 { "+" } else { "-" };
            let abs = pct.unsigned_abs();
            let step_arg = format!("{abs}%{sign}");
            let _ = std::process::Command::new("wpctl")
                .args(["set-volume", "-l", &limit_arg, "@DEFAULT_AUDIO_SINK@", &step_arg])
                .status();
            let mut vol_state = read_wpctl_volume("@DEFAULT_AUDIO_SINK@");
            if pct > 0 && matches!(vol_state, Some((_, true))) {
                let _ = std::process::Command::new("wpctl")
                    .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
                    .status();
                vol_state = read_wpctl_volume("@DEFAULT_AUDIO_SINK@");
            }
            build_volume_osd_event(vol_state, max_level, Some(format!("{sign}{abs}%")), false)
        }
        AudioControlRequest::VolumeMute => {
            let max_level = if read_allow_overamplification() { 1.5 } else { 1.0 };
            let _ = std::process::Command::new("wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"])
                .status();
            let vol_state = read_wpctl_volume("@DEFAULT_AUDIO_SINK@");
            build_volume_osd_event(vol_state, max_level, None, true)
        }
        AudioControlRequest::MicMute => {
            let _ = std::process::Command::new("wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"])
                .status();
            let mic_state = read_wpctl_volume("@DEFAULT_AUDIO_SOURCE@");
            build_mic_osd_event(mic_state)
        }
    }
}

/// Sends an MPRIS2 media control method (`PlayPause`, `Next`, `Previous`) over session D-Bus
/// without requiring external `playerctl`.
fn send_mpris_player_method(method: &str) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return;
    };
    rt.block_on(async move {
        let Ok(conn) = zbus::Connection::session().await else {
            return;
        };
        let Ok(msg) = conn
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "ListNames",
                &(),
            )
            .await
        else {
            return;
        };
        let Ok(names) = msg.body().deserialize::<Vec<String>>() else {
            return;
        };
        let players: Vec<String> = names
            .into_iter()
            .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
            .collect();
        // Prefer an actively Playing player, otherwise the first registered MPRIS2 player.
        let mut chosen = players.first().cloned();
        for p in &players {
            if let Ok(reply) = conn
                .call_method(
                    Some(p.as_str()),
                    "/org/mpris/MediaPlayer2",
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &("org.mpris.MediaPlayer2.Player", "PlaybackStatus"),
                )
                .await
            {
                if let Ok(val) = reply.body().deserialize::<zbus::zvariant::OwnedValue>() {
                    if String::try_from(val).ok().as_deref() == Some("Playing") {
                        chosen = Some(p.clone());
                        break;
                    }
                }
            }
        }
        if let Some(bus_name) = chosen {
            let _ = conn
                .call_method(
                    Some(bus_name.as_str()),
                    "/org/mpris/MediaPlayer2",
                    Some("org.mpris.MediaPlayer2.Player"),
                    method,
                    &(),
                )
                .await;
        }
    });
}

/// Steps hardware backlight brightness via sysfs (`/sys/class/backlight/*`) or
/// `org.gnome.SettingsDaemon.Power.Screen` D-Bus (returns new 0.0..1.0 level if available).
fn step_backlight_percent(delta_pct: i32) -> Option<f64> {
    if let Ok(entries) = std::fs::read_dir("/sys/class/backlight") {
        for entry in entries.flatten() {
            let p = entry.path();
            let max_v: f64 = std::fs::read_to_string(p.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0.0);
            let cur_v: f64 = std::fs::read_to_string(p.join("brightness"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0.0);
            if max_v > 0.0 {
                let next_ratio = ((cur_v / max_v) + (delta_pct as f64 / 100.0)).clamp(0.05, 1.0);
                let next_raw = (next_ratio * max_v).round() as u64;
                if std::fs::write(p.join("brightness"), format!("{next_raw}\n")).is_ok() {
                    return Some(next_ratio);
                }
            }
        }
    }
    let method = if delta_pct >= 0 { "StepUp" } else { "StepDown" };
    std::thread::spawn(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            rt.block_on(async move {
                if let Ok(conn) = zbus::Connection::session().await {
                    let _ = conn
                        .call_method(
                            Some("org.gnome.SettingsDaemon.Power"),
                            "/org/gnome/SettingsDaemon/Power",
                            Some("org.gnome.SettingsDaemon.Power.Screen"),
                            method,
                            &(),
                        )
                        .await;
                }
            });
        }
    });
    None
}

pub(crate) fn clamp_pointer_to_rects(rects: &[RectI32], pos: (f64, f64)) -> Option<(f64, f64)> {
    if rects.is_empty() {
        return None;
    }
    let (px, py) = pos;
    let mut best: Option<(f64, f64, f64)> = None;
    for r in rects {
        if r.width <= 0 || r.height <= 0 {
            continue;
        }
        let min_x = r.x as f64;
        let min_y = r.y as f64;
        let max_x = ((r.x + r.width) as f64 - 1.0).max(min_x);
        let max_y = ((r.y + r.height) as f64 - 1.0).max(min_y);
        if px >= min_x && px <= max_x && py >= min_y && py <= max_y {
            return Some((px, py));
        }
        let cx = px.clamp(min_x, max_x);
        let cy = py.clamp(min_y, max_y);
        let dx = px - cx;
        let dy = py - cy;
        let dist2 = dx * dx + dy * dy;
        if best.map_or(true, |(_, _, bd)| dist2 < bd) {
            best = Some((cx, cy, dist2));
        }
    }
    best.map(|(x, y, _)| (x, y))
}

pub(crate) fn clamp_pointer(state: &mut RingoState) {
    let rects: Vec<RectI32> = state
        .outputs
        .iter()
        .filter_map(|o| {
            state
                .space
                .output_geometry(o)
                .map(|g| RectI32::new(g.loc.x, g.loc.y, g.size.w, g.size.h))
        })
        .collect();
    if let Some((x, y)) = clamp_pointer_to_rects(
        &rects,
        (state.pointer_location.x, state.pointer_location.y),
    ) {
        state.pointer_location.x = x;
        state.pointer_location.y = y;
    }
}

pub(crate) fn output_has_fullscreen_window(
    state: &RingoState,
    out: &smithay::output::Output,
) -> bool {
    let out_name = out.name();
    let out_ws = state.workspace_for_output(&out_name);
    state.windows.iter().any(|w| {
        let on_active = w
            .meta
            .lock()
            .map(|m| {
                !m.minimized
                    && (m.monitor == out_name || m.monitor.is_empty())
                    && (m.workspace == out_ws || m.sticky)
            })
            .unwrap_or(false);
        on_active && w.is_fullscreen()
    })
}

pub(crate) fn surface_location_and_bounds(
    state: &RingoState,
    surface: &WlSurface,
) -> Option<(Point<f64, Logical>, Rectangle<f64, Logical>)> {
    let mut root = surface.clone();
    while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
        root = parent;
    }

    for win in state.space.elements().rev() {
        let Some(rw) = state.ringo_window_for_space_elem(win) else {
            continue;
        };
        if rw.wl_surface().as_ref() != Some(&root) {
            continue;
        }
        let hidden = rw
            .meta
            .lock()
            .map(|m| {
                m.hidden_helper
                    || m.minimized
                    || (!state.is_workspace_visible(m.workspace) && !m.sticky)
            })
            .unwrap_or(false);
        if hidden {
            return None;
        }
        let loc = state.space.element_location(win)?;
        let win_geo = win.geometry();
        let render_loc = (loc - win_geo.loc).to_f64();
        let (w, h) = if win_geo.size.w > 0 && win_geo.size.h > 0 {
            (win_geo.size.w, win_geo.size.h)
        } else {
            let (cw, ch) = rw.current_size();
            (cw.max(1), ch.max(1))
        };
        return Some((
            render_loc,
            Rectangle::new(render_loc, (w as f64, h as f64).into()),
        ));
    }

    for (out, ls, _) in &state.layer_surfaces {
        if ls.wl_surface() == &root {
            let out_geo = state.space.output_geometry(out)?;
            let map = smithay::desktop::layer_map_for_output(out);
            let geo = map.layer_geometry(ls)?;
            let abs_loc = (out_geo.loc + geo.loc).to_f64();
            let size = (geo.size.w.max(1) as f64, geo.size.h.max(1) as f64).into();
            return Some((abs_loc, Rectangle::new(abs_loc, size)));
        }
    }

    None
}

fn region_contains_local(region: Option<&RegionAttributes>, local: Point<f64, Logical>) -> bool {
    match region {
        None => true,
        Some(r) => r.contains((local.x.floor() as i32, local.y.floor() as i32)),
    }
}

fn clamp_to_confined_region(
    candidate: Point<f64, Logical>,
    surf_loc: Point<f64, Logical>,
    surf_bounds: Rectangle<f64, Logical>,
    region: Option<&RegionAttributes>,
) -> Point<f64, Logical> {
    let min_x = surf_bounds.loc.x;
    let min_y = surf_bounds.loc.y;
    let max_x = (surf_bounds.loc.x + surf_bounds.size.w - 1.0).max(min_x);
    let max_y = (surf_bounds.loc.y + surf_bounds.size.h - 1.0).max(min_y);
    let clamped = Point::from((candidate.x.clamp(min_x, max_x), candidate.y.clamp(min_y, max_y)));
    let Some(reg) = region else {
        return clamped;
    };
    if region_contains_local(Some(reg), clamped - surf_loc) {
        return clamped;
    }

    let mut best: Option<(f64, Point<f64, Logical>)> = None;
    for (kind, rect) in &reg.rects {
        if !matches!(kind, RectangleKind::Add) || rect.size.w <= 0 || rect.size.h <= 0 {
            continue;
        }
        let rx0 = (surf_loc.x + rect.loc.x as f64).clamp(min_x, max_x);
        let ry0 = (surf_loc.y + rect.loc.y as f64).clamp(min_y, max_y);
        let rx1 = (surf_loc.x + (rect.loc.x + rect.size.w) as f64 - 1.0)
            .clamp(rx0, max_x);
        let ry1 = (surf_loc.y + (rect.loc.y + rect.size.h) as f64 - 1.0)
            .clamp(ry0, max_y);
        let pt = Point::from((clamped.x.clamp(rx0, rx1), clamped.y.clamp(ry0, ry1)));
        let dx = pt.x - clamped.x;
        let dy = pt.y - clamped.y;
        let dist2 = dx * dx + dy * dy;
        if best.is_none_or(|(best_d2, _)| dist2 < best_d2) {
            best = Some((dist2, pt));
        }
    }
    best.map(|(_, pt)| pt).unwrap_or(clamped)
}

fn compositor_blocks_pointer_constraint(state: &RingoState) -> bool {
    state.overlays.locked
        || state.overlays.overview_active
        || state.overlays.app_grid_active
        || state.overlays.switcher_active
        || state.interactive_grab.is_some()
        || state.tiling.popup.is_some()
        || state.tiling.snap_layouts_modal.is_some()
}

pub(crate) fn maybe_activate_pointer_constraint(
    state: &RingoState,
    surface: &WlSurface,
    surf_loc: Point<f64, Logical>,
) {
    if compositor_blocks_pointer_constraint(state) {
        return;
    }
    if let Some(ptr) = state.seat.get_pointer() {
        if ptr.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, &ptr, |constraint| {
                if let Some(c) = constraint {
                    if !c.is_active()
                        && region_contains_local(c.region(), state.pointer_location - surf_loc)
                    {
                        c.activate();
                    }
                }
            });
        }
    }
}

pub(crate) fn deactivate_active_pointer_constraint(state: &RingoState) {
    if let Some(ptr) = state.seat.get_pointer() {
        if let Some(surf) = ptr.current_focus() {
            with_pointer_constraint(&surf, &ptr, |constraint| {
                if let Some(c) = constraint {
                    if c.is_active() {
                        c.deactivate();
                    }
                }
            });
        }
    }
}

pub(crate) fn pointer_has_active_lock(state: &RingoState) -> Option<WlSurface> {
    if compositor_blocks_pointer_constraint(state) {
        return None;
    }
    let ptr = state.seat.get_pointer()?;
    let surf = ptr.current_focus()?;
    let locked = with_pointer_constraint(&surf, &ptr, |c| {
        matches!(c.as_deref(), Some(pc @ PointerConstraint::Locked(_)) if pc.is_active())
    });
    locked.then_some(surf)
}

fn input_shortcuts_inhibited(state: &RingoState) -> bool {
    let kb_inhibited = state
        .seat
        .get_keyboard()
        .and_then(|kb| kb.current_focus())
        .and_then(|f| f.wl_surface_owned())
        .is_some_and(|s| state.shortcut_inhibitors.contains(&s));
    kb_inhibited || pointer_has_active_lock(state).is_some()
}

pub(crate) fn process_pointer_motion(
    state: &mut RingoState,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    time: u32,
    utime: u64,
) {
    let rel_event = RelativeMotionEvent {
        delta,
        delta_unaccel,
        utime,
    };

    if !compositor_blocks_pointer_constraint(state) {
        if let Some(ptr) = state.seat.get_pointer() {
            if let Some(focused) = ptr.current_focus() {
                enum ActiveConstraint {
                    None,
                    Locked,
                    Confined(Option<RegionAttributes>),
                }
                let active = with_pointer_constraint(&focused, &ptr, |constraint| {
                    match constraint.as_deref() {
                        Some(pc @ PointerConstraint::Locked(_)) if pc.is_active() => {
                            ActiveConstraint::Locked
                        }
                        Some(pc @ PointerConstraint::Confined(c)) if pc.is_active() => {
                            ActiveConstraint::Confined(c.region().cloned())
                        }
                        _ => ActiveConstraint::None,
                    }
                });
                match active {
                    ActiveConstraint::Locked => {
                        if let Some((surf_loc, _)) = surface_location_and_bounds(state, &focused) {
                            ptr.relative_motion(state, Some((focused, surf_loc)), &rel_event);
                            ptr.frame(state);
                            return;
                        }
                        deactivate_active_pointer_constraint(state);
                    }
                    ActiveConstraint::Confined(region) => {
                        if let Some((surf_loc, surf_bounds)) =
                            surface_location_and_bounds(state, &focused)
                        {
                            state.pointer_location += delta;
                            clamp_pointer(state);
                            state.pointer_location = clamp_to_confined_region(
                                state.pointer_location,
                                surf_loc,
                                surf_bounds,
                                region.as_ref(),
                            );
                            update_dock_edge_hover(state);
                            ptr.motion(
                                state,
                                Some((focused.clone(), surf_loc)),
                                &MotionEvent {
                                    location: state.pointer_location,
                                    serial: SERIAL_COUNTER.next_serial(),
                                    time,
                                },
                            );
                            ptr.relative_motion(state, Some((focused, surf_loc)), &rel_event);
                            ptr.frame(state);
                            state.needs_redraw = true;
                            return;
                        }
                        deactivate_active_pointer_constraint(state);
                    }
                    ActiveConstraint::None => {}
                }
            }
        }
    }

    if state.mouse_gesture.is_some() {
        if state.overlays.locked
            || state.overlays.overview_active
            || state.interactive_grab.is_some()
            || pointer_has_active_lock(state).is_some()
            || input_shortcuts_inhibited(state)
        {
            state.cancel_mouse_gesture();
        } else {
            state.pointer_location += delta;
            clamp_pointer(state);
            handle_mouse_gesture_motion(state);
            return;
        }
    }

    state.pointer_location += delta;
    clamp_pointer(state);
    update_pointer_focus_with_relative(state, time, Some(rel_event));
}

fn handle_pointer_motion<B: InputBackend>(state: &mut RingoState, event: B::PointerMotionEvent) {
    process_pointer_motion(
        state,
        event.delta(),
        event.delta_unaccel(),
        event.time_msec(),
        event.time(),
    );
}

fn handle_pointer_abs<B: InputBackend>(
    state: &mut RingoState,
    event: B::PointerMotionAbsoluteEvent,
) {
    let Some(output) = state.outputs.first().cloned() else {
        return;
    };
    let geo = state.space.output_geometry(&output).unwrap_or_default();
    let pos = event.position_transformed(geo.size);
    state.pointer_location = (geo.loc.x as f64 + pos.x, geo.loc.y as f64 + pos.y).into();
    clamp_pointer(state);
    if state.mouse_gesture.is_some() {
        if state.overlays.locked
            || state.overlays.overview_active
            || state.interactive_grab.is_some()
            || pointer_has_active_lock(state).is_some()
            || input_shortcuts_inhibited(state)
        {
            state.cancel_mouse_gesture();
        } else {
            handle_mouse_gesture_motion(state);
            return;
        }
    }
    update_pointer_focus(state, event.time_msec());
}

pub(crate) enum PointerTarget {
    Surface {
        surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        loc: smithay::utils::Point<f64, smithay::utils::Logical>,
        window_id: Option<u64>,
        kb_focusable: bool,
    },
    SsdChrome {
        window_id: u64,
        hit: SsdHit,
        in_cluster: bool,
    },
}

/// Returns the top interactive `Layer::Overlay` / `Layer::Top` target under `pos` (popups first),
/// ignoring click-through layer surfaces such as the concave corner fillet whose input region is empty.
fn chrome_layer_surface_under(
    state: &RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> Option<PointerTarget> {
    use smithay::desktop::{layer_map_for_output, WindowSurfaceType};
    use smithay::wayland::shell::wlr_layer::Layer;

    let out = state.outputs.iter().find(|o| {
        state
            .space
            .output_geometry(o)
            .is_some_and(|g| g.to_f64().contains(pos))
    })?;
    let out_geo = state.space.output_geometry(out).unwrap();
    let rel = smithay::utils::Point::from((pos.x - out_geo.loc.x as f64, pos.y - out_geo.loc.y as f64));
    let map = layer_map_for_output(out);
    let monitor_fullscreen = output_has_fullscreen_window(state, out);
    let layers: &[Layer] = if monitor_fullscreen {
        &[Layer::Overlay]
    } else {
        &[Layer::Overlay, Layer::Top]
    };
    // Check popups anchored to Overlay/Top layer surfaces first (Apple Menu, Dock context menus),
    // because popups extend outside the parent LayerSurface's own bounding box.
    for &layer in layers {
        for ls in map.layers_on(layer).rev() {
            if let Some(geo) = map.layer_geometry(ls) {
                let local = rel - geo.loc.to_f64();
                if let Some((surf, s_loc)) = ls.surface_under(local, WindowSurfaceType::POPUP) {
                    let abs_loc = (geo.loc + out_geo.loc + s_loc).to_f64();
                    return Some(PointerTarget::Surface {
                        surface: surf,
                        loc: abs_loc,
                        window_id: None,
                        kb_focusable: true,
                    });
                }
            }
        }
    }
    for &layer in layers {
        for ls in map.layers_on(layer).rev() {
            if let Some(geo) = map.layer_geometry(ls) {
                if geo.to_f64().contains(rel) {
                    let local = rel - geo.loc.to_f64();
                    if let Some((surf, s_loc)) = ls.surface_under(local, WindowSurfaceType::ALL) {
                        let abs_loc = (geo.loc + out_geo.loc + s_loc).to_f64();
                        return Some(PointerTarget::Surface {
                            surface: surf,
                            loc: abs_loc,
                            window_id: None,
                            kb_focusable: ls.can_receive_keyboard_focus(),
                        });
                    }
                }
            }
        }
    }
    None
}

fn pointer_over_chrome_layer(
    state: &RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> bool {
    chrome_layer_surface_under(state, pos).is_some()
}

/// Full Z-order pointer hit-test across the active output:
/// 1. `Layer::Overlay` & `Layer::Top` popups and surfaces
/// 2. Override-redirect X11 surfaces
/// 3. Active-workspace windows in `Space` (popups -> SSD chrome -> client surface)
/// 4. `Layer::Bottom` & `Layer::Background` (Desktop icons, widgets)
pub(crate) fn pointer_target_under(
    state: &RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> Option<PointerTarget> {
    use smithay::desktop::{layer_map_for_output, WindowSurfaceType};
    use smithay::wayland::shell::wlr_layer::Layer;

    if let Some(hit) = chrome_layer_surface_under(state, pos) {
        return Some(hit);
    }

    let active_out = state.outputs.iter().find(|o| {
        state
            .space
            .output_geometry(o)
            .is_some_and(|g| g.to_f64().contains(pos))
    });

    // Check override-redirect X11 surfaces (X11 menus/tooltips/IME popups) above regular windows.
    for or_x11 in state.override_redirect_x11.iter().rev() {
        if let Some(wl) = or_x11.wl_surface() {
            let g = or_x11.geometry();
            let local = pos - g.loc.to_f64();
            if let Some((surf, s_loc)) =
                smithay::desktop::utils::under_from_surface_tree(&wl, local, (0, 0), WindowSurfaceType::ALL)
            {
                return Some(PointerTarget::Surface {
                    surface: surf,
                    loc: (g.loc + s_loc).to_f64(),
                    window_id: None,
                    kb_focusable: false,
                });
            }
        }
    }

    for win in state.space.elements().rev() {
        let Some(rw) = state.ringo_window_for_space_elem(win) else {
            continue;
        };
        let (hidden, last_rect, tiled) = rw
            .meta
            .lock()
            .map(|m| {
                (
                    m.hidden_helper
                        || m.minimized
                        || (!state.is_workspace_visible(m.workspace) && !m.sticky),
                    m.last_rect,
                    m.tiled,
                )
            })
            .unwrap_or((false, RectI32::default(), TiledState::None));
        if hidden {
            continue;
        }
        let Some(loc) = state.space.element_location(win) else {
            continue;
        };
        // Match Smithay's `Space::render_location() = loc - win.geometry().loc` so CSD shadow
        // margins do not shift pointer coordinates relative to visual rendering.
        let win_geo = win.geometry();
        let render_loc = loc - win_geo.loc;
        let local = pos - render_loc.to_f64();
        // Open popups always win over SSD titlebars below them.
        if let Some((surf, s_loc)) = win.surface_under(local, WindowSurfaceType::POPUP) {
            return Some(PointerTarget::Surface {
                surface: surf,
                loc: (render_loc + s_loc).to_f64(),
                window_id: Some(rw.id),
                kb_focusable: true,
            });
        }
        let ssd_h = rw.ssd_height();
        if ssd_h > 0 {
            let content_w = if win_geo.size.w > 0 {
                win_geo.size.w
            } else {
                last_rect.width.max(64)
            };
            let content_h = if win_geo.size.h > 0 {
                win_geo.size.h
            } else {
                (last_rect.height - ssd_h).max(64)
            };
            let outer_rect = RectI32::new(loc.x, loc.y - ssd_h, content_w, content_h + ssd_h);
            let is_maximized = tiled == TiledState::Maximized;
            if let Some(hit) = hit_test_ssd(outer_rect, pos, is_maximized) {
                return Some(PointerTarget::SsdChrome {
                    window_id: rw.id,
                    hit,
                    in_cluster: is_in_traffic_light_cluster(outer_rect, pos),
                });
            }
        }
        if let Some((surf, s_loc)) = win.surface_under(local, WindowSurfaceType::ALL) {
            return Some(PointerTarget::Surface {
                surface: surf,
                loc: (render_loc + s_loc).to_f64(),
                window_id: Some(rw.id),
                kb_focusable: true,
            });
        }
    }

    if let Some(out) = active_out {
        let out_geo = state.space.output_geometry(out).unwrap();
        let rel = smithay::utils::Point::from((pos.x - out_geo.loc.x as f64, pos.y - out_geo.loc.y as f64));
        let map = layer_map_for_output(out);
        for layer in [Layer::Bottom, Layer::Background] {
            for ls in map.layers_on(layer).rev() {
                if let Some(geo) = map.layer_geometry(ls) {
                    let local = rel - geo.loc.to_f64();
                    if let Some((surf, s_loc)) = ls.surface_under(local, WindowSurfaceType::POPUP) {
                        let abs_loc = (geo.loc + out_geo.loc + s_loc).to_f64();
                        return Some(PointerTarget::Surface {
                            surface: surf,
                            loc: abs_loc,
                            window_id: None,
                            kb_focusable: true,
                        });
                    }
                }
            }
        }
        for layer in [Layer::Bottom, Layer::Background] {
            if let Some(ls) = map.layer_under(layer, rel) {
                if let Some(geo) = map.layer_geometry(ls) {
                    let local = rel - geo.loc.to_f64();
                    if let Some((surf, s_loc)) = ls.surface_under(local, WindowSurfaceType::ALL) {
                        let abs_loc = (geo.loc + out_geo.loc + s_loc).to_f64();
                        return Some(PointerTarget::Surface {
                            surface: surf,
                            loc: abs_loc,
                            window_id: None,
                            kb_focusable: ls.can_receive_keyboard_focus(),
                        });
                    }
                }
            }
        }
    }

    None
}

#[allow(dead_code)]
pub(crate) fn surface_under_pointer(
    state: &RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> Option<(
    smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    smithay::utils::Point<f64, smithay::utils::Logical>,
    Option<u64>,
    bool, // can_receive_keyboard_focus for layer surfaces
)> {
    match pointer_target_under(state, pos) {
        Some(PointerTarget::Surface {
            surface,
            loc,
            window_id,
            kb_focusable,
        }) => Some((surface, loc, window_id, kb_focusable)),
        _ => None,
    }
}

fn closable_all_workspaces_targets(state: &RingoState) -> (Vec<usize>, Vec<usize>) {
    let closable_ws: Vec<usize> = (0..state.workspaces.len())
        .filter(|&idx| state.workspaces.can_remove_workspace(idx))
        .collect();
    let row_count = state.workspaces.row_count();
    let closable_rows: Vec<usize> = if row_count > 1 {
        (0..row_count)
            .filter(|&r| {
                state.workspaces.row_len(r) >= 2
                    && !state.windows.iter().any(|win| {
                        !win.is_hidden_helper()
                            && state
                                .workspaces
                                .coords_of(win.workspace())
                                .is_some_and(|(wr, _)| wr == r)
                    })
            })
            .collect()
    } else {
        Vec::new()
    };
    (closable_ws, closable_rows)
}

fn handle_overview_press(
    state: &mut RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> bool {
    let Some(out) = state.active_output() else {
        return false;
    };
    let geo = state.space.output_geometry(&out).unwrap_or_default();
    let rx = (pos.x - geo.loc.x as f64) as f32;
    let ry = (pos.y - geo.loc.y as f64) as f32;
    let w = geo.size.w as f32;
    let h = geo.size.h as f32;
    let geo_rect = RectI32::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);

    let win_ws = state.visible_window_workspaces();
    let ws_snaps = state.workspaces.snapshots(&win_ws);
    let grid = crate::render::overlay::compute_all_workspaces_grid(w, h, &ws_snaps);
    let (closable_ws, closable_rows) = closable_all_workspaces_targets(state);
    match grid.hit_test_click(rx, ry, &closable_ws, &closable_rows) {
        Some(crate::render::overlay::AllWorkspacesHit::CloseOverview) => {
            state.set_overview_mode(ringo_ipc::OverviewMode::Closed);
            true
        }
        Some(crate::render::overlay::AllWorkspacesHit::CloseWorkspace(flat_idx)) => {
            state.apply_ipc_command(CompositorCommand::RemoveWorkspace(flat_idx));
            true
        }
        Some(crate::render::overlay::AllWorkspacesHit::CloseRow(row)) => {
            state.apply_ipc_command(CompositorCommand::RemoveWorkspaceRow(row));
            true
        }
        Some(crate::render::overlay::AllWorkspacesHit::AddInRow(row)) => {
            state.apply_ipc_command(CompositorCommand::CreateWorkspaceInRow(row));
            true
        }
        Some(crate::render::overlay::AllWorkspacesHit::AddRow) => {
            state.apply_ipc_command(CompositorCommand::CreateWorkspaceRow);
            true
        }
        Some(crate::render::overlay::AllWorkspacesHit::Cell(flat_idx)) => {
            if let Some(cell) = grid.cell_for_workspace(flat_idx) {
                let hit_win = state.space.elements().rev().find_map(|space_win| {
                    let rw = state.ringo_window_for_space_elem(space_win)?;
                    if rw.is_hidden_helper()
                        || rw.is_minimized()
                        || crate::wm::is_desktop_icons_window(&rw.app_id())
                        || rw.workspace() != flat_idx
                    {
                        return None;
                    }
                    let (mon_name, last_rect, is_fs_space) = rw
                        .meta
                        .lock()
                        .ok()
                        .map(|m| (m.monitor.clone(), m.last_rect, m.fullscreen_space.is_some()))
                        .unwrap_or((String::new(), RectI32::default(), false));
                    let win_mon_geo = if !mon_name.is_empty() {
                        state
                            .output_by_name(&mon_name)
                            .and_then(|o| state.space.output_geometry(&o))
                            .map(|g| RectI32::new(g.loc.x, g.loc.y, g.size.w, g.size.h))
                            .unwrap_or(geo_rect)
                    } else {
                        geo_rect
                    };
                    let ssd_h = rw.ssd_height();
                    let win_geo = space_win.geometry();
                    let (ww, wh) = rw.current_size();
                    let outer_rect_abs = if let Some(loc) = state.space.element_location(space_win) {
                        let cw = if win_geo.size.w > 0 { win_geo.size.w } else { ww };
                        let ch = if win_geo.size.h > 0 { win_geo.size.h } else { wh };
                        RectI32::new(loc.x, loc.y - ssd_h, cw.max(64), (ch + ssd_h).max(64))
                    } else {
                        last_rect
                    };
                    let (px, py, pw, ph, win_scale) =
                        crate::render::overlay::compute_window_rect_in_cell(
                            cell,
                            outer_rect_abs,
                            win_mon_geo,
                        );
                    if rx >= px && rx <= px + pw && ry >= py && ry <= py + ph {
                        Some((rw.id, is_fs_space, px, py, pw, ph, win_scale))
                    } else {
                        None
                    }
                });
                if let Some((wid, is_fs_space, px, py, pw, ph, win_scale)) = hit_win {
                    if is_fs_space {
                        state.set_overview_mode(ringo_ipc::OverviewMode::Closed);
                        state.focus_window(wid);
                        state.animations.clear_workspace_transition();
                        return true;
                    }
                    let center_global_x = geo.loc.x as f64 + (px + pw * 0.5) as f64;
                    let center_global_y = geo.loc.y as f64 + (py + ph * 0.5) as f64;
                    state.overlays.overview_drag = Some(crate::render::overlay::OverviewDragState {
                        window_id: wid,
                        source_workspace: flat_idx,
                        start_pointer: (pos.x, pos.y),
                        current_pointer: (pos.x, pos.y),
                        grab_offset: (center_global_x - pos.x, center_global_y - pos.y),
                        base_scale: win_scale,
                        dragging: false,
                        hovered_target: None,
                    });
                    return true;
                }
            }
            let vis = state.visible_monitor_count();
            if let Some(vp) = state.workspaces.viewport_for_workspace(flat_idx, vis) {
                state.apply_ipc_command(CompositorCommand::SwitchWorkspace(vp));
            }
            state.animations.clear_workspace_transition();
            state.set_overview_mode(ringo_ipc::OverviewMode::Closed);
            true
        }
        None => {
            state.set_overview_mode(ringo_ipc::OverviewMode::Closed);
            true
        }
    }
}

fn compute_overview_drop_target(
    state: &RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
    source_workspace: usize,
) -> Option<crate::render::overlay::OverviewDropTarget> {
    let out = state.active_output()?;
    let out_name = out.name();
    let geo = state.space.output_geometry(&out)?;
    let rx = (pos.x - geo.loc.x as f64) as f32;
    let ry = (pos.y - geo.loc.y as f64) as f32;

    let win_ws = state.visible_window_workspaces();
    let ws_snaps = state.workspaces.snapshots(&win_ws);
    let grid = crate::render::overlay::compute_all_workspaces_grid(
        geo.size.w as f32,
        geo.size.h as f32,
        &ws_snaps,
    );
    match grid.hit_test_drop(rx, ry) {
        Some(crate::render::overlay::AllWorkspacesHit::Cell(flat_idx)) => {
            if flat_idx < state.workspaces.len()
                && flat_idx != source_workspace
                && !state
                    .workspaces
                    .get(flat_idx)
                    .is_some_and(|s| s.is_fullscreen_space)
            {
                Some(crate::render::overlay::OverviewDropTarget::Workspace {
                    output_name: out_name,
                    workspace: flat_idx,
                })
            } else {
                None
            }
        }
        Some(crate::render::overlay::AllWorkspacesHit::AddInRow(row)) => {
            Some(crate::render::overlay::OverviewDropTarget::NewWorkspaceInRow {
                output_name: out_name,
                row,
            })
        }
        Some(crate::render::overlay::AllWorkspacesHit::AddRow) => {
            Some(crate::render::overlay::OverviewDropTarget::NewWorkspaceRow {
                output_name: out_name,
            })
        }
        Some(
            crate::render::overlay::AllWorkspacesHit::CloseOverview
            | crate::render::overlay::AllWorkspacesHit::CloseWorkspace(_)
            | crate::render::overlay::AllWorkspacesHit::CloseRow(_),
        )
        | None => None,
    }
}

fn update_overview_drag_motion(
    state: &mut RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
    time: u32,
) -> bool {
    let (was_dragging, start_ptr, source_ws) = {
        let Some(drag) = state.overlays.overview_drag.as_mut() else {
            return false;
        };
        drag.current_pointer = (pos.x, pos.y);
        (drag.dragging, drag.start_pointer, drag.source_workspace)
    };
    if !was_dragging {
        let dist = (pos.x - start_ptr.0).hypot(pos.y - start_ptr.1);
        if dist >= crate::render::overlay::OVERVIEW_DRAG_THRESHOLD_PX {
            let next_target = compute_overview_drop_target(state, pos, source_ws);
            if let Some(drag) = state.overlays.overview_drag.as_mut() {
                drag.dragging = true;
                drag.hovered_target = next_target;
            }
            state.cursor_status = CursorImageStatus::Named(CursorIcon::Grabbing);
            if let Some(ptr) = state.seat.get_pointer() {
                ptr.motion(
                    state,
                    None,
                    &MotionEvent {
                        location: pos,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                ptr.frame(state);
            }
            state.overlays.bump();
        }
    } else {
        let next_target = compute_overview_drop_target(state, pos, source_ws);
        let changed = if let Some(drag) = state.overlays.overview_drag.as_mut() {
            if drag.hovered_target != next_target {
                drag.hovered_target = next_target;
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            state.overlays.bump();
        }
    }
    state.needs_redraw = true;
    true
}

fn finish_overview_drag(
    state: &mut RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) {
    let Some(drag) = state.overlays.overview_drag.take() else {
        return;
    };
    if drag.dragging {
        state.cursor_status = CursorImageStatus::default_named();
        if state.overlays.overview_active && state.windows.iter().any(|w| w.id == drag.window_id) {
            let target = compute_overview_drop_target(state, pos, drag.source_workspace);
            match target {
                Some(crate::render::overlay::OverviewDropTarget::Workspace { workspace, .. }) => {
                    state.apply_ipc_command(CompositorCommand::MoveWindowToWorkspace {
                        window_id: drag.window_id,
                        workspace,
                    });
                }
                Some(crate::render::overlay::OverviewDropTarget::NewWorkspaceInRow { row, .. }) => {
                    let (new_ws, remap) = state.workspaces.create_desktop_space_in_row(row);
                    state.apply_workspace_remap(&remap);
                    state.apply_ipc_command(CompositorCommand::MoveWindowToWorkspace {
                        window_id: drag.window_id,
                        workspace: new_ws,
                    });
                }
                Some(crate::render::overlay::OverviewDropTarget::NewWorkspaceRow { .. }) => {
                    let vis = state.visible_monitor_count();
                    let (_, new_ws, remap) = state.workspaces.create_row_below(vis);
                    state.apply_workspace_remap(&remap);
                    state.apply_ipc_command(CompositorCommand::MoveWindowToWorkspace {
                        window_id: drag.window_id,
                        workspace: new_ws,
                    });
                }
                None => {}
            }
        }
        state.overlays.bump();
        state.snapshot_dirty = true;
        state.needs_redraw = true;
    } else if state.overlays.overview_active {
        state.set_overview_mode(ringo_ipc::OverviewMode::Closed);
        state.focus_window(drag.window_id);
        state.animations.clear_workspace_transition();
    }
}

fn update_overview_hover(
    state: &mut RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) {
    use crate::render::overlay::{AllWorkspacesHit, OverviewHoverTarget};
    let Some(out) = state.active_output() else {
        if state.overlays.set_overview_hover(None) {
            state.cursor_status = CursorImageStatus::default_named();
            state.needs_redraw = true;
        }
        return;
    };
    let geo = state.space.output_geometry(&out).unwrap_or_default();
    let rx = (pos.x - geo.loc.x as f64) as f32;
    let ry = (pos.y - geo.loc.y as f64) as f32;
    let w = geo.size.w as f32;
    let h = geo.size.h as f32;

    let win_ws = state.visible_window_workspaces();
    let ws_snaps = state.workspaces.snapshots(&win_ws);
    let grid = crate::render::overlay::compute_all_workspaces_grid(w, h, &ws_snaps);
    let (closable_ws, closable_rows) = closable_all_workspaces_targets(state);
    let next_hover = match grid.hit_test_click(rx, ry, &closable_ws, &closable_rows) {
        Some(AllWorkspacesHit::CloseOverview) => Some(OverviewHoverTarget::AllCloseOverview),
        Some(AllWorkspacesHit::CloseWorkspace(idx)) => {
            Some(OverviewHoverTarget::AllCloseWorkspace(idx))
        }
        Some(AllWorkspacesHit::CloseRow(r)) => Some(OverviewHoverTarget::AllCloseRow(r)),
        Some(AllWorkspacesHit::Cell(idx)) => Some(OverviewHoverTarget::AllCell(idx)),
        Some(AllWorkspacesHit::AddInRow(r)) => Some(OverviewHoverTarget::AllAddInRow(r)),
        Some(AllWorkspacesHit::AddRow) => Some(OverviewHoverTarget::AllAddRow),
        None => None,
    };

    let want_icon = if next_hover.is_some() {
        CursorIcon::Pointer
    } else {
        CursorIcon::Default
    };
    let cursor_changed =
        !matches!(&state.cursor_status, CursorImageStatus::Named(c) if *c == want_icon);
    state.cursor_status = CursorImageStatus::Named(want_icon);
    if state.overlays.set_overview_hover(next_hover) || cursor_changed {
        state.needs_redraw = true;
    }
}

fn refresh_active_drag_preview(state: &mut RingoState) {
    let Some(InteractiveGrab::Move { window_id, drag_untiled: true, .. }) = state.interactive_grab else {
        return;
    };
    let pos = state.pointer_location;
    let Some(ptr_out) = state.active_output() else {
        return;
    };
    let ptr_mon_name = ptr_out.name();
    let target_mon_name = state
        .tiling
        .drag
        .as_ref()
        .map(|d| d.monitor_name.clone())
        .unwrap_or_else(|| ptr_mon_name.clone());
    let target_out = state.output_by_name(&target_mon_name).unwrap_or(ptr_out);
    let mon_geo = state.output_geometry_rect(&target_out);
    let wa = state.output_workarea(&target_out);
    let top_group = state.top_tile_group_for_monitor(&target_out.name(), Some(window_id));
    let wrect = state
        .windows
        .iter()
        .find(|w| w.id == window_id)
        .and_then(|w| w.meta.lock().ok().map(|m| m.last_rect))
        .unwrap_or_default();
    let mods = state.current_drag_modifiers();
    if state.tiling.update_drag(
        pos.x.round() as i32,
        pos.y.round() as i32,
        &ptr_mon_name,
        mon_geo,
        wa,
        wrect,
        &top_group,
        mods,
        Instant::now(),
    ) {
        state.sync_tiling_overlays();
        state.needs_redraw = true;
    }
}

const DOCK_EDGE_TRIGGER_PX: f64 = 4.0;

pub(crate) fn dock_edge_monitor_for_pointer(
    outputs: &[(String, RectI32)],
    pos: (f64, f64),
) -> Option<String> {
    let (px, py) = pos;
    if !px.is_finite() || !py.is_finite() {
        return None;
    }
    for (name, rect) in outputs {
        if rect.width <= 0 || rect.height <= 0 {
            continue;
        }
        let x0 = rect.x as f64;
        let x1 = rect.x2() as f64;
        let y0 = rect.y as f64;
        let y1 = rect.y2() as f64;
        if px >= x0 && px < x1 && py >= (y1 - DOCK_EDGE_TRIGGER_PX).max(y0) && py <= y1 {
            return Some(name.clone());
        }
    }
    None
}

fn update_dock_edge_hover(state: &mut RingoState) {
    let pointer_on_fullscreen = state.outputs.iter().any(|o| {
        state
            .space
            .output_geometry(o)
            .is_some_and(|g| g.to_f64().contains(state.pointer_location))
            && output_has_fullscreen_window(state, o)
    });
    let next_mon = if state.overlays.locked
        || state.overlays.overview_active
        || state.interactive_grab.is_some()
        || pointer_has_active_lock(state).is_some()
        || pointer_on_fullscreen
    {
        None
    } else {
        let outputs: Vec<(String, RectI32)> = state
            .outputs
            .iter()
            .filter_map(|o| {
                let g = state.space.output_geometry(o)?;
                Some((o.name(), RectI32::new(g.loc.x, g.loc.y, g.size.w, g.size.h)))
            })
            .collect();
        dock_edge_monitor_for_pointer(&outputs, (state.pointer_location.x, state.pointer_location.y))
    };
    if next_mon != state.dock_edge_hovered_monitor {
        let prev = state.dock_edge_hovered_monitor.take();
        state.dock_edge_hovered_monitor = next_mon.clone();
        if let Some(prev_mon) = prev {
            state.emit_event(CompositorEvent::DockEdgeHover {
                monitor: prev_mon,
                active: false,
            });
        }
        if let Some(new_mon) = next_mon {
            state.emit_event(CompositorEvent::DockEdgeHover {
                monitor: new_mon,
                active: true,
            });
        }
    }
}

pub(crate) fn update_pointer_focus(state: &mut RingoState, time: u32) {
    update_pointer_focus_with_relative(state, time, None);
}

fn update_pointer_focus_with_relative(
    state: &mut RingoState,
    time: u32,
    relative: Option<RelativeMotionEvent>,
) {
    let pos = state.pointer_location;
    update_dock_edge_hover(state);
    if let Some(grab) = state.interactive_grab.clone() {
        match grab {
            InteractiveGrab::Move {
                window_id,
                start_pointer,
                start_rect,
                started_tiled,
                drag_untiled,
                origin_tiled_rect,
                origin_monitor,
                origin_workspace,
            } => {
                let mut cur_start_ptr = start_pointer;
                let mut cur_start_rect = start_rect;
                let mut is_untiled = drag_untiled;

                if started_tiled && !is_untiled {
                    let dist = ((pos.x - start_pointer.x).powi(2) + (pos.y - start_pointer.y).powi(2)).sqrt();
                    if dist >= UNTAB_DRAG_DEADZONE_PX {
                        if let Some(restored) = state.untile_window(window_id, false, Some((pos.x, pos.y))) {
                            cur_start_ptr = pos;
                            cur_start_rect = restored;
                            is_untiled = true;
                            state.interactive_grab = Some(InteractiveGrab::Move {
                                window_id,
                                start_pointer: cur_start_ptr,
                                start_rect: cur_start_rect,
                                started_tiled: true,
                                drag_untiled: true,
                                origin_tiled_rect,
                                origin_monitor: origin_monitor.clone(),
                                origin_workspace,
                            });
                            let is_tile_cand = state
                                .windows
                                .iter()
                                .find(|w| w.id == window_id)
                                .is_some_and(|rw| state.is_auto_tile_candidate(rw));
                            if is_tile_cand {
                                if let Some(out) = state.active_output() {
                                    let wa = state.output_workarea(&out);
                                    state.tiling.begin_drag_with_origin(
                                        window_id,
                                        out.name(),
                                        wa,
                                        (pos.x.round() as i32, pos.y.round() as i32),
                                        origin_tiled_rect,
                                        origin_monitor,
                                    );
                                }
                            }
                        }
                    } else {
                        state.needs_redraw = true;
                        return;
                    }
                }

                let dx = (pos.x - cur_start_ptr.x).round() as i32;
                let dy = (pos.y - cur_start_ptr.y).round() as i32;
                if let Some(rw) = state.windows.iter().find(|w| w.id == window_id).cloned() {
                    let nx = cur_start_rect.x + dx;
                    let ny = cur_start_rect.y + dy;
                    let moved_rect = RectI32::new(nx, ny, cur_start_rect.width, cur_start_rect.height);
                    let active_out_name = state.active_output().map(|o| o.name());
                    let active_out_ws = active_out_name
                        .as_deref()
                        .map(|n| state.workspace_for_output(n));
                    if let Ok(mut m) = rw.meta.lock() {
                        m.last_rect = moved_rect;
                        if let Some(name) = active_out_name {
                            if !m.sticky {
                                if let Some(ws) = active_out_ws {
                                    m.workspace = ws;
                                }
                            }
                            m.monitor = name;
                        }
                    }
                    state.place_space_window(&rw, (nx, ny));
                    if rw.is_x11() {
                        rw.configure_rect(moved_rect);
                    }
                    if is_untiled {
                        refresh_active_drag_preview(state);
                    }
                    state.needs_redraw = true;
                }
            }
            InteractiveGrab::Resize {
                window_id,
                start_pointer,
                start_rect,
                left_edge,
                right_edge,
                top_edge,
                bottom_edge,
            } => {
                let dx = (pos.x - start_pointer.x).round() as i32;
                let dy = (pos.y - start_pointer.y).round() as i32;

                if let Some(session) = state.tiling.resize_session.clone() {
                    let (new_logical, partner_updates) = session.compute_step(dx, dy);
                    let wa = session.workarea;
                    let updates: Vec<(u64, RectI32, RectI32)> = std::iter::once((window_id, new_logical))
                        .chain(partner_updates)
                        .map(|(wid, logical)| (wid, rect_add_gaps(logical, wa, &state.tiling.settings), logical))
                        .collect();
                    for (wid, actual, logical) in updates {
                        if let Some(rw) = state.ringo_window_by_id(wid).cloned() {
                            if let Ok(mut m) = rw.meta.lock() {
                                m.tiled_rect = Some(logical);
                            }
                            rw.configure_rect(actual);
                            state.place_space_window(&rw, (actual.x, actual.y));
                        }
                    }
                    state.needs_redraw = true;
                } else if let Some(rw) = state.windows.iter().find(|w| w.id == window_id).cloned() {
                    let min_h = 120 + rw.ssd_height();
                    let mut nr = start_rect;
                    if right_edge {
                        nr.width = (start_rect.width + dx).max(160);
                    } else if left_edge {
                        let new_w = (start_rect.width - dx).max(160);
                        nr.x = start_rect.x + (start_rect.width - new_w);
                        nr.width = new_w;
                    }
                    if bottom_edge {
                        nr.height = (start_rect.height + dy).max(min_h);
                    } else if top_edge {
                        let new_h = (start_rect.height - dy).max(min_h);
                        nr.y = start_rect.y + (start_rect.height - new_h);
                        nr.height = new_h;
                    }
                    rw.configure_rect(nr);
                    state.place_space_window(&rw, (nr.x, nr.y));
                    state.needs_redraw = true;
                }
            }
        }
        return;
    }

    if state.overlays.locked {
        return;
    }

    if state.overlays.overview_active {
        if update_overview_drag_motion(state, pos, time) {
            mark_pointer_output_dirty(state, pos);
            return;
        }
        if !pointer_over_chrome_layer(state, pos) {
            if !state.animations.is_overview_animating() {
                update_overview_hover(state, pos);
            }
            if let Some(ptr) = state.seat.get_pointer() {
                if ptr.current_focus().is_some() {
                    ptr.motion(
                        state,
                        None,
                        &MotionEvent {
                            location: pos,
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    ptr.frame(state);
                }
            }
            mark_pointer_output_dirty(state, pos);
            return;
        }
        if !state.animations.is_overview_animating() && state.overlays.set_overview_hover(None) {
            state.needs_redraw = true;
        }
    } else if state.overlays.overview_drag.is_some() {
        if state.overlays.clear_overview_drag() {
            state.cursor_status = CursorImageStatus::default_named();
        }
        state.needs_redraw = true;
    }

    // Hover hit-test for active Snap Assist (Tiling Popup).
    if state.tiling.popup.is_some() {
        let px = pos.x.round() as i32;
        let py = pos.y.round() as i32;
        let mut changed = false;
        if let Some(popup) = &mut state.tiling.popup {
            let geom = compute_tiling_popup_geometry(popup.free_rect, popup.candidates.len());
            if let Some(idx) = geom.card_rects.iter().position(|r| r.contains_inclusive(px, py)) {
                if popup.selected_index != idx {
                    popup.selected_index = idx;
                    changed = true;
                }
            }
        }
        if changed {
            state.sync_tiling_overlays();
        }
        state.needs_redraw = true;
        return;
    }

    // Hover hit-test for active `Super+Z` Snap Layouts modal.
    if state.tiling.snap_layouts_modal.is_some() {
        let px = pos.x.round() as i32;
        let py = pos.y.round() as i32;
        let mut changed = false;
        if let Some(modal) = &mut state.tiling.snap_layouts_modal {
            let geom = compute_snap_layout_bar_geometry(modal.workarea, true);
            if let Some(&(li, zi, _)) = geom.zone_rects.iter().find(|(_, _, r)| r.contains_inclusive(px, py)) {
                if modal.selected_layout != li || modal.selected_zone != zi {
                    modal.selected_layout = li;
                    modal.selected_zone = zi;
                    changed = true;
                }
            }
        }
        if changed {
            state.sync_tiling_overlays();
        }
        state.needs_redraw = true;
        return;
    }

    match pointer_target_under(state, pos) {
        Some(PointerTarget::SsdChrome {
            window_id,
            hit,
            in_cluster,
        }) => {
            state.hovered_ssd_cluster = if in_cluster { Some(window_id) } else { None };
            state.hovered_ssd_button = match hit {
                SsdHit::Button(b) => Some((window_id, b)),
                _ => None,
            };
            state.was_on_ssd_chrome = true;
            state.cursor_status = CursorImageStatus::Named(ssd_hit_cursor(hit));
            if let Some(ptr) = state.seat.get_pointer() {
                ptr.motion(
                    state,
                    None,
                    &MotionEvent {
                        location: pos,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                ptr.frame(state);
            }
            state.needs_redraw = true;
        }
        other => {
            state.hovered_ssd_cluster = None;
            state.hovered_ssd_button = None;
            if std::mem::replace(&mut state.was_on_ssd_chrome, false) {
                state.cursor_status = CursorImageStatus::default_named();
            }
            let target = match other {
                Some(PointerTarget::Surface { surface, loc, .. }) => Some((surface, loc)),
                _ => None,
            };
            if let Some(ptr) = state.seat.get_pointer() {
                if let Some((surface, loc)) = target {
                    ptr.motion(
                        state,
                        Some((surface.clone(), loc)),
                        &MotionEvent {
                            location: pos,
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    if let Some(rel) = relative {
                        ptr.relative_motion(state, Some((surface.clone(), loc)), &rel);
                    }
                    ptr.frame(state);
                    maybe_activate_pointer_constraint(state, &surface, loc);
                } else {
                    ptr.motion(
                        state,
                        None,
                        &MotionEvent {
                            location: pos,
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    ptr.frame(state);
                }
            }
            mark_pointer_output_dirty(state, pos);
        }
    }
}

fn mark_pointer_output_dirty(
    state: &mut RingoState,
    pos: smithay::utils::Point<f64, smithay::utils::Logical>,
) {
    let cur_out = state
        .outputs
        .iter()
        .find(|o| {
            state
                .space
                .output_geometry(o)
                .is_some_and(|g| g.to_f64().contains(pos))
        })
        .map(|o| o.name());
    match cur_out {
        Some(name) => {
            state.mark_output_dirty(&name);
            if let Some(prev) = state.prev_pointer_output.replace(name.clone()) {
                if prev != name {
                    state.mark_output_dirty(&prev);
                }
            }
        }
        None => {
            state.needs_redraw = true;
        }
    }
}

struct InteractivePointerGrab {
    start_data: GrabStartData<RingoState>,
}

impl InteractivePointerGrab {
    fn new(location: Point<f64, Logical>) -> Self {
        Self {
            start_data: GrabStartData {
                focus: None,
                button: 0x110,
                location,
            },
        }
    }
}

impl PointerGrab<RingoState> for InteractivePointerGrab {
    fn motion(
        &mut self,
        data: &mut RingoState,
        handle: &mut PointerInnerHandle<'_, RingoState>,
        _focus: Option<(<RingoState as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
    }

    fn relative_motion(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _focus: Option<(<RingoState as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        _event: &RelativeMotionEvent,
    ) {
    }

    fn button(
        &mut self,
        data: &mut RingoState,
        handle: &mut PointerInnerHandle<'_, RingoState>,
        event: &ButtonEvent,
    ) {
        // Do not forward button events to clients while an interactive WM grab owns the pointer.
        if handle.current_pressed().is_empty() {
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }

    fn axis(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _details: AxisFrame,
    ) {
    }

    fn frame(&mut self, _data: &mut RingoState, _handle: &mut PointerInnerHandle<'_, RingoState>) {}

    fn gesture_swipe_begin(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &GestureSwipeBeginEvent,
    ) {
    }

    fn gesture_swipe_update(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &PointerGestureSwipeUpdateEvent,
    ) {
    }

    fn gesture_swipe_end(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &GestureSwipeEndEvent,
    ) {
    }

    fn gesture_pinch_begin(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &GesturePinchBeginEvent,
    ) {
    }

    fn gesture_pinch_update(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &PointerGesturePinchUpdateEvent,
    ) {
    }

    fn gesture_pinch_end(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &GesturePinchEndEvent,
    ) {
    }

    fn gesture_hold_begin(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &GestureHoldBeginEvent,
    ) {
    }

    fn gesture_hold_end(
        &mut self,
        _data: &mut RingoState,
        _handle: &mut PointerInnerHandle<'_, RingoState>,
        _event: &GestureHoldEndEvent,
    ) {
    }

    fn start_data(&self) -> &GrabStartData<RingoState> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut RingoState) {}
}

/// Installs a compositor pointer grab with `Focus::Clear` so `wl_pointer::leave`
/// terminates any client-side press/drag gesture when a WM move/resize starts.
pub(crate) fn begin_interactive_pointer_grab(state: &mut RingoState, pos: Point<f64, Logical>) {
    if let Some(ptr) = state.seat.get_pointer() {
        ptr.set_grab(
            state,
            InteractivePointerGrab::new(pos),
            SERIAL_COUNTER.next_serial(),
            PointerGrabFocus::Clear,
        );
    }
}

/// Releases Smithay's active `pressed_buttons` and pointer grab without delivering
/// a stray `wl_pointer::button(..., Released)` event to clients.
pub(crate) fn end_interactive_pointer_grab(
    state: &mut RingoState,
    button: Option<u32>,
    time: u32,
) {
    if let Some(ptr) = state.seat.get_pointer() {
        ptr.motion(
            state,
            None,
            &MotionEvent {
                location: state.pointer_location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        if let Some(btn) = button {
            ptr.button(
                state,
                &ButtonEvent {
                    button: btn,
                    state: ButtonState::Released,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            ptr.frame(state);
        }
        if ptr.is_grabbed() {
            ptr.unset_grab(state, SERIAL_COUNTER.next_serial(), time);
        }
    }
}

pub(crate) fn sync_pointer_focus_if_target_changed(state: &mut RingoState) {
    if state.overlays.locked
        || state.overlays.overview_drag.as_ref().is_some_and(|d| d.dragging)
        || state.interactive_grab.is_some()
        || state.tiling.popup.is_some()
        || state.tiling.snap_layouts_modal.is_some()
    {
        return;
    }
    if let Some(locked_surf) = pointer_has_active_lock(state) {
        if surface_location_and_bounds(state, &locked_surf).is_some() {
            return;
        }
        deactivate_active_pointer_constraint(state);
    }
    let pos = state.pointer_location;
    let next_target = if state.overlays.overview_active && !pointer_over_chrome_layer(state, pos) {
        None
    } else {
        match pointer_target_under(state, pos) {
            Some(PointerTarget::Surface { surface, loc, .. }) => Some((surface, loc)),
            _ => None,
        }
    };
    let Some(ptr) = state.seat.get_pointer() else {
        return;
    };
    let target_changed = match (&next_target, ptr.current_focus()) {
        (Some((surf, _)), cur) => cur.as_ref() != Some(surf),
        (None, Some(_)) => true,
        (None, None) => false,
    };
    if target_changed {
        let time = state.start_time.elapsed().as_millis() as u32;
        if let Some((surf, loc)) = next_target {
            ptr.motion(
                state,
                Some((surf.clone(), loc)),
                &MotionEvent {
                    location: pos,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            ptr.frame(state);
            maybe_activate_pointer_constraint(state, &surf, loc);
        } else {
            ptr.motion(
                state,
                None,
                &MotionEvent {
                    location: pos,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            ptr.frame(state);
        }
    }
}

fn handle_pointer_button<B: InputBackend>(state: &mut RingoState, event: B::PointerButtonEvent) {
    process_pointer_button(state, event.button_code(), event.state(), event.time_msec());
}

pub(crate) fn process_pointer_button(
    state: &mut RingoState,
    button: u32,
    btn_state: ButtonState,
    time: u32,
) {
    state.super_pressed_alone = false;

    if btn_state == ButtonState::Released {
        if button == 0x110 && state.overlays.overview_drag.is_some() {
            finish_overview_drag(state, state.pointer_location);
            return;
        }
        if let Some(grab) = state.interactive_grab.take() {
            match grab {
                InteractiveGrab::Move {
                    window_id,
                    origin_tiled_rect,
                    origin_monitor,
                    origin_workspace,
                    ..
                } => {
                    let moved_across_monitors = state
                        .windows
                        .iter()
                        .find(|w| w.id == window_id)
                        .and_then(|w| w.meta.lock().ok().map(|m| m.monitor.clone()))
                        .is_some_and(|cur_mon| !origin_monitor.is_empty() && cur_mon != origin_monitor);
                    state.finish_window_move_grab(
                        window_id,
                        origin_tiled_rect,
                        origin_monitor,
                        origin_workspace,
                    );
                    if moved_across_monitors {
                        state.reconcile_workspaces();
                    }
                }
                InteractiveGrab::Resize { .. } => {
                    state.finish_window_resize_grab();
                }
            }
            end_interactive_pointer_grab(state, Some(button), time);
            sync_pointer_focus_if_target_changed(state);
            return;
        }
    }

    if state.overlays.locked {
        state.cancel_mouse_gesture();
        return;
    }

    // Click handling for Snap Assist (Tiling Popup).
    if state.tiling.popup.is_some() {
        state.cancel_mouse_gesture();
        if btn_state == ButtonState::Pressed {
            let pos = state.pointer_location;
            let px = pos.x.round() as i32;
            let py = pos.y.round() as i32;
            let (free_rect, count) = state
                .tiling
                .popup
                .as_ref()
                .map(|p| (p.free_rect, p.candidates.len()))
                .unwrap();
            let geom = compute_tiling_popup_geometry(free_rect, count);
            if button == 0x110 {
                if let Some(idx) = geom.card_rects.iter().position(|r| r.contains_inclusive(px, py)) {
                    let mods = state
                        .seat
                        .get_keyboard()
                        .map(|k| k.modifier_state())
                        .unwrap_or_default();
                    state.confirm_tiling_popup(Some(idx), mods.shift, mods.alt);
                    return;
                }
            }
            // Clicking outside (or right/middle click) closes the Snap Assist popup cleanly.
            state.dismiss_tiling_modals();
        }
        return;
    }

    // Click handling for `Super+Z` Snap Layouts modal.
    if state.tiling.snap_layouts_modal.is_some() {
        state.cancel_mouse_gesture();
        if btn_state == ButtonState::Pressed {
            let pos = state.pointer_location;
            let px = pos.x.round() as i32;
            let py = pos.y.round() as i32;
            let wa = state.tiling.snap_layouts_modal.as_ref().unwrap().workarea;
            let geom = compute_snap_layout_bar_geometry(wa, true);
            if button == 0x110 {
                if let Some(&(li, zi, _)) = geom.zone_rects.iter().find(|(_, _, r)| r.contains_inclusive(px, py)) {
                    if let Some(modal) = &mut state.tiling.snap_layouts_modal {
                        modal.selected_layout = li;
                        modal.selected_zone = zi;
                    }
                    state.confirm_snap_layouts_modal();
                    return;
                }
            }
            state.dismiss_tiling_modals();
        }
        return;
    }

    if pointer_has_active_lock(state).is_some() {
        state.cancel_mouse_gesture();
        let button_serial = SERIAL_COUNTER.next_serial();
        if let Some(ptr) = state.seat.get_pointer() {
            ptr.button(
                state,
                &ButtonEvent {
                    button,
                    state: btn_state,
                    serial: button_serial,
                    time,
                },
            );
            ptr.frame(state);
        }
        return;
    }

    if btn_state == ButtonState::Pressed {
        if let Some(prev_mg) = state.mouse_gesture.take() {
            let was_active = prev_mg.recognizer.is_active() || prev_mg.wheel_triggered;
            state.cancel_mouse_gesture();
            if was_active {
                return;
            }
            deliver_pointer_button_normal(state, prev_mg.button, ButtonState::Pressed, prev_mg.press_time);
        } else {
            state.reload_gestures_if_changed();
            let pos = state.pointer_location;
            let mods = state
                .seat
                .get_keyboard()
                .map(|k| k.modifier_state())
                .unwrap_or_default();
            let mg_cfg = state.gestures.config().mouse.clone();
            let trigger_matches = mg_cfg.enabled
                && button == mg_cfg.trigger_button.evdev_code()
                && !state.overlays.overview_active
                && !input_shortcuts_inhibited(state)
                && mg_cfg.trigger_modifier.matches(mods.ctrl, mods.alt, mods.logo);
            if trigger_matches {
                let on_chrome = pointer_over_chrome_layer(state, pos)
                    || matches!(pointer_target_under(state, pos), Some(PointerTarget::SsdChrome { .. }));
                if !on_chrome {
                    state.mouse_gesture = Some(ActiveMouseGesture {
                        button,
                        press_time: time,
                        recognizer: StrokeRecognizer::new(
                            (pos.x, pos.y),
                            mg_cfg.clamped_threshold_px(),
                        ),
                        wheel_triggered: false,
                    });
                    state.mouse_gesture_wheel_v120 = 0.0;
                    state.mouse_gesture_wheel_px = 0.0;
                    state.mouse_gesture_wheel_last = None;
                    return;
                }
            }
        }
    } else if btn_state == ButtonState::Released
        && state.mouse_gesture.as_ref().is_some_and(|mg| mg.button == button)
    {
        let mg = state.mouse_gesture.take().unwrap();
        state.mouse_gesture_wheel_v120 = 0.0;
        state.mouse_gesture_wheel_px = 0.0;
        state.mouse_gesture_wheel_last = None;
        if state.overlays.mouse_gesture.take().is_some() {
            state.overlays.bump();
            state.overlays.clear_cache_if_idle();
            state.needs_redraw = true;
        }
        if !mg.recognizer.is_active() && !mg.wheel_triggered {
            deliver_pointer_button_normal(state, button, ButtonState::Pressed, mg.press_time);
            deliver_pointer_button_normal(state, button, ButtonState::Released, time);
        } else if mg.recognizer.is_active() && !mg.wheel_triggered {
            let pattern = mg.recognizer.pattern();
            let mg_cfg = state.gestures.config().mouse.clone();
            if let Some(binding) = mg_cfg.match_stroke(&pattern) {
                let arrows = mg.recognizer.arrows();
                execute_gesture_action(
                    state,
                    &binding,
                    &arrows,
                    mg_cfg.show_osd,
                    "input-mouse-symbolic",
                );
            }
        }
        return;
    }

    deliver_pointer_button_normal(state, button, btn_state, time);
}

fn deliver_pointer_button_normal(
    state: &mut RingoState,
    button: u32,
    btn_state: ButtonState,
    time: u32,
) {

    if btn_state == ButtonState::Pressed {
        let pos = state.pointer_location;
        if state.overlays.overview_active {
            if button == 0x110 {
                if !pointer_over_chrome_layer(state, pos) && handle_overview_press(state, pos) {
                    return;
                }
            } else if state.overlays.overview_drag.is_some() {
                if state.overlays.clear_overview_drag() {
                    state.cursor_status = CursorImageStatus::default_named();
                }
                state.needs_redraw = true;
                return;
            }
        }
        let ptarget = pointer_target_under(state, pos);
        if let Some(PointerTarget::SsdChrome { window_id, hit, .. }) = ptarget {
            state.dismiss_open_popups(None);
            if state.has_dismissable_chrome_overlay() {
                state.emit_event(CompositorEvent::DismissChromeOverlays);
            }
            if button == 0x110 {
                match hit {
                    SsdHit::Button(SsdButton::Close) => {
                        state.last_titlebar_click = None;
                        state.apply_ipc_command(CompositorCommand::CloseWindow(window_id));
                    }
                    SsdHit::Button(SsdButton::Minimize) => {
                        state.last_titlebar_click = None;
                        state.minimize_window(window_id);
                    }
                    SsdHit::Button(SsdButton::Maximize) => {
                        state.last_titlebar_click = None;
                        let is_max = state
                            .windows
                            .iter()
                            .find(|w| w.id == window_id)
                            .and_then(|w| w.meta.lock().ok().map(|m| m.tiled == TiledState::Maximized))
                            .unwrap_or(false);
                        let next = if is_max {
                            TiledState::None
                        } else {
                            TiledState::Maximized
                        };
                        state.apply_tile_state(window_id, next);
                    }
                    SsdHit::Titlebar => {
                        let now = Instant::now();
                        let is_double = state
                            .last_titlebar_click
                            .is_some_and(|(prev_id, at)| {
                                prev_id == window_id
                                    && now.saturating_duration_since(at).as_millis() <= 400
                            });
                        if is_double {
                            state.last_titlebar_click = None;
                            let is_max = state
                                .windows
                                .iter()
                                .find(|w| w.id == window_id)
                                .and_then(|w| {
                                    w.meta.lock().ok().map(|m| m.tiled == TiledState::Maximized)
                                })
                                .unwrap_or(false);
                            let next = if is_max {
                                TiledState::None
                            } else {
                                TiledState::Maximized
                            };
                            state.apply_tile_state(window_id, next);
                        } else {
                            state.last_titlebar_click = Some((window_id, now));
                            state.start_window_move_grab(window_id, pos);
                        }
                    }
                    SsdHit::Resize {
                        left,
                        right,
                        top,
                        bottom,
                    } => {
                        state.last_titlebar_click = None;
                        state.start_window_resize_grab(window_id, pos, left, right, top, bottom);
                    }
                }
            } else if button == 0x111 {
                let logo_held = state
                    .seat
                    .get_keyboard()
                    .map(|k| k.modifier_state().logo)
                    .unwrap_or(false);
                if logo_held && !input_shortcuts_inhibited(state) {
                    let rect = state
                        .windows
                        .iter()
                        .find(|w| w.id == window_id)
                        .and_then(|w| w.meta.lock().ok().map(|m| m.last_rect))
                        .unwrap_or_default();
                    let left_edge = pos.x < rect.x as f64 + rect.width as f64 * 0.5;
                    let top_edge = pos.y < rect.y as f64 + rect.height as f64 * 0.5;
                    state.start_window_resize_grab(
                        window_id,
                        pos,
                        left_edge,
                        !left_edge,
                        top_edge,
                        !top_edge,
                    );
                } else {
                    state.focus_window(window_id);
                }
            }
            return;
        }
        state.last_titlebar_click = None;
        let hit = match ptarget {
            Some(PointerTarget::Surface {
                surface,
                loc,
                window_id,
                kb_focusable,
            }) => Some((surface, loc, window_id, kb_focusable)),
            _ => None,
        };
        let clicked_root = hit.as_ref().map(|(s, _, _, _)| {
            let mut root = s.clone();
            while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
                root = parent;
            }
            root
        });
        state.dismiss_open_popups(clicked_root.as_ref());

        let clicked_top_or_overlay = clicked_root.as_ref().is_some_and(|root| {
            use smithay::wayland::shell::wlr_layer::Layer;
            state.popups.find_popup(root).is_some()
                || state.layer_surfaces.iter().any(|(_, ls, _)| {
                    ls.wl_surface() == root && matches!(ls.layer(), Layer::Overlay | Layer::Top)
                })
        });
        if !clicked_top_or_overlay && state.has_dismissable_chrome_overlay() {
            state.emit_event(CompositorEvent::DismissChromeOverlays);
        }

        let press_target = hit.as_ref().map(|(s, loc, _, _)| (s.clone(), *loc));

        if let Some((surf, _, maybe_win_id, kb_focusable)) = hit {
            if let Some(id) = maybe_win_id {
                let logo_held = state
                    .seat
                    .get_keyboard()
                    .map(|k| k.modifier_state().logo)
                    .unwrap_or(false);
                if logo_held && !input_shortcuts_inhibited(state) && (button == 0x110 || button == 0x111) {
                    if button == 0x110 {
                        state.start_window_move_grab(id, pos);
                    } else {
                        // Quadrant-aware Super+RMB resize (left/right + top/bottom edge).
                        let rect = state
                            .windows
                            .iter()
                            .find(|w| w.id == id)
                            .and_then(|w| w.meta.lock().ok().map(|m| m.last_rect))
                            .unwrap_or_default();
                        let left_edge = pos.x < rect.x as f64 + rect.width as f64 * 0.5;
                        let top_edge = pos.y < rect.y as f64 + rect.height as f64 * 0.5;
                        state.start_window_resize_grab(id, pos, left_edge, !left_edge, top_edge, !top_edge);
                    }
                    return;
                }
                state.focus_window(id);
            } else if kb_focusable {
                // Transfer keyboard focus to interactive LayerSurface (Polkit, Notch, Dialogs).
                if let Some(kb) = state.seat.get_keyboard() {
                    kb.set_focus(
                        state,
                        Some(crate::protocols::KeyboardFocusTarget::Wayland(surf)),
                        SERIAL_COUNTER.next_serial(),
                    );
                }
            }
        }

        // Synchronize pointer focus before delivering the button press when a click lands
        // without prior pointer motion (e.g. stationary click after a window closed or raised).
        if let Some(ptr) = state.seat.get_pointer() {
            let need_sync = match (&press_target, ptr.current_focus()) {
                (Some((surf, _)), cur) => cur.as_ref() != Some(surf),
                (None, Some(_)) => true,
                (None, None) => false,
            };
            if need_sync {
                if let Some((surf, loc)) = press_target {
                    ptr.motion(
                        state,
                        Some((surf.clone(), loc)),
                        &MotionEvent {
                            location: pos,
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    maybe_activate_pointer_constraint(state, &surf, loc);
                } else {
                    ptr.motion(
                        state,
                        None,
                        &MotionEvent {
                            location: pos,
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                }
            }
        }
    }

    let button_serial = SERIAL_COUNTER.next_serial();
    if let Some(ptr) = state.seat.get_pointer() {
        ptr.button(
            state,
            &ButtonEvent {
                button,
                state: btn_state,
                serial: button_serial,
                time,
            },
        );
        ptr.frame(state);
    }
}

pub(crate) fn accumulate_workspace_scroll_step(
    accum_v120: &mut f64,
    accum_px: &mut f64,
    last_time: &mut Option<Instant>,
    now: Instant,
    is_wheel_v120: bool,
    is_stop: bool,
    delta: f64,
) -> Option<i32> {
    if is_stop {
        *accum_v120 = 0.0;
        *accum_px = 0.0;
        *last_time = None;
        return None;
    }
    if last_time.is_some_and(|t| now.saturating_duration_since(t) > Duration::from_millis(250)) {
        *accum_v120 = 0.0;
        *accum_px = 0.0;
    }
    *last_time = Some(now);

    if is_wheel_v120 {
        *accum_px = 0.0;
        if (*accum_v120 > 0.0 && delta < 0.0) || (*accum_v120 < 0.0 && delta > 0.0) {
            *accum_v120 = 0.0;
        }
        *accum_v120 += delta;
        if accum_v120.abs() >= 120.0 {
            let step = if *accum_v120 > 0.0 { 1 } else { -1 };
            *accum_v120 = 0.0;
            return Some(step);
        }
    } else {
        *accum_v120 = 0.0;
        if (*accum_px > 0.0 && delta < 0.0) || (*accum_px < 0.0 && delta > 0.0) {
            *accum_px = 0.0;
        }
        *accum_px += delta;
        if accum_px.abs() >= 40.0 {
            let step = if *accum_px > 0.0 { 1 } else { -1 };
            *accum_px = 0.0;
            return Some(step);
        }
    }
    None
}

pub(crate) const LEFT_EDGE_OUTER_TRIGGER_PX: f64 = 28.0;
pub(crate) const LEFT_EDGE_INNER_TRIGGER_PX: f64 = 28.0;
pub(crate) const LEFT_EDGE_TOP_EXCLUSION_PX: f64 = 28.0;

pub(crate) fn is_pointer_at_left_edge(outputs: &[RectI32], pos: (f64, f64)) -> bool {
    let (px, py) = pos;
    if !px.is_finite() || !py.is_finite() {
        return false;
    }
    for &rect in outputs {
        if rect.width <= 0 || rect.height <= 0 {
            continue;
        }
        let x0 = rect.x as f64;
        let x1 = rect.x2() as f64;
        let y0 = rect.y as f64;
        let y1 = rect.y2() as f64;
        if px < x0 || px >= x1 || py < y0 + LEFT_EDGE_TOP_EXCLUSION_PX || py >= y1 {
            continue;
        }
        let has_left_neighbor = outputs.iter().any(|&other| {
            other != rect
                && other.width > 0
                && other.height > 0
                && other.x2() <= rect.x
                && (rect.x - other.x2()) <= 16
                && py >= other.y as f64
                && py < other.y2() as f64
        });
        let trigger_w = if has_left_neighbor {
            LEFT_EDGE_INNER_TRIGGER_PX
        } else {
            LEFT_EDGE_OUTER_TRIGGER_PX
        };
        if px < x0 + trigger_w {
            return true;
        }
    }
    false
}

fn handle_pointer_axis<B: InputBackend>(state: &mut RingoState, event: B::PointerAxisEvent) {
    let source = event.source();
    let h_opt = event.amount(Axis::Horizontal);
    let v_opt = event.amount(Axis::Vertical);
    let h120_opt = if source == AxisSource::Wheel {
        event.amount_v120(Axis::Horizontal)
    } else {
        None
    };
    let v120_opt = if source == AxisSource::Wheel {
        event.amount_v120(Axis::Vertical)
    } else {
        None
    };
    process_pointer_axis_values(
        state,
        source,
        event.time_msec(),
        h_opt,
        v_opt,
        h120_opt,
        v120_opt,
    );
}

fn extract_axis_scroll_input(
    source: AxisSource,
    primary_opt: Option<f64>,
    secondary_opt: Option<f64>,
    primary_v120_opt: Option<f64>,
    secondary_v120_opt: Option<f64>,
    use_both_axes: bool,
) -> (bool, bool, f64) {
    let pick = |a: Option<f64>, b: Option<f64>| -> Option<f64> {
        let a = a.filter(|&d| d != 0.0);
        let b = if use_both_axes {
            b.filter(|&d| d != 0.0)
        } else {
            None
        };
        match (a, b) {
            (Some(x), Some(y)) => Some(if x.abs() > y.abs() { x } else { y }),
            (Some(x), None) => Some(x),
            (None, Some(y)) => Some(y),
            (None, None) => None,
        }
    };
    let wheel_delta = pick(primary_v120_opt, secondary_v120_opt);
    let px_delta = pick(primary_opt, secondary_opt);
    let is_stop = source == AxisSource::Finger
        && wheel_delta.is_none()
        && px_delta.is_none()
        && (primary_opt == Some(0.0) || (use_both_axes && secondary_opt == Some(0.0)));
    if let Some(d) = wheel_delta {
        (true, is_stop, d)
    } else if let Some(d) = px_delta {
        (false, is_stop, d)
    } else {
        (false, is_stop, 0.0)
    }
}

pub(crate) fn process_pointer_axis_values(
    state: &mut RingoState,
    source: AxisSource,
    time_msec: u32,
    h_opt: Option<f64>,
    v_opt: Option<f64>,
    h120_opt: Option<f64>,
    v120_opt: Option<f64>,
) {
    if state.mouse_gesture.is_some() && !state.overlays.locked && !input_shortcuts_inhibited(state) {
        let mg_cfg = state.gestures.config().mouse.clone();
        if mg_cfg.has_wheel_binding() {
            let (is_v120, is_stop, delta) =
                extract_axis_scroll_input(source, v_opt, None, v120_opt, None, false);
            if is_stop || delta != 0.0 {
                if let Some(mg) = state.mouse_gesture.as_mut() {
                    mg.wheel_triggered = true;
                }
                if state.overlays.mouse_gesture.take().is_some() {
                    state.overlays.bump();
                    state.overlays.clear_cache_if_idle();
                    state.needs_redraw = true;
                }
                if let Some(step) = accumulate_workspace_scroll_step(
                    &mut state.mouse_gesture_wheel_v120,
                    &mut state.mouse_gesture_wheel_px,
                    &mut state.mouse_gesture_wheel_last,
                    Instant::now(),
                    is_v120,
                    is_stop,
                    delta,
                ) {
                    let (binding, title) = if step < 0 {
                        (&mg_cfg.wheel_up, "トリガー + 上スクロール")
                    } else {
                        (&mg_cfg.wheel_down, "トリガー + 下スクロール")
                    };
                    if !binding.is_none() {
                        execute_gesture_action(
                            state,
                            binding,
                            title,
                            mg_cfg.show_osd,
                            "input-mouse-symbolic",
                        );
                    }
                }
            }
            return;
        }
    }

    // Super + scroll (horizontal or vertical) steps the workspace strip strictly 1 screen per scroll.
    let logo_held = state
        .seat
        .get_keyboard()
        .map(|k| k.modifier_state().logo)
        .unwrap_or(false);
    if logo_held && !input_shortcuts_inhibited(state) {
        state.super_pressed_alone = false;
        let now = Instant::now();
        let (is_v120, is_stop, delta) =
            extract_axis_scroll_input(source, h_opt, v_opt, h120_opt, v120_opt, true);
        if is_stop || delta != 0.0 {
            if let Some(step) = accumulate_workspace_scroll_step(
                &mut state.wheel_ws_accum_v120,
                &mut state.wheel_ws_accum_px,
                &mut state.wheel_ws_last,
                now,
                is_v120,
                is_stop,
                delta,
            ) {
                state.apply_ipc_command(CompositorCommand::StepWorkspace(step));
            }
        }
        return;
    }

    if !state.overlays.locked
        && !input_shortcuts_inhibited(state)
        && state.interactive_grab.is_none()
    {
        let now = Instant::now();
        let output_rects = state.ordered_output_rects();
        // When the GTK4 left workspace scroll bar ("ringo-glass-left-bar") is actively mapped
        // on the pointer's non-fullscreen output, it handles axis events itself via IPC;
        // skip the compositor fallback here so scrolling does not double-step rows.
        let left_bar_active_on_ptr = state.outputs.iter().any(|out| {
                state
                    .space
                    .output_geometry(out)
                    .is_some_and(|geo| geo.to_f64().contains(state.pointer_location))
                    && !output_has_fullscreen_window(state, out)
                    && state.layer_surfaces.iter().any(|(o, ls, ns)| {
                        o == out
                            && ns == "ringo-glass-left-bar"
                            && state
                                .layer_has_buffer
                                .contains(&crate::render::wl_surface_key(ls.wl_surface()))
                    })
            });
        if !left_bar_active_on_ptr
            && is_pointer_at_left_edge(
                &output_rects,
                (state.pointer_location.x, state.pointer_location.y),
            )
        {
            let (is_v120, is_stop, delta) =
                extract_axis_scroll_input(source, v_opt, None, v120_opt, None, false);
            if is_stop || delta != 0.0 {
                if let Some(step) = accumulate_workspace_scroll_step(
                    &mut state.left_edge_ws_accum_v120,
                    &mut state.left_edge_ws_accum_px,
                    &mut state.left_edge_ws_last,
                    now,
                    is_v120,
                    is_stop,
                    delta,
                ) {
                    state.apply_ipc_command(CompositorCommand::StepWorkspaceRow(step));
                }
            }
            if state.workspaces.row_count() > 1 || state.overlays.overview_active {
                return;
            }
        }
    }

    let mut frame = AxisFrame::new(time_msec).source(source);
    if let Some(h) = h_opt {
        if h != 0.0 {
            frame = frame.value(Axis::Horizontal, h);
        } else if source == AxisSource::Finger {
            frame = frame.stop(Axis::Horizontal);
        }
    }
    if let Some(v) = v_opt {
        if v != 0.0 {
            frame = frame.value(Axis::Vertical, v);
        } else if source == AxisSource::Finger {
            frame = frame.stop(Axis::Vertical);
        }
    }
    // Smithay libinput emits `amount_v120` for AxisSource::Wheel (NOT Finger).
    if source == AxisSource::Wheel {
        if let Some(d) = h120_opt {
            if d != 0.0 {
                frame = frame.v120(Axis::Horizontal, d.round() as i32);
            }
        }
        if let Some(d) = v120_opt {
            if d != 0.0 {
                frame = frame.v120(Axis::Vertical, d.round() as i32);
            }
        }
    }
    if let Some(ptr) = state.seat.get_pointer() {
        ptr.axis(state, frame);
        ptr.frame(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_ringo_keybindings() {
        let mut super_mod = ModifiersState::default();
        super_mod.logo = true;
        // Core Omarchy bindings
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_space)), KeyAction::LaunchSpotlight);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_Return)), KeyAction::LaunchCommand("ringo-terminal".to_string()));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_k)), KeyAction::ShowKeybindings { tmux_only: false });
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_Escape)), KeyAction::ShowSystemMenu);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_w)), KeyAction::CloseFocused);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_q)), KeyAction::CloseFocused);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_f)), KeyAction::ToggleFullscreenSpace);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_t)), KeyAction::ToggleFloatingTiling);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_j)), KeyAction::ToggleWindowSplit);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_l)), KeyAction::ToggleTilingWindowMode);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_o)), KeyAction::PopWindowOut);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_m)), KeyAction::MinimizeFocused);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_s)), KeyAction::ToggleScratchpad);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_d)), KeyAction::ToggleShowDesktop);
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_z)), KeyAction::TileAction(TileAction::OpenSnapLayouts));
        // Arrow focus & workspaces 1..10
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_Left)), KeyAction::FocusDirection(Direction::West));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_Right)), KeyAction::FocusDirection(Direction::East));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_Up)), KeyAction::FocusDirection(Direction::North));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_Down)), KeyAction::FocusDirection(Direction::South));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_KP_7)), KeyAction::TileAction(TileAction::TopLeft));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_KP_0)), KeyAction::TileAction(TileAction::Restore));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_1)), KeyAction::SwitchWorkspace(0));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_0)), KeyAction::SwitchWorkspace(9));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_Tab)), KeyAction::StepWorkspace(1));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_minus)), KeyAction::ResizeFocused(-100, 0));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_asciicircum)), KeyAction::ResizeFocused(100, 0));
        assert_eq!(match_keybinding(super_mod, Keysym::new(keysyms::KEY_comma)), KeyAction::NotificationDismissLatest);

        // Super + Shift (applications & swap/snap & move workspace)
        let mut super_shift = super_mod;
        super_shift.shift = true;
        assert_eq!(match_keybinding(super_shift, Keysym::new(keysyms::KEY_b)), KeyAction::LaunchCommand("flatpak run com.google.Chrome".to_string()));
        assert_eq!(match_keybinding(super_shift, Keysym::new(keysyms::KEY_f)), KeyAction::LaunchCommand("files-rs".to_string()));
        assert_eq!(match_keybinding(super_shift, Keysym::new(keysyms::KEY_m)), KeyAction::LaunchCommand("cliamp-music".to_string()));
        assert_eq!(match_keybinding(super_shift, Keysym::new(keysyms::KEY_Left)), KeyAction::SwapOrSnap(Direction::West));
        assert_eq!(match_keybinding(super_shift, Keysym::new(keysyms::KEY_comma)), KeyAction::NotificationDismissAll);
        assert_eq!(match_keybinding(super_shift, Keysym::new(keysyms::KEY_BackSpace)), KeyAction::ToggleWindowGaps);
        // Shift + number with raw_sym (JIS & US parity)
        assert_eq!(
            match_keybinding_with_raw(super_shift, Keysym::new(keysyms::KEY_exclam), Some(Keysym::new(keysyms::KEY_1))),
            KeyAction::MoveFocusedToWorkspace { index: 0, follow: true }
        );
        assert_eq!(
            match_keybinding_with_raw(super_shift, Keysym::new(keysyms::KEY_0), Some(Keysym::new(keysyms::KEY_0))),
            KeyAction::MoveFocusedToWorkspace { index: 9, follow: true }
        );

        // Super + Ctrl (system/panels/lock/clipboard)
        let mut ctrl_super = super_mod;
        ctrl_super.ctrl = true;
        assert_eq!(match_keybinding(ctrl_super, Keysym::new(keysyms::KEY_l)), KeyAction::LockScreen);
        assert_eq!(match_keybinding(ctrl_super, Keysym::new(keysyms::KEY_v)), KeyAction::ShowClipboardManager);
        assert_eq!(match_keybinding(ctrl_super, Keysym::new(keysyms::KEY_o)), KeyAction::ToggleControlCenter);
        assert_eq!(match_keybinding(ctrl_super, Keysym::new(keysyms::KEY_f)), KeyAction::ToggleFullscreenSpace);
        assert_eq!(match_keybinding(ctrl_super, Keysym::new(keysyms::KEY_Tab)), KeyAction::SwitchFormerWorkspace);
        assert_eq!(match_keybinding(ctrl_super, Keysym::new(keysyms::KEY_s)), KeyAction::LaunchCommand("airdrop".to_string()));

        // Super + Alt (tiling halves, tmux, app grid, force quit, scratchpad)
        let mut super_alt = super_mod;
        super_alt.alt = true;
        assert_eq!(
            match_keybinding(super_alt, Keysym::new(keysyms::KEY_space)),
            KeyAction::LaunchCommand("nix-spotlight --all-apps".to_string())
        );
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_Escape)), KeyAction::ShowForceQuit);
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_k)), KeyAction::ShowKeybindings { tmux_only: true });
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_f)), KeyAction::Tile(TiledState::Maximized));
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_Left)), KeyAction::TileAction(TileAction::LeftHalf));
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_Right)), KeyAction::TileAction(TileAction::RightHalf));
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_Up)), KeyAction::TileAction(TileAction::TopHalf));
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_Down)), KeyAction::TileAction(TileAction::BottomHalf));
        assert_eq!(match_keybinding(super_alt, Keysym::new(keysyms::KEY_s)), KeyAction::MoveFocusedToScratchpad);

        // Super + Shift + Ctrl (move to monitor, appearance toggle)
        let mut super_shift_ctrl = super_shift;
        super_shift_ctrl.ctrl = true;
        assert_eq!(match_keybinding(super_shift_ctrl, Keysym::new(keysyms::KEY_space)), KeyAction::ToggleAppearanceMode);
        assert_eq!(match_keybinding(super_shift_ctrl, Keysym::new(keysyms::KEY_Right)), KeyAction::MoveFocusedToMonitor(Direction::East));

        // Super + Ctrl + Alt (DND, time OSD, notification center)
        let mut super_ctrl_alt = ctrl_super;
        super_ctrl_alt.alt = true;
        assert_eq!(match_keybinding(super_ctrl_alt, Keysym::new(keysyms::KEY_comma)), KeyAction::ToggleDnd);
        assert_eq!(match_keybinding(super_ctrl_alt, Keysym::new(keysyms::KEY_t)), KeyAction::ShowTimeOsd);
        assert_eq!(match_keybinding(super_ctrl_alt, Keysym::new(keysyms::KEY_w)), KeyAction::ToggleNotificationCenter);

        // Ctrl + Alt (VT switch, close all, monitor focus)
        let mut ctrl_alt = ModifiersState::default();
        ctrl_alt.ctrl = true;
        ctrl_alt.alt = true;
        assert_eq!(match_keybinding(ctrl_alt, Keysym::new(keysyms::KEY_F2)), KeyAction::VtSwitch(2));
        assert_eq!(match_keybinding(ctrl_alt, Keysym::new(keysyms::KEY_Delete)), KeyAction::CloseAllWindows);
        assert_eq!(match_keybinding(ctrl_alt, Keysym::new(keysyms::KEY_Tab)), KeyAction::FocusMonitorDelta(1));

        // Alt + Tab window switcher & Alt + F4 close
        let mut alt_only = ModifiersState::default();
        alt_only.alt = true;
        assert_eq!(match_keybinding(alt_only, Keysym::new(keysyms::KEY_Tab)), KeyAction::SwitcherStep(1));
        assert_eq!(match_keybinding(alt_only, Keysym::new(keysyms::KEY_F4)), KeyAction::CloseFocused);
    }

    #[test]
    fn all_builtin_shortcuts_map_to_actions_and_overrides_apply() {
        for def in BUILTIN_SHORTCUTS {
            assert!(
                action_from_builtin_id(def.id, def.default_command).is_some(),
                "missing KeyAction mapping for builtin id: {}",
                def.id
            );
        }

        let mut cfg = KeybindingsConfig::default();
        cfg.set_bindings("lock_screen", vec!["<Super><Alt>q".to_string()]);
        cfg.set_bindings("toggle_scratchpad", vec![]);
        cfg.set_command("open_terminal", "alacritty".to_string());
        cfg.add_custom(
            "Custom Test".to_string(),
            "notify-send hi".to_string(),
            vec!["<Super><Alt>r".to_string()],
        );
        let rt = KeybindingsRuntime::from_config(cfg);

        let mut super_ctrl = ModifiersState::default();
        super_ctrl.logo = true;
        super_ctrl.ctrl = true;
        assert_eq!(rt.match_key(super_ctrl, Keysym::new(keysyms::KEY_l), None), KeyAction::None);

        let mut super_alt = ModifiersState::default();
        super_alt.logo = true;
        super_alt.alt = true;
        assert_eq!(rt.match_key(super_alt, Keysym::new(keysyms::KEY_q), None), KeyAction::LockScreen);
        assert_eq!(
            rt.match_key(super_alt, Keysym::new(keysyms::KEY_r), None),
            KeyAction::LaunchCommand("notify-send hi".to_string())
        );

        let mut super_only = ModifiersState::default();
        super_only.logo = true;
        assert_eq!(rt.match_key(super_only, Keysym::new(keysyms::KEY_s), None), KeyAction::None);
        assert_eq!(
            rt.match_key(super_only, Keysym::new(keysyms::KEY_Return), None),
            KeyAction::LaunchCommand("alacritty".to_string())
        );
    }

    #[test]
    fn parses_gnome_tiling_accelerators() {
        let mut settings = TilingSettings::default();
        settings.key_center_window = vec!["<Control><Super>c".into()];
        let mut mods = ModifiersState::default();
        mods.logo = true;
        mods.ctrl = true;
        assert_eq!(
            match_tiling_keybinding(mods, Keysym::new(keysyms::KEY_c), &settings),
            Some(TileAction::Center)
        );
        // Super + Left alone must NOT match default tiling (reserved for Omarchy FocusDirection).
        let mut super_only = ModifiersState::default();
        super_only.logo = true;
        assert_eq!(
            match_tiling_keybinding(super_only, Keysym::new(keysyms::KEY_Left), &settings),
            None
        );
        // Super + Alt + Left matches default tiling LeftHalf.
        let mut super_alt = super_only;
        super_alt.alt = true;
        assert_eq!(
            match_tiling_keybinding(super_alt, Keysym::new(keysyms::KEY_Left), &settings),
            Some(TileAction::LeftHalf)
        );
    }

    #[test]
    fn dock_edge_detection_tracks_dual_and_l_shaped_monitors() {
        let dual = vec![
            ("HDMI-A-1".to_string(), RectI32::new(0, 0, 1920, 1080)),
            ("DP-2".to_string(), RectI32::new(1920, 0, 1920, 1080)),
        ];
        assert_eq!(
            dock_edge_monitor_for_pointer(&dual, (960.0, 1075.9)),
            None
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&dual, (960.0, 1076.0)).as_deref(),
            Some("HDMI-A-1")
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&dual, (1919.0, 1079.0)).as_deref(),
            Some("HDMI-A-1")
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&dual, (1920.0, 1079.0)).as_deref(),
            Some("DP-2")
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&dual, (3839.0, 1080.0)).as_deref(),
            Some("DP-2")
        );

        let l_shaped = vec![
            ("LEFT".to_string(), RectI32::new(0, 0, 1080, 1920)),
            ("RIGHT".to_string(), RectI32::new(1080, 400, 1920, 1080)),
        ];
        // Right monitor bottom edge is y = 1480; left monitor has no edge trigger there.
        assert_eq!(
            dock_edge_monitor_for_pointer(&l_shaped, (500.0, 1479.0)),
            None
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&l_shaped, (2000.0, 1476.0)).as_deref(),
            Some("RIGHT")
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&l_shaped, (2000.0, 1480.0)).as_deref(),
            Some("RIGHT")
        );
        // Left monitor bottom edge is y = 1920.
        assert_eq!(
            dock_edge_monitor_for_pointer(&l_shaped, (500.0, 1916.0)).as_deref(),
            Some("LEFT")
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&l_shaped, (500.0, 1920.0)).as_deref(),
            Some("LEFT")
        );
        assert_eq!(
            dock_edge_monitor_for_pointer(&l_shaped, (1080.0, 1919.0)),
            None
        );
    }

    #[test]
    fn workspace_scroll_accumulator_emits_one_step_per_scroll() {
        let mut v120 = 0.0;
        let mut px = 0.0;
        let mut last = None;
        let t0 = Instant::now();

        // Sub-detent high-res wheel ticks accumulate until 120.
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0, true, false, 60.0), None);
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(20), true, false, 60.0), Some(1));
        assert_eq!(v120, 0.0);

        // Single notch >= 120 emits strictly 1 step (no double-step even if > 240).
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(40), true, false, -240.0), Some(-1));
        assert_eq!(v120, 0.0);

        // Continuous pixel scroll accumulates to 40px and resets on finger stop or timeout.
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(60), false, false, 25.0), None);
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(80), false, true, 0.0), None);
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(100), false, false, 25.0), None);
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(120), false, false, 20.0), Some(1));

        // Direction reversal resets stale accumulator.
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(140), false, false, 30.0), None);
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(150), false, false, -30.0), None);
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(160), false, false, -15.0), Some(-1));

        // Idle timeout (> 250ms) resets stale accumulator.
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(170), false, false, 35.0), None);
        assert_eq!(accumulate_workspace_scroll_step(&mut v120, &mut px, &mut last, t0 + Duration::from_millis(500), false, false, 15.0), None);
    }

    #[test]
    fn parses_wpctl_volume_and_builds_volume_bar_osd() {
        assert_eq!(parse_wpctl_volume_output("Volume: 0.40\n"), Some((0.40, false)));
        assert_eq!(parse_wpctl_volume_output("Volume: 0.65 [MUTED]\n"), Some((0.65, true)));
        assert_eq!(parse_wpctl_volume_output("Volume: 1.50\n"), Some((1.50, false)));
        assert_eq!(parse_wpctl_volume_output("Volume: 2.00\n"), Some((1.50, false)));
        assert_eq!(parse_wpctl_volume_output("Volume: -0.10\n"), None);
        assert_eq!(parse_wpctl_volume_output("not-a-volume"), None);

        let ev = build_volume_osd_event(Some((0.45, false)), 1.0, Some("+5%".into()), false);
        assert_eq!(ev.kind, OsdKind::Volume);
        assert_eq!(ev.level, Some(0.45));
        assert_eq!(ev.max_level, Some(1.0));
        assert!(!ev.muted);
        assert_eq!(ev.icon_name, None);
        assert_eq!(ev.label.as_deref(), Some("45%"));

        let muted_ev = build_volume_osd_event(Some((0.45, true)), 1.0, None, true);
        assert_eq!(muted_ev.level, Some(0.45));
        assert!(muted_ev.muted);
        assert_eq!(muted_ev.icon_name, None);
        assert_eq!(muted_ev.label.as_deref(), Some("消音"));

        let fallback = build_volume_osd_event(None, 1.0, Some("+5%".into()), false);
        assert_eq!(fallback.level, None);
        assert_eq!(fallback.label.as_deref(), Some("+5%"));

        let mic_unmuted = build_mic_osd_event(Some((0.80, false)));
        assert_eq!(mic_unmuted.kind, OsdKind::Microphone);
        assert_eq!(mic_unmuted.level, Some(0.80));
        assert!(!mic_unmuted.muted);
        assert_eq!(mic_unmuted.label.as_deref(), Some("80%"));

        let mic_muted = build_mic_osd_event(Some((0.80, true)));
        assert!(mic_muted.muted);
        assert_eq!(mic_muted.label.as_deref(), Some("マイク消音"));
    }

    #[test]
    fn left_edge_trigger_handles_outer_inner_and_menu_bar_exclusion() {
        let single = [RectI32::new(0, 0, 1920, 1080)];
        assert!(is_pointer_at_left_edge(&single, (0.0, 400.0)));
        assert!(is_pointer_at_left_edge(&single, (27.9, 400.0)));
        assert!(!is_pointer_at_left_edge(&single, (28.0, 400.0)));
        assert!(!is_pointer_at_left_edge(&single, (500.0, 400.0)));
        // Top 28px menu bar excluded.
        assert!(!is_pointer_at_left_edge(&single, (2.0, 16.0)));
        assert!(is_pointer_at_left_edge(&single, (2.0, 28.0)));

        // Dual monitors: both outer left and inner left bezel match menu bar 28px trigger width.
        let dual = [
            RectI32::new(0, 0, 1920, 1080),
            RectI32::new(1920, 0, 1920, 1080),
        ];
        assert!(is_pointer_at_left_edge(&dual, (27.5, 500.0)));
        assert!(is_pointer_at_left_edge(&dual, (1947.5, 500.0)));
        assert!(!is_pointer_at_left_edge(&dual, (1948.5, 500.0)));
    }

    #[test]
    fn power_button_keysym_matches_power_button_while_super_escape_keeps_system_menu() {
        let none_mod = ModifiersState::default();
        assert_eq!(
            match_keybinding(none_mod, Keysym::new(keysyms::KEY_XF86PowerOff)),
            KeyAction::PowerButton
        );
        assert_eq!(
            match_keybinding(none_mod, Keysym::new(keysyms::KEY_XF86PowerDown)),
            KeyAction::PowerButton
        );

        let mut super_mod = ModifiersState::default();
        super_mod.logo = true;
        assert_eq!(
            match_keybinding(super_mod, Keysym::new(keysyms::KEY_Escape)),
            KeyAction::ShowSystemMenu
        );
        assert_eq!(
            match_keybinding(super_mod, Keysym::new(keysyms::KEY_XF86PowerOff)),
            KeyAction::PowerButton
        );
    }

    #[test]
    fn power_button_dispatch_honors_action_lock_debounce_and_resume_grace() {
        use crate::state::{PowerButtonDispatch, POWER_BUTTON_DEBOUNCE, POWER_BUTTON_RESUME_GRACE};
        use ringo_ipc::PowerButtonAction;
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-power-test".into(),
            None,
        );

        let t0 = Instant::now();
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Interactive, t0),
            PowerButtonDispatch::ShowSystemMenu
        );

        // < 500ms debounce ignores duplicate ACPI / switch bounce events.
        let t_bounce = t0 + POWER_BUTTON_DEBOUNCE - Duration::from_millis(1);
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Suspend, t_bounce),
            PowerButtonDispatch::Ignored
        );

        // >= 500ms while locked: Interactive is ignored safely, Suspend/Hibernate work.
        state.overlays.locked = true;
        let t1 = t0 + POWER_BUTTON_DEBOUNCE;
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Interactive, t1),
            PowerButtonDispatch::Ignored
        );

        let t2 = t1 + POWER_BUTTON_DEBOUNCE;
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Suspend, t2),
            PowerButtonDispatch::Suspend
        );

        let t3 = t2 + POWER_BUTTON_DEBOUNCE;
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Hibernate, t3),
            PowerButtonDispatch::Hibernate
        );

        // Unlocked Nothing / Suspend / Hibernate.
        state.overlays.locked = false;
        let t4 = t3 + POWER_BUTTON_DEBOUNCE;
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Nothing, t4),
            PowerButtonDispatch::Ignored
        );
        let t5 = t4 + POWER_BUTTON_DEBOUNCE;
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Suspend, t5),
            PowerButtonDispatch::Suspend
        );
        let t6 = t5 + POWER_BUTTON_DEBOUNCE;
        assert_eq!(
            state.decide_power_button(PowerButtonAction::Hibernate, t6),
            PowerButtonDispatch::Hibernate
        );

        // Wake-from-sleep grace window (< 1500ms) suppresses power-button wakeup bounce.
        let t_sleep = t6 + Duration::from_secs(5);
        state.last_sleep_or_resume_at = Some(t_sleep);
        assert_eq!(
            state.decide_power_button(
                PowerButtonAction::Interactive,
                t_sleep + POWER_BUTTON_RESUME_GRACE - Duration::from_millis(1)
            ),
            PowerButtonDispatch::Ignored
        );
        assert_eq!(
            state.decide_power_button(
                PowerButtonAction::Interactive,
                t_sleep + POWER_BUTTON_RESUME_GRACE
            ),
            PowerButtonDispatch::ShowSystemMenu
        );
    }

    #[test]
    fn clamp_pointer_to_rects_avoids_dead_zones_in_four_monitor_l_layout() {
        let quad = [
            RectI32::new(0, 0, 1920, 1080),
            RectI32::new(1920, 0, 1920, 1080),
            RectI32::new(0, 1080, 1920, 1080),
            RectI32::new(3840, 0, 1080, 1920),
        ];
        assert_eq!(clamp_pointer_to_rects(&quad, (500.0, 1500.0)), Some((500.0, 1500.0)));
        assert_eq!(clamp_pointer_to_rects(&quad, (2500.0, 1200.0)), Some((2500.0, 1079.0)));
        assert_eq!(clamp_pointer_to_rects(&quad, (3700.0, 1500.0)), Some((3840.0, 1500.0)));
    }

    #[test]
    fn all_gesture_actions_have_compositor_dispatch() {
        for act in GESTURE_ACTIONS {
            assert!(
                is_supported_gesture_action_id(act.id),
                "missing gesture dispatch for action id: {}",
                act.id
            );
        }
    }

    #[test]
    fn trackpad_gestures_execute_configured_slots_invert_and_respect_lock() {
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-tp-gesture-test".into(),
            None,
        );

        let mut cfg = GesturesConfig::default();
        cfg.trackpad.enabled = true;
        cfg.trackpad.swipe_threshold = 70.0;
        cfg.trackpad.pinch_threshold = 0.25;
        cfg.trackpad
            .set_binding("pinch_4_in", GestureBinding::builtin("overview"));
        cfg.trackpad
            .set_binding("hold_3", GestureBinding::builtin("overview"));
        state.gestures.set_config_for_test(cfg.clone());
        state.workspaces.reconcile(&[0]);

        // 3-finger swipe left -> ws_next (workspace 0 -> 1)
        assert_eq!(state.workspaces.active(), 0);
        process_gesture_swipe_begin(&mut state, 3, 10);
        assert!(state.swipe_consumed);
        process_gesture_swipe_update(&mut state, (-90.0, 5.0).into(), 20);
        process_gesture_swipe_end(&mut state, false, 30);
        assert_eq!(state.workspaces.active(), 1);

        // With invert_horizontal = true, swipe left -> ws_prev (workspace 1 -> 0)
        cfg.trackpad.invert_horizontal = true;
        state.gestures.set_config_for_test(cfg.clone());
        process_gesture_swipe_begin(&mut state, 3, 40);
        process_gesture_swipe_update(&mut state, (-90.0, 0.0).into(), 50);
        process_gesture_swipe_end(&mut state, false, 60);
        assert_eq!(state.workspaces.active(), 0);

        // 3-finger swipe up -> overview
        assert!(!state.overlays.overview_active);
        process_gesture_swipe_begin(&mut state, 3, 70);
        process_gesture_swipe_update(&mut state, (0.0, -90.0).into(), 80);
        process_gesture_swipe_end(&mut state, false, 90);
        assert!(state.overlays.overview_active);
        state.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);

        // 2-finger pinch must NEVER be captured by compositor
        process_gesture_pinch_begin(&mut state, 2, 100);
        assert!(!state.pinch_consumed);
        process_gesture_pinch_end(&mut state, false, 110);

        // 3-finger pinch has no bindings by default -> not captured
        process_gesture_pinch_begin(&mut state, 3, 120);
        assert!(!state.pinch_consumed);
        process_gesture_pinch_end(&mut state, false, 130);

        // 4-finger pinch in -> overview
        assert!(!state.overlays.overview_active);
        process_gesture_pinch_begin(&mut state, 4, 140);
        assert!(state.pinch_consumed);
        process_gesture_pinch_update(&mut state, (0.0, 0.0).into(), 0.70, 0.0, 150);
        process_gesture_pinch_end(&mut state, false, 160);
        assert!(state.overlays.overview_active);
        state.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);

        // 3-finger hold: <220ms ignored, >=220ms executes
        process_gesture_hold_begin(&mut state, 3, 170);
        assert!(state.hold_consumed);
        process_gesture_hold_end_with_elapsed(&mut state, false, 180, Duration::from_millis(120));
        assert!(!state.overlays.overview_active);

        process_gesture_hold_begin(&mut state, 3, 190);
        process_gesture_hold_end_with_elapsed(&mut state, false, 200, Duration::from_millis(260));
        assert!(state.overlays.overview_active);
        state.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);

        // Locked screen ignores trackpad gestures
        state.overlays.locked = true;
        process_gesture_swipe_begin(&mut state, 3, 210);
        assert!(!state.swipe_consumed);
        process_gesture_swipe_update(&mut state, (-120.0, 0.0).into(), 220);
        process_gesture_swipe_end(&mut state, false, 230);
        assert_eq!(state.workspaces.active(), 0);
    }

    #[test]
    fn mouse_gestures_replay_clicks_execute_strokes_cancel_esc_and_wheel() {
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-mouse-gesture-test".into(),
            None,
        );
        state.workspaces.reconcile(&[0]);

        let mut cfg = GesturesConfig::default();
        cfg.mouse.enabled = true;
        cfg.mouse.threshold_px = 32.0;
        cfg.mouse.show_trail = true;
        cfg.mouse
            .set_preset("DR", GestureBinding::builtin("overview"));
        cfg.mouse.wheel_up = GestureBinding::builtin("ws_next");
        cfg.mouse.wheel_down = GestureBinding::builtin("ws_prev");
        state.gestures.set_config_for_test(cfg);

        // 1. Small movement inside deadzone -> normal click replay, no action
        state.pointer_location = (400.0, 400.0).into();
        process_pointer_button(&mut state, 0x111, ButtonState::Pressed, 10);
        assert!(state.mouse_gesture.is_some());
        process_pointer_motion(&mut state, (5.0, 5.0).into(), (5.0, 5.0).into(), 20, 20_000);
        assert!(state.overlays.mouse_gesture.is_none());
        process_pointer_button(&mut state, 0x111, ButtonState::Released, 30);
        assert!(state.mouse_gesture.is_none());
        assert!(!state.overlays.overview_active);

        // 2. Active stroke "DR" -> updates trail overlay and triggers overview on release
        state.pointer_location = (400.0, 400.0).into();
        process_pointer_button(&mut state, 0x111, ButtonState::Pressed, 40);
        process_pointer_motion(&mut state, (0.0, 60.0).into(), (0.0, 60.0).into(), 50, 50_000);
        process_pointer_motion(&mut state, (60.0, 0.0).into(), (60.0, 0.0).into(), 60, 60_000);
        let ov = state
            .overlays
            .mouse_gesture
            .as_ref()
            .expect("trail overlay should be visible");
        assert!(ov.matched);
        assert_eq!(ov.stroke_arrows, "↓ →");
        process_pointer_button(&mut state, 0x111, ButtonState::Released, 70);
        assert!(state.overlays.mouse_gesture.is_none());
        assert!(state.overlays.overview_active);
        state.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);

        // 3. Pressing Esc cancels active gesture and prevents execution on release
        state.pointer_location = (400.0, 400.0).into();
        process_pointer_button(&mut state, 0x111, ButtonState::Pressed, 80);
        process_pointer_motion(&mut state, (0.0, 60.0).into(), (0.0, 60.0).into(), 90, 90_000);
        process_pointer_motion(&mut state, (60.0, 0.0).into(), (60.0, 0.0).into(), 100, 100_000);
        assert!(state.mouse_gesture.is_some());
        state.cancel_mouse_gesture();
        assert!(state.mouse_gesture.is_none());
        assert!(state.overlays.mouse_gesture.is_none());
        process_pointer_button(&mut state, 0x111, ButtonState::Released, 110);
        assert!(!state.overlays.overview_active);

        // 4. Trigger button + scroll wheel triggers wheel_up immediately
        assert_eq!(state.workspaces.active(), 0);
        state.pointer_location = (400.0, 400.0).into();
        process_pointer_button(&mut state, 0x111, ButtonState::Pressed, 120);
        process_pointer_axis_values(
            &mut state,
            AxisSource::Wheel,
            130,
            None,
            Some(-15.0),
            None,
            Some(-120.0),
        );
        assert_eq!(state.workspaces.active(), 1);
        assert!(state.mouse_gesture.as_ref().is_some_and(|m| m.wheel_triggered));
        process_pointer_button(&mut state, 0x111, ButtonState::Released, 140);
        assert!(state.mouse_gesture.is_none());
    }

    #[test]
    fn overview_pointer_motion_marks_output_dirty_without_hover_change() {
        use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-overview-ptr-test".into(),
            None,
        );
        let output = Output::new(
            "DP-5".into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: "Monitor".into(),
            },
        );
        let mode = Mode {
            size: (1920, 1080).into(),
            refresh: 144_000,
        };
        output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));
        state.outputs.push(output);

        state.animations.enabled = false;
        state.overlays.set_overview_mode(ringo_ipc::OverviewMode::AllWorkspaces);

        // Prime initial hover target on workspace cell 0, then clear dirty state.
        let win_ws = state.visible_window_workspaces();
        let ws_snaps = state.workspaces.snapshots(&win_ws);
        let grid = crate::render::overlay::compute_all_workspaces_grid(1920.0, 1080.0, &ws_snaps);
        let cell0 = &grid.cells[0];
        state.pointer_location = (cell0.x as f64 + 40.0, cell0.y as f64 + 40.0).into();
        process_pointer_motion(&mut state, (1.0, 1.0).into(), (1.0, 1.0).into(), 10, 10_000);
        assert_eq!(
            state.overlays.overview_hover,
            Some(crate::render::overlay::OverviewHoverTarget::AllCell(cell0.flat_index))
        );
        state.dirty_outputs.clear();
        state.needs_redraw = false;

        // Move inside the same card (hover target unchanged) -> output must still become dirty for cursor updates!
        process_pointer_motion(&mut state, (10.0, 5.0).into(), (10.0, 5.0).into(), 20, 20_000);
        assert_eq!(
            state.overlays.overview_hover,
            Some(crate::render::overlay::OverviewHoverTarget::AllCell(cell0.flat_index))
        );
        assert!(
            state.dirty_outputs.contains("DP-5"),
            "pointer motion inside the same overview card must mark DP-5 dirty for cursor updates"
        );
    }
}
