use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(i32)]
pub enum DockPosition {
    Top = 0,
    Right = 1,
    Bottom = 2,
    Left = 3,
}

impl DockPosition {
    pub fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Top,
            1 => Self::Right,
            2 => Self::Bottom,
            3 => Self::Left,
            _ => Self::Bottom,
        }
    }

    pub fn from_nick(nick: &str) -> Self {
        match nick.to_ascii_uppercase().as_str() {
            "TOP" => Self::Top,
            "RIGHT" => Self::Right,
            "BOTTOM" => Self::Bottom,
            "LEFT" => Self::Left,
            _ => Self::Bottom,
        }
    }

    pub fn effective(self, rtl: bool) -> Self {
        if rtl {
            match self {
                Self::Left => Self::Right,
                Self::Right => Self::Left,
                other => other,
            }
        } else {
            self
        }
    }

    pub fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    pub fn style_class(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum ClickAction {
    Skip = 0,
    Minimize = 1,
    Launch = 2,
    CycleWindows = 3,
    MinimizeOrOverview = 4,
    Previews = 5,
    MinimizeOrPreviews = 6,
    FocusOrPreviews = 7,
    FocusOrAppSpread = 8,
    FocusMinimizeOrPreviews = 9,
    FocusMinimizeOrAppSpread = 10,
    Quit = 11,
}

impl ClickAction {
    pub fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Skip,
            1 => Self::Minimize,
            2 => Self::Launch,
            3 => Self::CycleWindows,
            4 => Self::MinimizeOrOverview,
            5 => Self::Previews,
            6 => Self::MinimizeOrPreviews,
            7 => Self::FocusOrPreviews,
            8 => Self::FocusOrAppSpread,
            9 => Self::FocusMinimizeOrPreviews,
            10 => Self::FocusMinimizeOrAppSpread,
            11 => Self::Quit,
            _ => Self::CycleWindows,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum ScrollAction {
    DoNothing = 0,
    CycleWindows = 1,
    SwitchWorkspace = 2,
}

impl ScrollAction {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::CycleWindows,
            2 => Self::SwitchWorkspace,
            _ => Self::DoNothing,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum IntellihideMode {
    AllWindows = 0,
    FocusApplicationWindows = 1,
    MaximizedWindows = 2,
    AlwaysOnTop = 3,
}

impl IntellihideMode {
    pub fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::AllWindows,
            1 => Self::FocusApplicationWindows,
            2 => Self::MaximizedWindows,
            3 => Self::AlwaysOnTop,
            _ => Self::FocusApplicationWindows,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum RunningIndicatorStyle {
    Default = 0,
    Dots = 1,
    Squares = 2,
    Dashes = 3,
    Segmented = 4,
    Solid = 5,
    Ciliora = 6,
    Metro = 7,
    Binary = 8,
    Dot = 9,
}

impl RunningIndicatorStyle {
    pub fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Default,
            1 => Self::Dots,
            2 => Self::Squares,
            3 => Self::Dashes,
            4 => Self::Segmented,
            5 => Self::Solid,
            6 => Self::Ciliora,
            7 => Self::Metro,
            8 => Self::Binary,
            9 => Self::Dot,
            _ => Self::Dots,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn x2(self) -> i32 {
        self.x + self.width
    }

    pub const fn y2(self) -> i32 {
        self.y + self.height
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct RectF {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DockSettings {
    pub dock_position: DockPosition,
    pub animation_time: f64,
    pub show_delay: f64,
    pub hide_delay: f64,
    pub disable_overview_on_startup: bool,
    pub running_indicator_style: RunningIndicatorStyle,
    pub running_indicator_dominant_color: bool,
    pub manualhide: bool,
    pub intellihide: bool,
    pub intellihide_mode: IntellihideMode,
    pub autohide: bool,
    pub require_pressure_to_show: bool,
    pub pressure_threshold: f64,
    pub autohide_in_fullscreen: bool,
    pub show_dock_urgent_notify: bool,
    pub dock_fixed: bool,
    pub scroll_switch_workspace: bool,
    pub dash_max_icon_size: i32,
    pub default_dash_max_icon_size: i32,
    pub preview_size_scale: f64,
    pub icon_size_fixed: bool,
    pub apply_custom_theme: bool,
    pub custom_theme_shrink: bool,
    pub custom_theme_customize_running_dots: bool,
    pub custom_theme_running_dots_color: String,
    pub custom_theme_running_dots_border_color: String,
    pub custom_theme_running_dots_border_width: i32,
    pub show_running: bool,
    pub isolate_workspaces: bool,
    pub workspace_agnostic_urgent_windows: bool,
    pub isolate_monitors: bool,
    pub scroll_to_focused_application: bool,
    pub show_windows_preview: bool,
    pub default_windows_preview_to_open: bool,
    pub show_favorites: bool,
    pub show_trash: bool,
    pub show_mounts: bool,
    pub show_mounts_only_mounted: bool,
    pub show_mounts_network: bool,
    pub isolate_locations: bool,
    pub dance_urgent_applications: bool,
    pub show_show_apps_button: bool,
    pub show_apps_at_top: bool,
    pub show_apps_always_in_the_edge: bool,
    pub height_fraction: f64,
    pub extend_height: bool,
    pub always_center_icons: bool,
    pub preferred_monitor: i32,
    pub preferred_monitor_by_connector: String,
    pub multi_monitor: bool,
    pub click_action: ClickAction,
    pub scroll_action: ScrollAction,
    pub shift_click_action: ClickAction,
    pub middle_click_action: ClickAction,
    pub shift_middle_click_action: ClickAction,
    pub hot_keys: bool,
    pub hotkeys_show_dock: bool,
    pub hotkeys_overlay: bool,
    pub shortcut_timeout: f64,
    pub unity_backlit_items: bool,
    pub apply_glossy_effect: bool,
    pub hide_tooltip: bool,
    pub show_icons_emblems: bool,
    pub show_icons_notifications_counter: bool,
    pub application_counter_overrides_notifications: bool,
    pub dock_magnification: bool,
    pub magnification_size_factor: f64,
    pub animate_launch_bounce: bool,
    pub show_downloads: bool,
    pub show_minimized_windows: bool,
    // macos-desktop host keys
    pub host_dock_visible: bool,
    pub host_dock_autohide: bool,
    pub host_dock_magnification_scale: f64,
    // external settings
    pub app_switcher_current_workspace_only: bool,
    pub notifications_show_banners: bool,
}

impl Default for DockSettings {
    fn default() -> Self {
        Self {
            dock_position: DockPosition::Bottom,
            animation_time: 0.2,
            show_delay: 0.25,
            hide_delay: 0.20,
            disable_overview_on_startup: true,
            running_indicator_style: RunningIndicatorStyle::Dots,
            running_indicator_dominant_color: false,
            manualhide: false,
            intellihide: false,
            intellihide_mode: IntellihideMode::AllWindows,
            autohide: true,
            require_pressure_to_show: false,
            pressure_threshold: 100.0,
            autohide_in_fullscreen: true,
            show_dock_urgent_notify: true,
            dock_fixed: false,
            scroll_switch_workspace: true,
            dash_max_icon_size: 48,
            default_dash_max_icon_size: 48,
            preview_size_scale: 0.0,
            icon_size_fixed: false,
            apply_custom_theme: false,
            custom_theme_shrink: true,
            custom_theme_customize_running_dots: false,
            custom_theme_running_dots_color: "#ffffff".into(),
            custom_theme_running_dots_border_color: "#ffffff".into(),
            custom_theme_running_dots_border_width: 0,
            show_running: true,
            isolate_workspaces: false,
            workspace_agnostic_urgent_windows: true,
            isolate_monitors: false,
            scroll_to_focused_application: true,
            show_windows_preview: true,
            default_windows_preview_to_open: false,
            show_favorites: true,
            show_trash: true,
            show_mounts: false,
            show_mounts_only_mounted: true,
            show_mounts_network: false,
            isolate_locations: true,
            dance_urgent_applications: true,
            show_show_apps_button: false,
            show_apps_at_top: false,
            show_apps_always_in_the_edge: true,
            height_fraction: 0.9,
            extend_height: false,
            always_center_icons: false,
            preferred_monitor: -2,
            preferred_monitor_by_connector: "primary".into(),
            multi_monitor: true,
            click_action: ClickAction::MinimizeOrPreviews,
            scroll_action: ScrollAction::DoNothing,
            shift_click_action: ClickAction::Minimize,
            middle_click_action: ClickAction::Launch,
            shift_middle_click_action: ClickAction::Launch,
            hot_keys: false,
            hotkeys_show_dock: true,
            hotkeys_overlay: true,
            shortcut_timeout: 2.0,
            unity_backlit_items: false,
            apply_glossy_effect: true,
            hide_tooltip: false,
            show_icons_emblems: true,
            show_icons_notifications_counter: false,
            application_counter_overrides_notifications: true,
            dock_magnification: true,
            magnification_size_factor: 1.42,
            animate_launch_bounce: true,
            show_downloads: true,
            show_minimized_windows: true,
            host_dock_visible: true,
            host_dock_autohide: true,
            host_dock_magnification_scale: 1.42,
            app_switcher_current_workspace_only: false,
            notifications_show_banners: true,
        }
    }
}

impl DockSettings {
    pub fn effective_isolate_workspaces(&self) -> bool {
        self.app_switcher_current_workspace_only || self.isolate_workspaces
    }

    pub fn effective_position(&self, rtl: bool) -> DockPosition {
        self.dock_position.effective(rtl)
    }

    pub fn effective_indicator_style(&self) -> RunningIndicatorStyle {
        if self.apply_custom_theme {
            RunningIndicatorStyle::Dots
        } else {
            self.running_indicator_style
        }
    }

    pub fn effective_zoom(&self) -> f64 {
        if self.dock_magnification {
            self.magnification_size_factor.clamp(1.0, 3.0)
        } else {
            1.0
        }
    }

    pub fn host_fixed_here(&self, monitor_in_fullscreen: bool) -> bool {
        !self.host_dock_autohide && !monitor_in_fullscreen
    }
}
