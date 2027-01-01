//! Central compositor state (`RingoState`) and strict leak-free resource tracking.

use cosmic_text::{FontSystem, SwashCache};
use ringo_ipc::{
    read_ringo_settings, AppearanceMode, CompositorCommand, CompositorEvent, GlassConfig,
    MemoryStats, MonitorSnapshot, NotificationItem, OsdEvent, PowerAction, PressureGovernor,
    PressureLevel, RectI32, RingoSettingsSnapshot, ScreenshotMode, TiledState, WindowSnapshot,
};
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::renderer::element::RenderElementStates;
use smithay::desktop::utils::{
    send_frames_surface_tree, surface_presentation_feedback_flags_from_states,
    surface_primary_scanout_output, take_presentation_feedback_surface_tree,
    update_surface_primary_scanout_output, OutputPresentationFeedback,
};
use smithay::desktop::{
    layer_map_for_output, LayerSurface, PopupManager, Space, Window,
};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::{LoopHandle, LoopSignal};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::{
    with_surface_tree_downward, CompositorClientState, CompositorState, SurfaceAttributes,
    TraversalAction,
};
use smithay::wayland::content_type::ContentTypeState;
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufGlobal, DmabufState};
use smithay::wayland::drm_syncobj::DrmSyncobjState;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelListState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::input_method::InputMethodManagerState;
use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::presentation::PresentationState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::DataControlState;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::session_lock::{SessionLockManagerState, SessionLocker};
use smithay::wayland::shell::wlr_layer::{LayerSurfaceCachedState, WlrLayerShellState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::text_input::TextInputManagerState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState;
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::{X11Surface, X11Wm};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
struct RingoWindowIdTag(u64);

use crate::ipc::IpcServer;
use crate::render::{
    AnimationManager, DragLayoutPickerOverlay, FboPoolRegistry, FocusHintOverlay, OverlayState,
    SnapLayoutModalOverlay, SsdButton, TilePreviewOverlay, TilingPopupOverlay, WallpaperManager,
    WindowAnimKind,
};
use crate::session::spawn_detached;
use crate::wm::{
    adaptive_tile_rect, apply_spotlight_rule, classify_tiled_state,
    compute_snap_layout_assignments, compute_tiling_mode_insert, compute_tiling_mode_partition,
    compute_tiling_mode_reclaim, default_tile_rect, get_best_free_rect, get_free_screen,
    is_desktop_icons_window, is_shell_ui_window, is_spotlight_window, is_valid_full_partition,
    is_youtube_desktop_pid, is_youtube_gemini_helper_class, rect_add_gaps, rect_get_neighbor,
    resolve_dynamic_tiling_state, Direction, DragModifiers, DragMoveMode, DynamicTileDecision,
    EdgeSnapTarget, LauncherOrigin, ResizeGroupSession, RingoWindow, SnapLayoutModalState,
    TileAction, TileRatios, TiledWindowInfo, TilingManager, TilingPopupCandidate, TilingPopupState,
    WorkspaceManager,
};

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        if let DisconnectReason::ProtocolError(err) = reason {
            tracing::warn!(
                ?client_id,
                object = %err.object_interface,
                object_id = err.object_id,
                code = err.code,
                message = %err.message,
                "Wayland client disconnected due to protocol error"
            );
        }
    }
}

/// Active interactive move/resize drag state.
#[derive(Debug, Clone)]
pub enum InteractiveGrab {
    Move {
        window_id: u64,
        start_pointer: Point<f64, Logical>,
        start_rect: RectI32,
        started_tiled: bool,
        drag_untiled: bool,
        origin_tiled_rect: Option<RectI32>,
        origin_monitor: String,
        origin_workspace: usize,
    },
    Resize {
        window_id: u64,
        start_pointer: Point<f64, Logical>,
        start_rect: RectI32,
        left_edge: bool,
        right_edge: bool,
        top_edge: bool,
        bottom_edge: bool,
    },
}

/// Pending screenshot request forwarded from D-Bus or keybinding.
#[derive(Debug, Clone)]
pub struct PendingScreenshot {
    pub mode: ScreenshotMode,
    pub path: Option<String>,
}

/// Per-popup animation anchor metadata tracked for macOS bloom/retract transitions.
#[derive(Debug, Clone)]
pub struct PopupTrackMeta {
    pub output_name: String,
    pub anchor_edge: ringo_ipc::motion::AnchorEdge,
    pub pivot: (f32, f32),
    pub last_rect: RectI32,
    pub has_buffer: bool,
}

/// Pending app launch initiated from an App Launcher widget icon, held briefly until
/// the spawned Wayland/X11 window commits its first buffer or activates.
#[derive(Debug, Clone)]
pub struct PendingLauncherLaunch {
    pub desktop_id: String,
    pub match_hints: Vec<String>,
    pub activation_token: String,
    pub origin_rect: RectI32,
    pub origin_monitor: String,
    pub created_at: Instant,
}

/// Events sent from the background D-Bus thread back into the `calloop` compositor thread.
#[derive(Debug, Clone)]
pub enum DbusToCompEvent {
    NotificationAdded(NotificationItem),
    NotificationClosed(u32),
    Osd(OsdEvent),
    LockScreen,
    SetScreenLockActive(bool),
    FocusApp(String),
    ActivateWindow(u64),
    ToggleOverview,
    ToggleAppGrid,
    ShowForceQuit,
    PolkitPrompt(ringo_ipc::PolkitRequest),
    PolkitDismissed(String),
    EndSessionPrompt(ringo_ipc::EndSessionRequest),
    EndSessionDismissed,
    PrepareForSleep(bool),
    ScreenshotRequest { path: String, mode: ScreenshotMode },
    SetBrightness { output: Option<String>, value: f64 },
    ResetBrightness,
    ApplyMonitorsConfig {
        req: crate::dbus::ApplyMonitorsRequest,
        reply: std::sync::Arc<
            std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<(), String>>>>,
        >,
    },
}

pub const MIN_BRIGHTNESS: f64 = 0.10;
pub const POWER_BUTTON_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);
pub const POWER_BUTTON_RESUME_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerButtonDispatch {
    Ignored,
    ShowSystemMenu,
    Suspend,
    Hibernate,
}

/// Returns `true` when `rect` matches `out_geo` within +-2 px (borderless full-output surface).
pub(crate) fn rect_covers_output(rect: RectI32, out_geo: Rectangle<i32, Logical>) -> bool {
    (rect.x - out_geo.loc.x).abs() <= 2
        && (rect.y - out_geo.loc.y).abs() <= 2
        && (rect.width - out_geo.size.w).abs() <= 2
        && (rect.height - out_geo.size.h).abs() <= 2
}

/// Selects DMA-BUF feedback for a surface on an output.
/// Transparent layer surfaces and non-fullscreen windows never receive `TrancheFlags::Scanout`
/// preferences (which otherwise trigger `VK_SUBOPTIMAL_KHR` swapchain thrashing on Mesa RADV).
pub fn select_dmabuf_feedback_for_surface<'a, T>(
    is_layer: bool,
    is_fullscreen: bool,
    scanout_feedback: Option<&'a T>,
    default_feedback: Option<&'a T>,
) -> Option<&'a T> {
    if !is_layer && is_fullscreen {
        scanout_feedback.or(default_feedback)
    } else {
        default_feedback
    }
}

pub fn clamp_brightness(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(MIN_BRIGHTNESS, 1.0)
    } else {
        1.0
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrightnessStateFile {
    pub global: f64,
    #[serde(default)]
    pub outputs: HashMap<String, f64>,
}

impl Default for BrightnessStateFile {
    fn default() -> Self {
        Self {
            global: 1.0,
            outputs: HashMap::new(),
        }
    }
}

pub fn brightness_state_path() -> Option<std::path::PathBuf> {
    if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        if !state_home.is_empty() {
            return Some(std::path::PathBuf::from(state_home).join("ringo-shell/brightness.json"));
        }
    }
    std::env::var_os("HOME").map(|home| {
        std::path::PathBuf::from(home).join(".local/state/ringo-shell/brightness.json")
    })
}

pub fn load_brightness_state() -> BrightnessStateFile {
    let Some(path) = brightness_state_path() else {
        return BrightnessStateFile::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BrightnessStateFile::default();
    };
    parse_brightness_state(&raw)
}

pub fn parse_brightness_state(raw: &str) -> BrightnessStateFile {
    let Ok(parsed) = serde_json::from_str::<BrightnessStateFile>(raw) else {
        return BrightnessStateFile::default();
    };
    let global = clamp_brightness(parsed.global);
    let outputs = parsed
        .outputs
        .into_iter()
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| (k, clamp_brightness(v)))
        .collect();
    BrightnessStateFile { global, outputs }
}

pub fn save_brightness_state(state: &BrightnessStateFile) {
    let Some(path) = brightness_state_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let sanitized = BrightnessStateFile {
        global: clamp_brightness(state.global),
        outputs: state
            .outputs
            .iter()
            .filter(|(k, _)| !k.trim().is_empty())
            .map(|(k, &v)| (k.clone(), clamp_brightness(v)))
            .collect(),
    };
    let Ok(json) = serde_json::to_string_pretty(&sanitized) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn effective_brightness(
    global: f64,
    outputs: &HashMap<String, f64>,
    output_name: &str,
) -> f64 {
    outputs
        .get(output_name)
        .copied()
        .unwrap_or(global)
        .clamp(MIN_BRIGHTNESS, 1.0)
}

/// Applies `org.gnome.desktop.peripherals.{touchpad,mouse}` settings directly onto a libinput
/// device handle (both on hotplug `DeviceAdded` and live on dconf changes).
pub fn apply_libinput_device_config(
    dev: &mut smithay::reexports::input::Device,
    touchpad: &ringo_ipc::TouchpadSettings,
    mouse: &ringo_ipc::MouseSettings,
) {
    use smithay::reexports::input::{ClickMethod, DeviceCapability, ScrollMethod, SendEventsMode};

    let is_touchpad = dev.config_tap_finger_count() > 0;
    if is_touchpad {
        if dev.config_scroll_has_natural_scroll() {
            let _ = dev.config_scroll_set_natural_scroll_enabled(touchpad.natural_scroll);
        }
        let _ = dev.config_tap_set_enabled(touchpad.tap_to_click);
        let _ = dev.config_tap_set_drag_enabled(touchpad.tap_and_drag);
        if dev.config_accel_is_available() {
            let _ = dev.config_accel_set_speed(touchpad.speed.clamp(-1.0, 1.0));
        }
        let avail_click = dev.config_click_methods();
        let desired_click = match touchpad.click_method.as_str() {
            "areas" => Some(ClickMethod::ButtonAreas),
            "fingers" => Some(ClickMethod::Clickfinger),
            _ => None,
        };
        if let Some(m) = desired_click {
            if avail_click.contains(&m) {
                let _ = dev.config_click_set_method(m);
            }
        }
        let avail_scroll = dev.config_scroll_methods();
        let desired_scroll = if touchpad.two_finger_scrolling_enabled {
            ScrollMethod::TwoFinger
        } else if avail_scroll.contains(&ScrollMethod::Edge) {
            ScrollMethod::Edge
        } else {
            ScrollMethod::NoScroll
        };
        if avail_scroll.contains(&desired_scroll) {
            let _ = dev.config_scroll_set_method(desired_scroll);
        }
        if dev.config_dwt_is_available() {
            let _ = dev.config_dwt_set_enabled(touchpad.disable_while_typing);
        }
        let desired_send = match touchpad.send_events.as_str() {
            "disabled" => SendEventsMode::DISABLED,
            "disabled-on-external-mouse" => SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE,
            _ => SendEventsMode::ENABLED,
        };
        if dev.config_send_events_modes().contains(desired_send) {
            let _ = dev.config_send_events_set_mode(desired_send);
        }
        tracing::info!(
            device = dev.name(),
            natural_scroll = touchpad.natural_scroll,
            tap = touchpad.tap_to_click,
            two_finger_scroll = touchpad.two_finger_scrolling_enabled,
            speed = touchpad.speed,
            "applied touchpad libinput config"
        );
    } else if dev.has_capability(DeviceCapability::Pointer) {
        if dev.config_scroll_has_natural_scroll() {
            let _ = dev.config_scroll_set_natural_scroll_enabled(mouse.natural_scroll);
        }
        if dev.config_accel_is_available() {
            let _ = dev.config_accel_set_speed(mouse.speed.clamp(-1.0, 1.0));
        }
        if dev.config_left_handed_is_available() {
            let _ = dev.config_left_handed_set(mouse.left_handed);
        }
        if dev.config_middle_emulation_is_available() {
            let _ = dev.config_middle_emulation_set_enabled(mouse.middle_click_emulation);
        }
        tracing::info!(
            device = dev.name(),
            natural_scroll = mouse.natural_scroll,
            speed = mouse.speed,
            left_handed = mouse.left_handed,
            "applied pointer libinput config"
        );
    }
}

/// Central compositor state owned by the main `calloop` event loop thread.
pub struct RingoState {
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Self>,
    pub loop_signal: LoopSignal,
    pub start_time: Instant,
    pub socket_name: String,

    // Wayland protocol states
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub default_dmabuf_feedback: Option<DmabufFeedback>,
    pub primary_dmabuf_formats: Option<FormatSet>,
    pub syncobj_state: Option<DrmSyncobjState>,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    pub viewporter_state: ViewporterState,
    pub single_pixel_buffer_state: SinglePixelBufferState,
    pub fractional_scale_state: FractionalScaleManagerState,
    pub cursor_shape_state: CursorShapeManagerState,
    pub presentation_state: PresentationState,
    pub content_type_state: ContentTypeState,
    pub relative_pointer_state: RelativePointerManagerState,
    pub pointer_constraints_state: PointerConstraintsState,
    pub pointer_gestures_state: PointerGesturesState,
    pub shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub idle_inhibit_state: IdleInhibitManagerState,
    pub idle_notifier_state: IdleNotifierState<Self>,
    pub text_input_state: TextInputManagerState,
    pub input_method_state: InputMethodManagerState,
    pub virtual_keyboard_state: VirtualKeyboardManagerState,
    pub xdg_activation_state: XdgActivationState,
    pub xwayland_shell_state: XWaylandShellState,
    pub session_lock_state: SessionLockManagerState,
    pub foreign_toplevel_state: ForeignToplevelListState,

    // Core desktop state
    pub space: Space<Window>,
    pub popups: PopupManager,
    pub seat: Seat<Self>,
    pub outputs: Vec<Output>,
    pub output_globals: HashMap<String, GlobalId>,
    pub pending_global_removals: Vec<(GlobalId, Instant)>,
    pub removed_output_workareas: HashMap<String, RectI32>,
    pub primary_output_name: Option<String>,
    pub windows: Vec<RingoWindow>,
    pub override_redirect_x11: Vec<X11Surface>,
    pub layer_surfaces: Vec<(Output, LayerSurface, String)>,
    pub lock_surfaces: HashMap<String, smithay::wayland::session_lock::LockSurface>,
    pub active_session_locker: Option<SessionLocker>,
    pub idle_inhibitors: HashSet<WlSurface>,
    pub shortcut_inhibitors: HashSet<WlSurface>,

    pub focused_window_id: Option<u64>,
    pub recent_closed_focused_client: Option<(ClientId, Instant)>,
    pub pointer_location: Point<f64, Logical>,
    pub dock_edge_hovered_monitor: Option<String>,
    pub cursor_status: CursorImageStatus,
    pub dnd_icon: Option<WlSurface>,
    pub super_pressed_alone: bool,
    pub interactive_grab: Option<InteractiveGrab>,
    pub hovered_ssd_cluster: Option<u64>,
    pub hovered_ssd_button: Option<(u64, SsdButton)>,
    pub was_on_ssd_chrome: bool,
    pub last_titlebar_click: Option<(u64, Instant)>,
    pub swipe_accum: (f64, f64),
    pub swipe_fingers: u32,
    pub swipe_consumed: bool,
    pub pinch_fingers: u32,
    pub pinch_scale: f64,
    pub pinch_consumed: bool,
    pub hold_fingers: u32,
    pub hold_started_at: Option<Instant>,
    pub hold_consumed: bool,
    pub mouse_gesture: Option<crate::input::ActiveMouseGesture>,
    pub mouse_gesture_wheel_v120: f64,
    pub mouse_gesture_wheel_px: f64,
    pub mouse_gesture_wheel_last: Option<Instant>,
    pub wheel_ws_accum_v120: f64,
    pub wheel_ws_accum_px: f64,
    pub wheel_ws_last: Option<Instant>,
    pub left_edge_ws_accum_v120: f64,
    pub left_edge_ws_accum_px: f64,
    pub left_edge_ws_last: Option<Instant>,
    pub vt_switch_request: Option<i32>,
    pub pending_screenshots: Vec<PendingScreenshot>,
    pub pending_screencopies: Vec<crate::protocols::screencopy::PendingScreencopy>,

    // XWayland
    pub xwm: Option<X11Wm>,
    pub xdisplay: Option<u32>,
    pub x11_ewmh: Option<crate::xwayland::X11EwmhHelper>,

    // Window management, rendering & memory accounting
    pub workspaces: WorkspaceManager,
    pub tiling: TilingManager,
    pub animations: AnimationManager,
    pub overlays: OverlayState,
    pub wallpaper: WallpaperManager,
    pub fbo_pool: FboPoolRegistry,
    pub settings: RingoSettingsSnapshot,
    pub libinput_devices: Vec<smithay::reexports::input::Device>,
    pub keybindings: crate::input::KeybindingsRuntime,
    pub gestures: crate::input::GesturesRuntime,
    pub glass_config: GlassConfig,
    pub dock_icon_rects: HashMap<String, HashMap<String, RectI32>>,
    pub launcher_icon_rects: HashMap<String, HashMap<String, RectI32>>,
    pub pending_launcher_launches: Vec<PendingLauncherLaunch>,
    pub popup_meta: HashMap<u64, PopupTrackMeta>,
    pub layer_has_buffer: HashSet<u64>,
    pub layer_last_rects: HashMap<u64, RectI32>,
    pub layer_last_cached_state: HashMap<u64, LayerSurfaceCachedState>,
    pub live_surface_count: u64,
    pub font_system: FontSystem,
    pub swash_cache: SwashCache,

    // IPC & D-Bus bridge
    pub ipc: Option<IpcServer>,
    pub dbus_tx: Option<tokio::sync::mpsc::UnboundedSender<CompositorEvent>>,
    pub dbus_signal_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::dbus::DbusSignal>>,
    pub screenshot_done_tx: Option<smithay::reexports::calloop::channel::Sender<std::path::PathBuf>>,
    pub settings_reload_tx: Option<smithay::reexports::calloop::channel::Sender<(u64, AppearanceMode, RingoSettingsSnapshot, Option<crate::render::wallpaper::PredecodedWallpaper>)>>,
    pub settings_reload_gen: u64,
    pub audio_tx: Option<std::sync::mpsc::Sender<crate::input::AudioControlRequest>>,
    pub last_mem_stats: std::sync::Mutex<Option<(Instant, MemoryStats)>>,
    pub last_activity_dbus_sent: std::sync::Mutex<Option<Instant>>,
    pub last_lock_clock_minute: Option<i64>,
    pub pressure_governor: PressureGovernor,
    pub pending_brightness_save_at: Option<Instant>,
    pub precompiled_tiling_keys: crate::input::PrecompiledTilingBindings,
    pub window_id_to_index: HashMap<u64, usize>,
    pub surface_id_to_window_id: HashMap<ObjectId, u64>,
    pub prev_pointer_output: Option<String>,
    pub output_serials: HashMap<String, String>,
    pub pending_drm_mode_changes: Vec<(String, smithay::output::Mode)>,
    pub mru_windows: Vec<u64>,
    pub show_desktop_hidden: Vec<u64>,
    pub scratchpad_windows: Vec<u64>,
    pub saved_gaps: Option<[i32; 6]>,
    pub session_env_exported: bool,
    pub ui_supervisor: Option<crate::session::UiSupervisor>,
    pub is_nested_or_headless: bool,
    pub global_brightness: f64,
    pub output_brightness: HashMap<String, f64>,
    pub last_power_button_at: Option<Instant>,
    pub last_sleep_or_resume_at: Option<Instant>,
    pub snapshot_dirty: bool,
    pub workarea_dirty: bool,
    pub dirty_outputs: HashSet<String>,
    pub needs_redraw: bool,
    pub should_quit: bool,
    #[cfg(test)]
    pub(crate) skip_hidden_helper_pid_check: bool,
}

impl RingoState {
    pub fn new(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        loop_signal: LoopSignal,
        socket_name: String,
        ipc: Option<IpcServer>,
    ) -> Self {
        let brightness_cfg = load_brightness_state();
        let settings = read_ringo_settings();
        let glass_config = GlassConfig {
            enabled: true,
            tint_strength: settings.glass_tint,
            blur_radius: (settings.blur_sigma as f32 * 0.4).clamp(4.0, 40.0),
            corner_radius: 12.0,
            appearance: settings.appearance,
            accent_hex: settings.accent_hex.clone(),
        };

        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let dmabuf_state = DmabufState::new();
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let data_control_state = DataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |_| true,
        );
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&display_handle);
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&display_handle);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&display_handle);
        let presentation_state = PresentationState::new::<Self>(&display_handle, 1 /* CLOCK_MONOTONIC */);
        let content_type_state = ContentTypeState::new::<Self>(&display_handle);
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&display_handle);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&display_handle);
        let pointer_gestures_state = PointerGesturesState::new::<Self>(&display_handle);
        let shortcuts_inhibit_state = KeyboardShortcutsInhibitState::new::<Self>(&display_handle);
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let idle_notifier_state = IdleNotifierState::new(&display_handle, loop_handle.clone());
        let text_input_state = TextInputManagerState::new::<Self>(&display_handle);
        let input_method_state = InputMethodManagerState::new::<Self, _>(&display_handle, |_| true);
        let virtual_keyboard_state = VirtualKeyboardManagerState::new::<Self, _>(&display_handle, |_| true);
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&display_handle);
        let session_lock_state = SessionLockManagerState::new::<Self, _>(&display_handle, |_| true);
        let foreign_toplevel_state = ForeignToplevelListState::new::<Self>(&display_handle);

        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let xkb_config = smithay::input::keyboard::XkbConfig {
            layout: &settings.xkb_layout,
            model: &settings.xkb_model,
            ..Default::default()
        };
        if let Err(err) = seat.add_keyboard(xkb_config, 250, 35) {
            tracing::warn!("failed to configure keyboard with jp/jp106 ({err}), falling back");
            let _ = seat.add_keyboard(Default::default(), 250, 35);
        }
        seat.add_pointer();
        seat.add_touch();

        let mut wallpaper = WallpaperManager::new();
        let initial_uri = match settings.appearance {
            AppearanceMode::Dark if !settings.wallpaper_uri_dark.is_empty() => {
                &settings.wallpaper_uri_dark
            }
            _ => &settings.wallpaper_uri_light,
        };
        if !initial_uri.is_empty() {
            wallpaper.load_uri(initial_uri);
        }

        let tiling = TilingManager::from_settings(settings.tiling.clone());
        let precompiled_tiling_keys =
            crate::input::PrecompiledTilingBindings::from_settings(&settings.tiling);
        let animations = AnimationManager::new(settings.enable_animations);

        Self {
            display_handle,
            loop_handle,
            loop_signal,
            start_time: Instant::now(),
            socket_name,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell_state,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            default_dmabuf_feedback: None,
            primary_dmabuf_formats: None,
            syncobj_state: None,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            data_control_state,
            viewporter_state,
            single_pixel_buffer_state,
            fractional_scale_state,
            cursor_shape_state,
            presentation_state,
            content_type_state,
            relative_pointer_state,
            pointer_constraints_state,
            pointer_gestures_state,
            shortcuts_inhibit_state,
            idle_inhibit_state,
            idle_notifier_state,
            text_input_state,
            input_method_state,
            virtual_keyboard_state,
            xdg_activation_state,
            xwayland_shell_state,
            session_lock_state,
            foreign_toplevel_state,
            space: Space::default(),
            popups: PopupManager::default(),
            seat,
            outputs: Vec::new(),
            output_globals: HashMap::new(),
            pending_global_removals: Vec::new(),
            removed_output_workareas: HashMap::new(),
            primary_output_name: None,
            windows: Vec::new(),
            override_redirect_x11: Vec::new(),
            layer_surfaces: Vec::new(),
            lock_surfaces: HashMap::new(),
            active_session_locker: None,
            idle_inhibitors: HashSet::new(),
            shortcut_inhibitors: HashSet::new(),
            focused_window_id: None,
            recent_closed_focused_client: None,
            pointer_location: (640.0, 360.0).into(),
            dock_edge_hovered_monitor: None,
            cursor_status: CursorImageStatus::default_named(),
            dnd_icon: None,
            super_pressed_alone: false,
            interactive_grab: None,
            hovered_ssd_cluster: None,
            hovered_ssd_button: None,
            was_on_ssd_chrome: false,
            last_titlebar_click: None,
            swipe_accum: (0.0, 0.0),
            swipe_fingers: 0,
            swipe_consumed: false,
            pinch_fingers: 0,
            pinch_scale: 1.0,
            pinch_consumed: false,
            hold_fingers: 0,
            hold_started_at: None,
            hold_consumed: false,
            mouse_gesture: None,
            mouse_gesture_wheel_v120: 0.0,
            mouse_gesture_wheel_px: 0.0,
            mouse_gesture_wheel_last: None,
            wheel_ws_accum_v120: 0.0,
            wheel_ws_accum_px: 0.0,
            wheel_ws_last: None,
            left_edge_ws_accum_v120: 0.0,
            left_edge_ws_accum_px: 0.0,
            left_edge_ws_last: None,
            vt_switch_request: None,
            pending_screenshots: Vec::new(),
            pending_screencopies: Vec::new(),
            xwm: None,
            xdisplay: None,
            x11_ewmh: None,
            workspaces: WorkspaceManager::new(),
            tiling,
            animations,
            overlays: OverlayState::default(),
            wallpaper,
            fbo_pool: FboPoolRegistry::default(),
            settings,
            libinput_devices: Vec::new(),
            keybindings: crate::input::KeybindingsRuntime::load(),
            gestures: crate::input::GesturesRuntime::load(),
            glass_config,
            dock_icon_rects: HashMap::new(),
            launcher_icon_rects: HashMap::new(),
            pending_launcher_launches: Vec::new(),
            popup_meta: HashMap::new(),
            layer_has_buffer: HashSet::new(),
            layer_last_rects: HashMap::new(),
            layer_last_cached_state: HashMap::new(),
            live_surface_count: 0,
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
            ipc,
            dbus_tx: None,
            dbus_signal_tx: None,
            screenshot_done_tx: None,
            settings_reload_tx: None,
            settings_reload_gen: 0,
            audio_tx: None,
            last_mem_stats: std::sync::Mutex::new(None),
            last_activity_dbus_sent: std::sync::Mutex::new(None),
            last_lock_clock_minute: None,
            pressure_governor: PressureGovernor::new(),
            pending_brightness_save_at: None,
            precompiled_tiling_keys,
            window_id_to_index: HashMap::new(),
            surface_id_to_window_id: HashMap::new(),
            prev_pointer_output: None,
            output_serials: HashMap::new(),
            pending_drm_mode_changes: Vec::new(),
            mru_windows: Vec::new(),
            show_desktop_hidden: Vec::new(),
            scratchpad_windows: Vec::new(),
            saved_gaps: None,
            session_env_exported: false,
            ui_supervisor: None,
            is_nested_or_headless: false,
            global_brightness: brightness_cfg.global,
            output_brightness: brightness_cfg.outputs,
            last_power_button_at: None,
            last_sleep_or_resume_at: None,
            snapshot_dirty: true,
            workarea_dirty: true,
            dirty_outputs: HashSet::new(),
            needs_redraw: true,
            should_quit: false,
            #[cfg(test)]
            skip_hidden_helper_pid_check: false,
        }
    }

    pub fn reload_keybindings_if_changed(&mut self) {
        if self.keybindings.reload_if_changed() {
            tracing::info!("reloaded user keybindings from keybindings.json");
        }
    }

    pub fn reload_gestures_if_changed(&mut self) {
        if self.gestures.reload_if_changed() {
            tracing::info!("reloaded user gestures from gestures.json");
        }
    }

    pub fn cancel_mouse_gesture(&mut self) {
        let had_active = self.mouse_gesture.take().is_some();
        self.mouse_gesture_wheel_v120 = 0.0;
        self.mouse_gesture_wheel_px = 0.0;
        self.mouse_gesture_wheel_last = None;
        if self.overlays.mouse_gesture.take().is_some() || had_active {
            self.overlays.bump();
            self.overlays.clear_cache_if_idle();
            self.needs_redraw = true;
        }
    }

    pub fn register_libinput_device(&mut self, mut device: smithay::reexports::input::Device) {
        apply_libinput_device_config(&mut device, &self.settings.touchpad, &self.settings.mouse);
        if !self.libinput_devices.iter().any(|d| d == &device) {
            self.libinput_devices.push(device);
        }
    }

    pub fn unregister_libinput_device(&mut self, device: &smithay::reexports::input::Device) {
        self.libinput_devices.retain(|d| d != device);
    }

    pub fn reapply_libinput_settings(&mut self) {
        let touchpad = self.settings.touchpad.clone();
        let mouse = self.settings.mouse.clone();
        for dev in &mut self.libinput_devices {
            apply_libinput_device_config(dev, &touchpad, &mouse);
        }
    }

    pub fn notify_screen_lock_changed(&self, active: bool) {
        if let Some(tx) = &self.dbus_signal_tx {
            let _ = tx.send(crate::dbus::DbusSignal::ScreenSaverActiveChanged(active));
        }
    }

    pub fn notify_user_activity(&mut self) {
        self.idle_notifier_state.notify_activity(&self.seat);
        let now = Instant::now();
        let should_send = {
            let mut last = self
                .last_activity_dbus_sent
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) {
                *last = Some(now);
                true
            } else {
                false
            }
        };
        if should_send {
            if let Some(tx) = &self.dbus_signal_tx {
                let _ = tx.send(crate::dbus::DbusSignal::UserActivity);
            }
        }
    }

    pub fn screenshot_done_tx(&mut self) -> smithay::reexports::calloop::channel::Sender<std::path::PathBuf> {
        if let Some(tx) = &self.screenshot_done_tx {
            return tx.clone();
        }
        let (tx, rx) = smithay::reexports::calloop::channel::channel::<std::path::PathBuf>();
        if let Err(err) = self.loop_handle.insert_source(rx, |event, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg(saved) = event {
                state.emit_screenshot_notification(&saved);
            }
        }) {
            tracing::warn!("failed to register screenshot done channel: {err}");
        }
        self.screenshot_done_tx = Some(tx.clone());
        tx
    }

    pub fn poll_ipc_clients(&mut self) {
        let Some(mut ipc) = self.ipc.take() else {
            return;
        };
        let cmds = ipc.poll_io_with_handle(&self.loop_handle, |st: &mut RingoState| {
            st.poll_ipc_clients();
        });
        self.ipc = Some(ipc);
        for cmd in cmds {
            self.apply_ipc_command(cmd);
        }
    }

    pub fn mark_output_dirty(&mut self, name: &str) {
        if !name.is_empty() {
            self.dirty_outputs.insert(name.to_string());
        }
    }

    pub fn is_window_effective_fullscreen(
        &self,
        rw: &RingoWindow,
        out_geo: Rectangle<i32, Logical>,
    ) -> bool {
        let app_id = rw.app_id();
        if rw.is_hidden_helper()
            || is_spotlight_window(&app_id)
            || is_desktop_icons_window(&app_id)
            || is_shell_ui_window(&app_id)
            || rw.is_override_redirect()
        {
            return false;
        }
        if rw.is_fullscreen() {
            return true;
        }
        if rw.ssd_height() != 0 || !(rw.is_x11() || rw.is_vm_or_steam_game_cached()) {
            return false;
        }
        let last_rect = rw
            .meta
            .lock()
            .map(|m| m.last_rect)
            .unwrap_or(RectI32::default());
        if rect_covers_output(last_rect, out_geo) {
            return true;
        }
        if let Some(elem) = self.space_window_for(rw) {
            if let Some(loc) = self.space.element_location(&elem) {
                let geo = elem.geometry();
                let (cw, ch) = rw.current_size();
                let elem_rect = RectI32::new(loc.x, loc.y, geo.size.w.max(cw), geo.size.h.max(ch));
                return rect_covers_output(elem_rect, out_geo);
            }
        }
        false
    }

    pub fn output_has_effective_fullscreen(&self, out_name: &str) -> bool {
        let Some(out) = self.outputs.iter().find(|o| o.name() == out_name) else {
            return false;
        };
        let Some(out_geo) = self.space.output_geometry(out) else {
            return false;
        };
        let out_ws = self.workspace_for_output(out_name);
        self.windows.iter().any(|w| {
            let on_active = w
                .meta
                .lock()
                .map(|m| m.monitor == out_name && m.workspace == out_ws && !m.minimized)
                .unwrap_or(false);
            on_active && self.is_window_effective_fullscreen(w, out_geo)
        })
    }

    pub fn output_has_active_game_or_vm(&self, out_name: &str) -> bool {
        let out_ws = self.workspace_for_output(out_name);
        self.windows.iter().any(|w| {
            let on_active = w
                .meta
                .lock()
                .map(|m| m.monitor == out_name && m.workspace == out_ws && !m.minimized)
                .unwrap_or(false);
            on_active && w.is_vm_or_steam_game_cached()
        })
    }

    pub fn mark_surface_dirty(&mut self, surface: &WlSurface) {
        if self.snapshot_dirty || self.animations.is_animating() {
            self.needs_redraw = true;
            return;
        }
        let mut cur = surface.clone();
        for _ in 0..16 {
            if let Some(win) = self.ringo_window_by_surface(&cur) {
                if win.is_hidden_helper() {
                    return;
                }
                if let Some(elem) = self.space_window_for(win) {
                    let outs = self.space.outputs_for_element(&elem);
                    if outs.len() == 1 {
                        self.mark_output_dirty(&outs[0].name());
                        return;
                    }
                } else {
                    let (mon, ws, minimized) = win
                        .meta
                        .lock()
                        .map(|m| (m.monitor.clone(), m.workspace, m.minimized))
                        .unwrap_or_default();
                    if !minimized && !mon.is_empty() && self.workspace_for_output(&mon) == ws {
                        self.mark_output_dirty(&mon);
                        return;
                    }
                }
                self.needs_redraw = true;
                return;
            }
            if let Some((out, _, _)) = self
                .layer_surfaces
                .iter()
                .find(|(_, ls, _)| ls.wl_surface() == &cur)
            {
                self.mark_output_dirty(&out.name());
                return;
            }
            let Some(parent) = smithay::wayland::compositor::get_parent(&cur) else {
                break;
            };
            cur = parent;
        }
        self.needs_redraw = true;
    }

    pub fn rebuild_window_indices(&mut self) {
        self.window_id_to_index.clear();
        self.surface_id_to_window_id.clear();
        self.window_id_to_index.reserve(self.windows.len());
        self.surface_id_to_window_id.reserve(self.windows.len());
        for (idx, rw) in self.windows.iter().enumerate() {
            self.window_id_to_index.insert(rw.id, idx);
            if let Some(wl) = rw.as_wayland() {
                wl.user_data().insert_if_missing(|| RingoWindowIdTag(rw.id));
                if let Some(surf) = wl.wl_surface() {
                    self.surface_id_to_window_id.insert(surf.id(), rw.id);
                }
            } else if let Some(elem) = self.space.elements().find(|e| rw.matches_space_window(e)) {
                elem.user_data().insert_if_missing(|| RingoWindowIdTag(rw.id));
                if let Some(surf) = elem.wl_surface() {
                    self.surface_id_to_window_id.insert(surf.id(), rw.id);
                }
            }
        }
    }

    pub fn ringo_window_by_id(&self, id: u64) -> Option<&RingoWindow> {
        if let Some(&idx) = self.window_id_to_index.get(&id) {
            if let Some(rw) = self.windows.get(idx) {
                if rw.id == id {
                    return Some(rw);
                }
            }
        }
        self.windows.iter().find(|w| w.id == id)
    }

    pub fn ringo_window_by_surface(&self, surface: &WlSurface) -> Option<&RingoWindow> {
        if let Some(&id) = self.surface_id_to_window_id.get(&surface.id()) {
            if let Some(rw) = self.ringo_window_by_id(id) {
                if rw.wl_surface().as_ref() == Some(surface) {
                    return Some(rw);
                }
            }
        }
        self.windows.iter().find(|w| w.wl_surface().as_ref() == Some(surface))
    }

    pub fn flush_pending_brightness_save(&mut self) {
        if self.pending_brightness_save_at.take().is_some() {
            save_brightness_state(&BrightnessStateFile {
                global: self.global_brightness,
                outputs: self.output_brightness.clone(),
            });
        }
    }

    pub fn update_pressure_level(&mut self, overrun_ratio: f32) {
        let prev = self.pressure_governor.level();
        if let Some(next) = self.pressure_governor.update(overrun_ratio) {
            if next > prev && matches!(next, PressureLevel::Elevated | PressureLevel::Critical) {
                self.swash_cache = SwashCache::new();
                tracing::debug!("pressure escalated {:?} -> {:?}, trimmed swash cache", prev, next);
            }
        }
    }

    pub fn apply_loaded_settings(
        &mut self,
        gen: u64,
        appearance: AppearanceMode,
        new_settings: RingoSettingsSnapshot,
        predecoded_wp: Option<crate::render::wallpaper::PredecodedWallpaper>,
    ) {
        if gen != self.settings_reload_gen {
            return;
        }
        let was_tiling_mode = self.tiling.settings.tiling_window_mode;
        let old_xkb_layout = self.settings.xkb_layout.clone();
        let old_xkb_model = self.settings.xkb_model.clone();
        let old_touchpad = self.settings.touchpad.clone();
        let old_mouse = self.settings.mouse.clone();
        self.settings = new_settings;
        if self.settings.touchpad != old_touchpad || self.settings.mouse != old_mouse {
            self.reapply_libinput_settings();
        }
        self.tiling.update_settings(self.settings.tiling.clone());
        self.precompiled_tiling_keys =
            crate::input::PrecompiledTilingBindings::from_settings(&self.settings.tiling);
        self.animations.enabled = self.settings.enable_animations;
        if !was_tiling_mode && self.tiling.settings.tiling_window_mode {
            self.tiling.popup = None;
            self.retile_all_active_outputs();
        }
        if self.settings.xkb_layout != old_xkb_layout
            || self.settings.xkb_model != old_xkb_model
        {
            let new_layout = self.settings.xkb_layout.clone();
            let new_model = self.settings.xkb_model.clone();
            if let Some(kb) = self.seat.get_keyboard() {
                let xkb_config = smithay::input::keyboard::XkbConfig {
                    layout: &new_layout,
                    model: &new_model,
                    ..Default::default()
                };
                match kb.set_xkb_config(self, xkb_config) {
                    Ok(()) => tracing::info!(
                        "updated keyboard layout to {new_layout} (model {new_model})"
                    ),
                    Err(err) => tracing::warn!(
                        "failed to update keyboard layout to {new_layout}/{new_model}: {err}"
                    ),
                }
            }
        }
        if self.glass_config.appearance == appearance {
            if let Some(wp) = predecoded_wp {
                self.wallpaper.install_predecoded(wp);
            }
        }
        self.overlays.bump();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    fn settings_reload_tx(
        &mut self,
    ) -> smithay::reexports::calloop::channel::Sender<(
        u64,
        AppearanceMode,
        RingoSettingsSnapshot,
        Option<crate::render::wallpaper::PredecodedWallpaper>,
    )> {
        if let Some(tx) = &self.settings_reload_tx {
            return tx.clone();
        }
        let (tx, rx) = smithay::reexports::calloop::channel::channel();
        if let Err(err) = self.loop_handle.insert_source(rx, |event, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg((gen, app, settings, wp)) = event {
                state.apply_loaded_settings(gen, app, settings, wp);
            }
        }) {
            tracing::warn!("failed to register settings reload channel: {err}");
        }
        self.settings_reload_tx = Some(tx.clone());
        tx
    }

    pub fn next_housekeeping_deadline(&self, now: Instant) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |t: Instant| {
            earliest = Some(match earliest {
                Some(prev) => prev.min(t),
                None => t,
            });
        };
        if let Some(t) = self.pending_brightness_save_at {
            consider(t);
        }
        for &(_, deadline) in &self.pending_global_removals {
            consider(deadline);
        }
        if let Some(drag) = &self.tiling.drag {
            if let Some(deadline) = drag.monitor_grace_until {
                consider(deadline);
            }
            if let Some(started) = drag.top_edge_hold_started {
                if !drag.top_edge_toggled && !drag.picker_visible {
                    consider(started + Duration::from_millis(self.tiling.settings.toggle_maximize_tophalf_timer_ms));
                }
            }
        }
        if let Some((_, started)) = self.tiling.focus_hint_flash {
            if self.tiling.settings.focus_hint == 1 || self.tiling.settings.focus_hint == 2 {
                let end = started + Duration::from_millis(360);
                if end > now {
                    consider((now + Duration::from_millis(16)).min(end));
                } else {
                    consider(now);
                }
            }
        }
        if self.overlays.locked {
            let secs_into_min = chrono::Utc::now().timestamp().rem_euclid(60) as u64;
            let wait_secs = (60 - secs_into_min).max(1);
            consider(now + Duration::from_secs(wait_secs));
        }
        earliest
    }

    pub fn set_output_serial(&mut self, name: &str, serial: String) {
        if !serial.is_empty() {
            self.output_serials.insert(name.to_string(), serial);
        }
    }

    pub(crate) fn sync_dbus_monitor_transforms(&self) {
        if let Some(tx) = &self.dbus_signal_tx {
            let mut map = HashMap::new();
            for out in &self.outputs {
                let code = match out.current_transform() {
                    smithay::utils::Transform::Normal => 0,
                    smithay::utils::Transform::_90 => 1,
                    smithay::utils::Transform::_180 => 2,
                    smithay::utils::Transform::_270 => 3,
                    smithay::utils::Transform::Flipped => 4,
                    smithay::utils::Transform::Flipped90 => 5,
                    smithay::utils::Transform::Flipped180 => 6,
                    smithay::utils::Transform::Flipped270 => 7,
                };
                map.insert(out.name(), code);
            }
            let _ = tx.send(crate::dbus::DbusSignal::UpdateMonitorTransforms(map));
        }
    }

    pub(crate) fn sync_dbus_monitor_modes(&self) {
        let Some(tx) = &self.dbus_signal_tx else {
            return;
        };
        let mut map: HashMap<String, Vec<crate::dbus::OutputModeInfo>> = HashMap::new();
        for out in &self.outputs {
            let cur = out.current_mode();
            let pref = out.preferred_mode();
            let mut modes = out.modes();
            if let Some(c) = cur {
                if !modes.iter().any(|m| *m == c) {
                    modes.push(c);
                }
            }
            modes.sort_by(|a, b| {
                let area_a = i64::from(a.size.w) * i64::from(a.size.h);
                let area_b = i64::from(b.size.w) * i64::from(b.size.h);
                area_b
                    .cmp(&area_a)
                    .then_with(|| b.size.w.cmp(&a.size.w))
                    .then_with(|| b.refresh.cmp(&a.refresh))
            });
            let mut dedup: Vec<crate::dbus::OutputModeInfo> = Vec::new();
            for m in modes {
                let is_cur = cur.is_some_and(|c| c == m);
                let is_pref = pref.is_some_and(|p| p == m);
                let key_hz = (m.refresh + 5) / 10;
                if let Some(existing) = dedup.iter_mut().find(|e| {
                    e.width == m.size.w
                        && e.height == m.size.h
                        && ((e.refresh_mhz + 5) / 10) == key_hz
                }) {
                    if is_cur {
                        existing.refresh_mhz = m.refresh;
                        existing.is_current = true;
                    }
                    existing.is_preferred |= is_pref;
                } else {
                    dedup.push(crate::dbus::OutputModeInfo {
                        width: m.size.w,
                        height: m.size.h,
                        refresh_mhz: m.refresh,
                        is_current: is_cur,
                        is_preferred: is_pref,
                    });
                }
            }
            map.insert(out.name(), dedup);
        }
        let _ = tx.send(crate::dbus::DbusSignal::UpdateMonitorModes(map));
    }

    pub(crate) fn notify_monitors_changed(&self) {
        if let Some(tx) = &self.dbus_signal_tx {
            let _ = tx.send(crate::dbus::DbusSignal::MonitorsChanged);
        }
    }

    pub fn apply_monitors_config(&mut self, req: crate::dbus::ApplyMonitorsRequest) -> Result<(), String> {
        if req.logical_monitors.is_empty() {
            return Err("少なくとも 1 台のモニター構成が必要です".into());
        }

        fn parse_mode_id(mode_id: &str) -> Option<(i32, i32, i32)> {
            let (w_s, rest) = mode_id.trim().split_once('x')?;
            let (h_s, r_s) = rest.split_once('@')?;
            let w: i32 = w_s.parse().ok()?;
            let h: i32 = h_s.parse().ok()?;
            let rate: f64 = r_s.parse().ok()?;
            if w <= 0 || h <= 0 || !rate.is_finite() || rate <= 0.0 {
                return None;
            }
            Some((w, h, (rate * 1000.0).round() as i32))
        }

        fn u32_to_smithay_transform(t: u32) -> Result<smithay::utils::Transform, String> {
            match t {
                0 => Ok(smithay::utils::Transform::Normal),
                1 => Ok(smithay::utils::Transform::_90),
                2 => Ok(smithay::utils::Transform::_180),
                3 => Ok(smithay::utils::Transform::_270),
                4 => Ok(smithay::utils::Transform::Flipped),
                5 => Ok(smithay::utils::Transform::Flipped90),
                6 => Ok(smithay::utils::Transform::Flipped180),
                7 => Ok(smithay::utils::Transform::Flipped270),
                _ => Err(format!("無効な向き指定です: {t}")),
            }
        }

        fn u32_to_ipc_transform(t: u32) -> ringo_ipc::MonitorTransform {
            match t {
                1 => ringo_ipc::MonitorTransform::Rotate90,
                2 => ringo_ipc::MonitorTransform::Rotate180,
                3 => ringo_ipc::MonitorTransform::Rotate270,
                4 => ringo_ipc::MonitorTransform::Flipped,
                5 => ringo_ipc::MonitorTransform::Flipped90,
                6 => ringo_ipc::MonitorTransform::Flipped180,
                7 => ringo_ipc::MonitorTransform::Flipped270,
                _ => ringo_ipc::MonitorTransform::Normal,
            }
        }

        fn resolve_output_mode(out: &Output, mode_id: &str) -> Result<smithay::output::Mode, String> {
            if mode_id.trim().is_empty() {
                return out
                    .current_mode()
                    .ok_or_else(|| format!("出力 {} の現在モードを取得できません", out.name()));
            }
            let Some((tw, th, tmhz)) = parse_mode_id(mode_id) else {
                return Err(format!("無効なモード ID です: {mode_id}"));
            };
            let mut candidates = out.modes();
            if let Some(cur) = out.current_mode() {
                if !candidates.iter().any(|m| *m == cur) {
                    candidates.push(cur);
                }
            }
            candidates
                .into_iter()
                .filter(|m| m.size.w == tw && m.size.h == th)
                .min_by_key(|m| m.refresh.abs_diff(tmhz))
                .ok_or_else(|| format!("出力 {} にモード {mode_id} が見つかりません", out.name()))
        }

        struct ResolvedLogicalEntry {
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            scale: f64,
            transform_u32: u32,
            transform: smithay::utils::Transform,
            primary: bool,
            outputs: Vec<(Output, smithay::output::Mode)>,
        }

        let mut seen_connectors: HashSet<String> = HashSet::new();
        let mut entries: Vec<ResolvedLogicalEntry> = Vec::with_capacity(req.logical_monitors.len());
        let mut primary_count = 0usize;

        for lm in &req.logical_monitors {
            if !lm.scale.is_finite() || !(0.5..=4.0).contains(&lm.scale) {
                return Err(format!("無効な拡大率です: {}", lm.scale));
            }
            if lm.monitors.is_empty() {
                return Err("論理モニターに出力が含まれていません".into());
            }
            if lm.primary {
                primary_count += 1;
            }
            let transform = u32_to_smithay_transform(lm.transform)?;
            let mut resolved_outputs: Vec<(Output, smithay::output::Mode)> =
                Vec::with_capacity(lm.monitors.len());
            for (conn, mode_id) in &lm.monitors {
                let norm = ringo_ipc::normalize_connector_name(conn);
                let out = self
                    .outputs
                    .iter()
                    .find(|o| o.name() == *conn)
                    .or_else(|| {
                        self.outputs
                            .iter()
                            .find(|o| ringo_ipc::normalize_connector_name(&o.name()) == norm)
                    })
                    .cloned()
                    .ok_or_else(|| format!("不明な出力コネクタです: {conn}"))?;
                if !seen_connectors.insert(out.name()) {
                    return Err(format!("出力コネクタが重複しています: {}", out.name()));
                }
                let mode = resolve_output_mode(&out, mode_id)?;
                resolved_outputs.push((out, mode));
            }
            let first_mode = resolved_outputs[0].1;
            let rot_size = transform.transform_size(first_mode.size);
            let lw = ((rot_size.w as f64) / lm.scale).ceil().max(1.0) as i32;
            let lh = ((rot_size.h as f64) / lm.scale).ceil().max(1.0) as i32;
            entries.push(ResolvedLogicalEntry {
                x: lm.x,
                y: lm.y,
                w: lw,
                h: lh,
                scale: lm.scale,
                transform_u32: lm.transform,
                transform,
                primary: lm.primary,
                outputs: resolved_outputs,
            });
        }

        if primary_count > 1 {
            return Err("プライマリ画面を複数指定できません".into());
        }

        for i in 0..entries.len() {
            for j in (i + 1)..entries.len() {
                let a = &entries[i];
                let b = &entries[j];
                let overlaps = a.x < b.x + b.w
                    && a.x + a.w > b.x
                    && a.y < b.y + b.h
                    && a.y + a.h > b.y;
                if overlaps {
                    return Err("モニター配置が重なっています".into());
                }
            }
        }

        let min_x = entries.iter().map(|e| e.x).min().unwrap_or(0);
        let min_y = entries.iter().map(|e| e.y).min().unwrap_or(0);
        for e in &mut entries {
            e.x -= min_x;
            e.y -= min_y;
        }

        // method == 0 is VERIFY in Mutter DisplayConfig.
        if req.method == 0 {
            return Ok(());
        }

        let old_geos: HashMap<String, Rectangle<i32, Logical>> = self
            .outputs
            .iter()
            .filter_map(|o| self.space.output_geometry(o).map(|g| (o.name(), g)))
            .collect();

        let mut next_primary: Option<String> = None;
        for entry in &entries {
            let rounded = entry.scale.round();
            let out_scale = if (entry.scale - rounded).abs() < 1e-3 && rounded >= 1.0 {
                smithay::output::Scale::Integer(rounded as i32)
            } else {
                smithay::output::Scale::Fractional(entry.scale)
            };
            for (out, mode) in &entry.outputs {
                let out_name = out.name();
                if entry.primary && next_primary.is_none() {
                    next_primary = Some(out_name.clone());
                }
                let prev_mode = out.current_mode();
                let mode_changed = prev_mode.is_none_or(|pm| pm != *mode);
                if mode_changed {
                    self.pending_drm_mode_changes.push((out_name.clone(), *mode));
                }
                out.change_current_state(
                    Some(*mode),
                    Some(entry.transform),
                    Some(out_scale),
                    Some((entry.x, entry.y).into()),
                );
                self.space.map_output(out, (entry.x, entry.y));
                self.fbo_pool.ensure_output(
                    &out_name,
                    mode.size.w.max(1) as u32,
                    mode.size.h.max(1) as u32,
                );
            }
        }

        if let Some(prim) = next_primary {
            self.primary_output_name = Some(prim);
        } else if self
            .primary_output_name
            .as_deref()
            .is_none_or(|cur| !self.outputs.iter().any(|o| o.name() == cur))
        {
            self.primary_output_name = entries
                .first()
                .and_then(|e| e.outputs.first())
                .map(|(o, _)| o.name());
        }

        let (mw, mh) = self.max_output_physical_size();
        self.wallpaper.set_max_output_size(mw, mh);

        self.translate_windows_after_layout_change(&old_geos);

        crate::input::clamp_pointer(self);
        self.reconcile_workspaces();
        self.sync_dbus_monitor_transforms();
        self.sync_dbus_monitor_modes();
        self.workarea_dirty = true;
        self.needs_redraw = true;
        let snap = self.build_snapshot();
        self.emit_event(snap);
        self.snapshot_dirty = false;
        self.notify_monitors_changed();

        let should_persist = req.method == 2
            && (!self.is_nested_or_headless
                || std::env::var_os("RINGO_MONITORS_XML_PATH")
                    .is_some_and(|v| !v.is_empty()));
        if should_persist {
            if let Some(path) = ringo_ipc::monitors_xml_path() {
                let cfg = ringo_ipc::MonitorConfig {
                    layout_mode: "logical".to_string(),
                    logical_monitors: entries
                        .iter()
                        .map(|e| ringo_ipc::LogicalMonitorConfig {
                            x: e.x,
                            y: e.y,
                            scale: e.scale,
                            primary: e.primary,
                            transform: u32_to_ipc_transform(e.transform_u32),
                            monitors: e
                                .outputs
                                .iter()
                                .map(|(out, mode)| {
                                    let out_name = out.name();
                                    let props = out.physical_properties();
                                    let serial = self
                                        .output_serials
                                        .get(&out_name)
                                        .cloned()
                                        .unwrap_or_default();
                                    (
                                        ringo_ipc::MonitorSpec {
                                            connector: out_name,
                                            vendor: props.make,
                                            product: props.model,
                                            serial,
                                        },
                                        ringo_ipc::MonitorModeSpec {
                                            width: mode.size.w,
                                            height: mode.size.h,
                                            rate: mode.refresh as f64 / 1000.0,
                                        },
                                    )
                                })
                                .collect(),
                        })
                        .collect(),
                };
                let existing = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|raw| ringo_ipc::parse_monitors_xml(&raw).ok())
                    .unwrap_or_default();
                let updated = ringo_ipc::upsert_monitors_config(&existing, cfg);
                if let Err(err) = ringo_ipc::save_monitors_xml(&path, &updated) {
                    tracing::warn!("failed to save monitors.xml at {}: {err}", path.display());
                }
            }
        }

        Ok(())
    }

    pub fn emit_screenshot_notification(&mut self, saved: &std::path::Path) {
        let name = saved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Screenshot.png");
        self.emit_event(CompositorEvent::NotificationAdded(NotificationItem {
            id: 0x7000_0000 | (self.start_time.elapsed().as_millis() as u32 & 0x0fff_ffff),
            app_name: "スクリーンショット".to_string(),
            app_icon: "applets-screenshooter-symbolic".to_string(),
            summary: "スクリーンショットを保存しました".to_string(),
            body: format!("{name} ({})", saved.display()),
            actions: Vec::new(),
            urgency: 1,
            expire_timeout_ms: 4000,
            timestamp_unix: chrono::Utc::now().timestamp(),
            resident: false,
            transient: true,
            desktop_entry: None,
        }));
    }

    pub fn resolve_window_pid(&self, rw: &RingoWindow) -> Option<u32> {
        rw.pid().or_else(|| {
            rw.wl_surface()
                .and_then(|s| self.display_handle.get_client(s.id()).ok())
                .and_then(|c| c.get_credentials(&self.display_handle).ok())
                .map(|cred| cred.pid as u32)
        })
    }

    pub fn is_hidden_helper_candidate(&self, rw: &RingoWindow) -> bool {
        if !is_youtube_gemini_helper_class(&rw.app_id(), &rw.wm_class_instance()) {
            return false;
        }
        #[cfg(test)]
        if self.skip_hidden_helper_pid_check {
            return true;
        }
        let cached = rw.meta.lock().ok().and_then(|m| m.cached_pid);
        let Some(pid) = cached.or_else(|| self.resolve_window_pid(rw)) else {
            return false;
        };
        if let Ok(mut meta) = rw.meta.lock() {
            if meta.cached_pid.is_none() {
                meta.cached_pid = Some(pid);
            }
        }
        let matched = is_youtube_desktop_pid(pid);
        tracing::debug!(
            window_id = rw.id,
            pid,
            app_id = %rw.app_id(),
            matched,
            "evaluated YouTube hidden helper candidate"
        );
        matched
    }

    pub fn sync_hidden_helper_state(&mut self, rw: &RingoWindow) -> bool {
        if rw.is_hidden_helper() {
            return true;
        }
        if !self.is_hidden_helper_candidate(rw) {
            return false;
        }
        let (was_committed, ws, mon, tiled_rect, last_rect) = rw
            .meta
            .lock()
            .map(|mut m| {
                let prev = (
                    m.first_buffer_committed,
                    m.workspace,
                    m.monitor.clone(),
                    m.tiled_rect,
                    m.last_rect,
                );
                m.hidden_helper = true;
                m.minimized = true;
                m.tiled = TiledState::None;
                m.is_tiled = false;
                m.tiled_rect = None;
                m.tile_workarea = None;
                m.saved_floating_rect = None;
                prev
            })
            .unwrap_or((false, 0, String::new(), None, RectI32::default()));

        self.animations.remove_window(rw.id);
        self.tiling.clear_window(rw.id);
        if tiled_rect.is_some() && self.tiling.settings.tiling_window_mode {
            self.reclaim_tiling_mode_on_leave(ws, &mon, tiled_rect);
        }
        self.mru_windows.retain(|&w| w != rw.id);
        self.show_desktop_hidden.retain(|&w| w != rw.id);
        self.scratchpad_windows.retain(|&w| w != rw.id);
        if self.tiling.focus_hint_flash.is_some_and(|(fid, _)| fid == rw.id) {
            self.tiling.focus_hint_flash = None;
        }
        if let Some(elem) = self.space_window_for(rw) {
            self.map_window_at_bottom(&elem, (last_rect.x, last_rect.y));
        }
        rw.set_activated(false);
        let was_focused = self.focused_window_id == Some(rw.id);
        if was_focused {
            self.focused_window_id = self.next_focus_candidate(rw.id, None);
            if let Some(next_id) = self.focused_window_id {
                self.focus_window_internal(next_id, false);
            } else if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
        if was_committed || tiled_rect.is_some() || was_focused {
            self.snapshot_dirty = true;
            self.needs_redraw = true;
            self.reconcile_workspaces();
        }
        true
    }

    pub fn visible_window_workspaces(&self) -> Vec<usize> {
        self.windows
            .iter()
            .filter(|w| !w.is_hidden_helper())
            .map(|w| w.workspace())
            .collect()
    }

    /// Returns windows ordered most-recently-focused first (for Alt+Tab / Super+Tab).
    pub fn mru_ordered_windows(&self) -> Vec<RingoWindow> {
        let mut ordered: Vec<RingoWindow> = Vec::with_capacity(self.windows.len());
        for &id in &self.mru_windows {
            if let Some(w) = self.windows.iter().find(|w| w.id == id) {
                if !w.is_hidden_helper() && !is_desktop_icons_window(&w.app_id()) {
                    ordered.push(w.clone());
                }
            }
        }
        for w in self.windows.iter().rev() {
            if !w.is_hidden_helper()
                && !is_desktop_icons_window(&w.app_id())
                && !ordered.iter().any(|o| o.id == w.id)
            {
                ordered.push(w.clone());
            }
        }
        ordered
    }

    /// Toggles macOS Show Desktop (`Super+D`): hides all normal windows on visible workspaces,
    /// and restores them on the next invocation.
    pub fn toggle_show_desktop(&mut self) {
        if !self.show_desktop_hidden.is_empty() {
            let restore_ids = std::mem::take(&mut self.show_desktop_hidden);
            let mut last_restored = None;
            for id in restore_ids {
                if let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() {
                    if rw.is_hidden_helper() {
                        continue;
                    }
                    if let Ok(mut m) = rw.meta.lock() {
                        m.minimized = false;
                    }
                    let mon = rw.meta.lock().map(|m| m.monitor.clone()).ok();
                    let target = self.dock_rect_for_monitor(&rw.app_id(), mon.as_deref());
                    self.animations.start_window_on_output(
                        id,
                        WindowAnimKind::Unminimize,
                        target,
                        mon.unwrap_or_default(),
                    );
                    last_restored = Some(id);
                }
            }
            if let Some(id) = last_restored {
                self.focus_window(id);
            }
        } else {
            let to_hide: Vec<RingoWindow> = self
                .windows
                .iter()
                .filter(|w| {
                    !w.is_hidden_helper()
                        && !w.is_minimized()
                        && self.is_workspace_visible(w.workspace())
                        && !is_desktop_icons_window(&w.app_id())
                })
                .cloned()
                .collect();
            if to_hide.is_empty() {
                return;
            }
            for rw in to_hide {
                let id = rw.id;
                let app_id = rw.app_id();
                let mon = rw.meta.lock().map(|m| m.monitor.clone()).ok();
                if let Ok(mut m) = rw.meta.lock() {
                    m.minimized = true;
                }
                let target = self.dock_rect_for_monitor(&app_id, mon.as_deref());
                self.animations.start_window_on_output(
                    id,
                    WindowAnimKind::Minimize,
                    target,
                    mon.unwrap_or_default(),
                );
                self.show_desktop_hidden.push(id);
            }
            self.focused_window_id = None;
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Force-terminates a hung application process (`ForceQuit` dialog / `Super+Alt+Escape`),
    /// matching macOS Force Quit (`SIGKILL` + fallback close).
    pub fn force_kill_window(&mut self, id: u64) {
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        if is_shell_ui_window(&rw.app_id()) {
            rw.send_close();
            return;
        }
        let pid = rw.pid().or_else(|| {
            rw.wl_surface()
                .and_then(|s| self.display_handle.get_client(s.id()).ok())
                .and_then(|c| c.get_credentials(&self.display_handle).ok())
                .map(|cred| cred.pid as u32)
        });
        let self_pid = std::process::id();
        if let Some(p) = pid {
            if p > 1 && p != self_pid {
                tracing::warn!("Force-killing window id={id} app={} pid={p}", rw.app_id());
                unsafe {
                    libc::kill(p as libc::pid_t, libc::SIGKILL);
                }
                return;
            }
        }
        rw.send_close();
    }

    /// Sends `popup_done` in leaf-to-root (child-before-parent) order to open `xdg_popup`s
    /// that are NOT ancestors of `clicked_root`, preventing `NotTheTopmostPopup` protocol errors
    /// when nested submenus (e.g. tray/panel/desktop menus) are clicked or dismissed.
    pub fn dismiss_open_popups(&mut self, clicked_root: Option<&WlSurface>) -> bool {
        use smithay::desktop::PopupKind;
        let mut keep_keys: HashSet<u64> = HashSet::new();
        if let Some(start) = clicked_root {
            let mut cur = Some(start.clone());
            let mut depth = 0usize;
            while let Some(surf) = cur {
                if depth > 16 {
                    break;
                }
                depth += 1;
                keep_keys.insert(crate::render::wl_surface_key(&surf));
                if let Some(sub_parent) = smithay::wayland::compositor::get_parent(&surf) {
                    cur = Some(sub_parent);
                    continue;
                }
                if let Some(PopupKind::Xdg(xdg)) = self.popups.find_popup(&surf) {
                    cur = xdg.get_parent_surface();
                    continue;
                }
                break;
            }
        }

        let mut to_dismiss = Vec::new();
        for (_, ls, _) in &self.layer_surfaces {
            let parent_wl = ls.wl_surface();
            // Collect popups in root-to-leaf order, then reverse so deepest child popups
            // are dismissed strictly before their parent popups.
            let mut branch: Vec<_> = PopupManager::popups_for_surface(parent_wl)
                .filter_map(|(popup, _)| match popup {
                    PopupKind::Xdg(xdg) => {
                        let key = crate::render::wl_surface_key(xdg.wl_surface());
                        if keep_keys.contains(&key) {
                            None
                        } else {
                            Some(xdg)
                        }
                    }
                    _ => None,
                })
                .collect();
            branch.reverse();
            to_dismiss.extend(branch);
        }
        for win in self.space.elements() {
            if let Some(wl) = win.toplevel().map(|t| t.wl_surface()) {
                let mut branch: Vec<_> = PopupManager::popups_for_surface(wl)
                    .filter_map(|(popup, _)| match popup {
                        PopupKind::Xdg(xdg) => {
                            let key = crate::render::wl_surface_key(xdg.wl_surface());
                            if keep_keys.contains(&key) {
                                None
                            } else {
                                Some(xdg)
                            }
                        }
                        _ => None,
                    })
                    .collect();
                branch.reverse();
                to_dismiss.extend(branch);
            }
        }
        let dismissed = !to_dismiss.is_empty();
        for xdg in to_dismiss {
            let _ = xdg.send_popup_done();
        }
        if dismissed {
            self.needs_redraw = true;
        }
        dismissed
    }

    /// Returns true if Control Center, Notification Center, or an expanded Notch is currently open.
    pub fn has_dismissable_chrome_overlay(&self) -> bool {
        self.layer_surfaces.iter().any(|(_, ls, ns)| {
            let skey = crate::render::wl_surface_key(ls.wl_surface());
            match ns.as_str() {
                "ringo-glass-control-center" | "ringo-glass-notifications" => {
                    self.layer_has_buffer.contains(&skey)
                }
                "ringo-notch" => self
                    .layer_last_rects
                    .get(&skey)
                    .is_some_and(|r| r.height > 64),
                _ => false,
            }
        })
    }

    pub fn max_output_physical_size(&self) -> (u32, u32) {
        let mut max_w = 0u32;
        let mut max_h = 0u32;
        for out in &self.outputs {
            if let Some(m) = out.current_mode() {
                max_w = max_w.max(m.size.w.max(0) as u32);
                max_h = max_h.max(m.size.h.max(0) as u32);
            }
        }
        if max_w == 0 || max_h == 0 {
            (1920, 1080)
        } else {
            (max_w, max_h)
        }
    }

    pub fn add_output(&mut self, output: Output, location: Point<i32, Logical>, primary: bool) {
        let name = output.name();
        if self.outputs.iter().any(|o| o.name() == name) {
            self.remove_output_by_name(&name);
        }
        let size = output
            .current_mode()
            .map(|m| (m.size.w as u32, m.size.h as u32))
            .unwrap_or((1920, 1080));
        let global_id = output.create_global::<Self>(&self.display_handle);
        self.output_globals.insert(name.clone(), global_id);
        self.removed_output_workareas.remove(&name);
        self.space.map_output(&output, location);
        self.fbo_pool.ensure_output(&name, size.0, size.1);
        if primary || self.primary_output_name.is_none() {
            self.primary_output_name = Some(name.clone());
        }
        self.outputs.push(output);
        let (mw, mh) = self.max_output_physical_size();
        self.wallpaper.set_max_output_size(mw, mh);
        self.sync_dbus_monitor_transforms();
        self.sync_dbus_monitor_modes();
        self.reconcile_workspaces();
        self.ensure_windows_inside_outputs();
        crate::input::clamp_pointer(self);
        self.workarea_dirty = true;
        self.snapshot_dirty = true;
        self.needs_redraw = true;
        self.notify_monitors_changed();
        tracing::info!("output added: {name} {}x{} @ ({},{}) primary={primary}", size.0, size.1, location.x, location.y);
    }

    /// Translates window geometries when existing outputs move or resize after a layout update.
    pub fn translate_windows_after_layout_change(
        &mut self,
        old_geos: &HashMap<String, Rectangle<i32, Logical>>,
    ) {
        let new_geos: HashMap<String, Rectangle<i32, Logical>> = self
            .outputs
            .iter()
            .filter_map(|o| self.space.output_geometry(o).map(|g| (o.name(), g)))
            .collect();

        let wins = self.windows.clone();
        for rw in wins {
            let mon_name = rw.meta.lock().map(|m| m.monitor.clone()).unwrap_or_default();
            let (Some(old_g), Some(new_g)) = (old_geos.get(&mon_name), new_geos.get(&mon_name))
            else {
                continue;
            };
            let dx = new_g.loc.x - old_g.loc.x;
            let dy = new_g.loc.y - old_g.loc.y;
            let is_fs = rw.is_fullscreen()
                || rw.meta.lock().map(|m| m.fullscreen_space.is_some()).unwrap_or(false);
            if is_fs && (dx != 0 || dy != 0 || old_g.size != new_g.size) {
                let new_rect = RectI32::new(new_g.loc.x, new_g.loc.y, new_g.size.w, new_g.size.h);
                if let Ok(mut m) = rw.meta.lock() {
                    m.last_rect = new_rect;
                }
                if old_g.size != new_g.size || rw.is_x11() {
                    rw.configure_rect(new_rect);
                }
                self.place_space_window(&rw, (new_rect.x, new_rect.y));
            } else if dx != 0 || dy != 0 {
                let new_pos = if let Ok(mut m) = rw.meta.lock() {
                    m.last_rect.x += dx;
                    m.last_rect.y += dy;
                    if let Some(tr) = m.tiled_rect.as_mut() {
                        tr.x += dx;
                        tr.y += dy;
                    }
                    if let Some(tw) = m.tile_workarea.as_mut() {
                        tw.x += dx;
                        tw.y += dy;
                    }
                    if let Some(sr) = m.saved_floating_rect.as_mut() {
                        sr.x += dx;
                        sr.y += dy;
                    }
                    Some(m.last_rect)
                } else {
                    None
                };
                if let Some(nl) = new_pos {
                    self.place_space_window(&rw, (nl.x, nl.y));
                    if rw.is_x11() {
                        rw.configure_rect(nl);
                    }
                }
            }
        }
    }

    /// Cleanly removes an output (e.g. monitor powered off/unplugged or secondary GPU detached for VFIO).
    pub fn remove_output_by_name(&mut self, name: &str) {
        if let Some(pos) = self.outputs.iter().position(|o| o.name() == name) {
            let output = self.outputs.remove(pos);
            let removed_wa = self.output_workarea(&output);
            self.removed_output_workareas.insert(name.to_string(), removed_wa);

            {
                let mut map = layer_map_for_output(&output);
                let layers: Vec<LayerSurface> = map.layers().cloned().collect();
                for ls in &layers {
                    ls.layer_surface().send_close();
                    map.unmap_layer(ls);
                }
            }
            let removed_layer_keys: Vec<u64> = self
                .layer_surfaces
                .iter()
                .filter(|(o, _, _)| o == &output || o.name() == name)
                .map(|(_, ls, _)| crate::render::wl_surface_key(ls.wl_surface()))
                .collect();
            for skey in removed_layer_keys {
                self.layer_has_buffer.remove(&skey);
                self.layer_last_rects.remove(&skey);
                self.layer_last_cached_state.remove(&skey);
            }
            self.layer_surfaces
                .retain(|(o, _, _)| o != &output && o.name() != name);

            if let Some(global_id) = self.output_globals.remove(name) {
                // Disable immediately so clients get wl_registry.global_remove, then drop global later.
                self.display_handle.disable_global::<Self>(global_id.clone());
                self.pending_global_removals
                    .push((global_id, Instant::now() + std::time::Duration::from_secs(5)));
            }

            self.space.unmap_output(&output);
            self.fbo_pool.remove_output(name);
            self.tiling.last_workareas.remove(name);
            self.overlays.remove_output(name);
            self.lock_surfaces.remove(name);
            self.output_serials.remove(name);
            self.dock_icon_rects.remove(name);
            self.launcher_icon_rects.remove(name);
            if self.dock_edge_hovered_monitor.as_deref() == Some(name) {
                self.dock_edge_hovered_monitor = None;
            }
            self.sync_dbus_monitor_transforms();
            self.sync_dbus_monitor_modes();
            self.notify_monitors_changed();
            if self.primary_output_name.as_deref() == Some(name) {
                self.primary_output_name = self.outputs.first().map(|o| o.name());
            }

            // Reconcile workspaces BEFORE rewriting meta.monitor so sync_windows_to_viewport
            // detects `cur_mon == name != target_name` and translates visible windows.
            self.reconcile_workspaces();

            // Re-home any remaining windows (inactive workspaces or sticky) previously on `name`.
            if let Some(fallback_name) = self.primary_output_name.clone() {
                if let Some(dst_out) = self.output_by_name(&fallback_name) {
                    let dst_geo = self.output_geometry_rect(&dst_out);
                    let dst_wa = self.output_workarea(&dst_out);
                    let wins = self.windows.clone();
                    let mut retile_ws: Option<usize> = None;
                    for rw in wins {
                        let (should_move, has_fs_space, ws, last_rect, tiled_rect, tile_workarea) =
                            match rw.meta.lock() {
                                Ok(m) if m.monitor == name => (
                                    true,
                                    m.fullscreen_space.is_some(),
                                    m.workspace,
                                    m.last_rect,
                                    m.tiled_rect,
                                    m.tile_workarea,
                                ),
                                _ => (false, false, 0, RectI32::default(), None, None),
                            };
                        if !should_move {
                            continue;
                        }
                        let is_fs = has_fs_space || rw.is_fullscreen();
                        let src_wa = tile_workarea.unwrap_or(removed_wa);
                        self.relocate_window_between_workareas(
                            &rw,
                            &fallback_name,
                            is_fs,
                            last_rect,
                            tiled_rect,
                            src_wa,
                            dst_wa,
                            dst_geo,
                        );
                        if self.tiling.settings.tiling_window_mode
                            && self.is_auto_tile_candidate(&rw)
                            && self.is_workspace_visible(ws)
                        {
                            retile_ws = Some(ws);
                        }
                    }
                    if let Some(ws) = retile_ws {
                        self.retile_workspace_monitor(ws, &fallback_name);
                    }
                }
            }
            crate::input::clamp_pointer(self);
            self.workarea_dirty = true;
            self.snapshot_dirty = true;
            self.needs_redraw = true;
            tracing::info!("output removed cleanly: {name}");
        }
    }

    pub fn flush_pending_global_removals(&mut self, now: Instant) {
        let mut remaining = Vec::new();
        for (gid, deadline) in std::mem::take(&mut self.pending_global_removals) {
            if now >= deadline {
                self.display_handle.remove_global::<Self>(gid);
            } else {
                remaining.push((gid, deadline));
            }
        }
        self.pending_global_removals = remaining;
    }

    /// Ensures every tracked window sits on an active output and inside its logical bounds
    /// after monitor reconnects or 0-output recovery.
    pub fn ensure_windows_inside_outputs(&mut self) {
        if self.outputs.is_empty() {
            return;
        }
        let Some(fallback_name) = self
            .primary_output_name
            .clone()
            .or_else(|| self.outputs.first().map(|o| o.name()))
        else {
            return;
        };
        let wins = self.windows.clone();
        for rw in wins {
            if rw.is_hidden_helper() || is_desktop_icons_window(&rw.app_id()) {
                continue;
            }
            let (cur_mon, last_rect, tiled_rect, tile_workarea, has_fs_space) = match rw.meta.lock() {
                Ok(m) => (
                    m.monitor.clone(),
                    m.last_rect,
                    m.tiled_rect,
                    m.tile_workarea,
                    m.fullscreen_space.is_some(),
                ),
                Err(_) => continue,
            };
            let is_fs = has_fs_space || rw.is_fullscreen();
            let Some(out) = self
                .output_by_name(&cur_mon)
                .or_else(|| self.output_by_name(&fallback_name))
            else {
                continue;
            };
            let target_name = out.name();
            let dst_geo = self.output_geometry_rect(&out);
            let dst_wa = self.output_workarea(&out);
            let mon_missing = cur_mon != target_name;
            let off_screen = !last_rect.is_empty() && !dst_geo.overlap(last_rect);
            if mon_missing || off_screen {
                if let Some(src_wa) = self
                    .removed_output_workareas
                    .get(&cur_mon)
                    .copied()
                    .or(tile_workarea)
                {
                    self.relocate_window_between_workareas(
                        &rw,
                        &target_name,
                        is_fs,
                        last_rect,
                        tiled_rect,
                        src_wa,
                        dst_wa,
                        dst_geo,
                    );
                } else {
                    let new_last = if is_fs {
                        dst_geo
                    } else {
                        let w = last_rect.width.min(dst_wa.width).max(1);
                        let h = last_rect.height.min(dst_wa.height).max(1);
                        let nx = last_rect
                            .x
                            .clamp(dst_wa.x, (dst_wa.x + dst_wa.width - w).max(dst_wa.x));
                        let ny = last_rect
                            .y
                            .clamp(dst_wa.y, (dst_wa.y + dst_wa.height - h).max(dst_wa.y));
                        RectI32::new(nx, ny, w, h)
                    };
                    if let Ok(mut m) = rw.meta.lock() {
                        m.monitor = target_name;
                        m.last_rect = new_last;
                    }
                    self.place_space_window(&rw, (new_last.x, new_last.y));
                    if rw.is_x11() || is_fs {
                        rw.configure_rect(new_last);
                    }
                }
            }
        }
    }

    /// Returns outputs ordered deterministically left-to-right by `(x, y, name)`.
    pub fn ordered_outputs(&self) -> Vec<Output> {
        let mut outs = self.outputs.clone();
        outs.sort_by(|a, b| {
            let ga = self.space.output_geometry(a);
            let gb = self.space.output_geometry(b);
            let ka = ga.map(|g| (g.loc.x, g.loc.y)).unwrap_or((i32::MAX, i32::MAX));
            let kb = gb.map(|g| (g.loc.x, g.loc.y)).unwrap_or((i32::MAX, i32::MAX));
            ka.cmp(&kb).then_with(|| a.name().cmp(&b.name()))
        });
        outs
    }

    /// Returns logical rectangles of outputs ordered left-to-right.
    pub fn ordered_output_rects(&self) -> Vec<RectI32> {
        self.ordered_outputs()
            .into_iter()
            .map(|o| {
                let g = self
                    .space
                    .output_geometry(&o)
                    .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1920, 1080).into()));
                RectI32::new(g.loc.x, g.loc.y, g.size.w, g.size.h)
            })
            .collect()
    }

    pub fn visible_monitor_count(&self) -> usize {
        self.outputs.len().max(1)
    }

    pub fn output_slot_index(&self, output_name: &str) -> Option<usize> {
        self.ordered_outputs()
            .iter()
            .position(|o| o.name() == output_name)
    }

    pub fn workspace_for_output(&self, output_name: &str) -> usize {
        self.workspaces
            .flat_for_visible_slot(self.output_slot_index(output_name).unwrap_or(0))
    }

    pub fn output_for_workspace(&self, ws: usize) -> Option<Output> {
        let slot = self
            .workspaces
            .visible_slot_of(ws, self.visible_monitor_count())?;
        self.ordered_outputs().into_iter().nth(slot)
    }

    pub fn is_workspace_visible(&self, ws: usize) -> bool {
        self.workspaces
            .is_in_active_viewport(ws, self.visible_monitor_count())
    }

    pub fn has_visible_normal_window(&self) -> bool {
        self.windows.iter().any(|w| {
            if w.is_hidden_helper() || w.is_minimized() || is_desktop_icons_window(&w.app_id()) {
                return false;
            }
            w.meta
                .lock()
                .map(|m| !m.sticky && self.is_workspace_visible(m.workspace))
                .unwrap_or(false)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn relocate_window_between_workareas(
        &mut self,
        rw: &RingoWindow,
        target_name: &str,
        is_fs: bool,
        last_rect: RectI32,
        tiled_rect: Option<RectI32>,
        src_wa: RectI32,
        dst_wa: RectI32,
        dst_geo: RectI32,
    ) {
        if is_fs {
            let new_rect = RectI32::new(dst_geo.x, dst_geo.y, dst_geo.width, dst_geo.height);
            if let Ok(mut m) = rw.meta.lock() {
                m.monitor = target_name.to_string();
                m.last_rect = new_rect;
            }
            if new_rect.width != last_rect.width
                || new_rect.height != last_rect.height
                || rw.is_x11()
            {
                rw.configure_rect(new_rect);
            }
            self.place_space_window(rw, (new_rect.x, new_rect.y));
        } else if src_wa.width == dst_wa.width && src_wa.height == dst_wa.height {
            let dx = dst_wa.x - src_wa.x;
            let dy = dst_wa.y - src_wa.y;
            let nx = (last_rect.x + dx).clamp(
                dst_wa.x,
                (dst_wa.x + dst_wa.width - last_rect.width).max(dst_wa.x),
            );
            let ny = (last_rect.y + dy).clamp(
                dst_wa.y,
                (dst_wa.y + dst_wa.height - last_rect.height).max(dst_wa.y),
            );
            let eff_dx = nx - last_rect.x;
            let eff_dy = ny - last_rect.y;
            let new_last = RectI32::new(nx, ny, last_rect.width, last_rect.height);
            if let Ok(mut m) = rw.meta.lock() {
                m.monitor = target_name.to_string();
                m.last_rect = new_last;
                if let Some(tr) = m.tiled_rect.as_mut() {
                    tr.x += eff_dx;
                    tr.y += eff_dy;
                }
                if let Some(tw) = m.tile_workarea.as_mut() {
                    tw.x += eff_dx;
                    tw.y += eff_dy;
                }
                if let Some(sr) = m.saved_floating_rect.as_mut() {
                    sr.x += eff_dx;
                    sr.y += eff_dy;
                }
            }
            self.place_space_window(rw, (new_last.x, new_last.y));
            if rw.is_x11() {
                rw.configure_rect(new_last);
            }
        } else {
            let sw = src_wa.width.max(1) as f32;
            let sh = src_wa.height.max(1) as f32;
            let dw = dst_wa.width.max(1) as f32;
            let dh = dst_wa.height.max(1) as f32;
            let map_rect = |r: RectI32| -> RectI32 {
                let rx = ((r.x - src_wa.x) as f32 / sw).clamp(0.0, 1.0);
                let ry = ((r.y - src_wa.y) as f32 / sh).clamp(0.0, 1.0);
                let rw_f = (r.width as f32 / sw).clamp(0.05, 1.0);
                let rh_f = (r.height as f32 / sh).clamp(0.05, 1.0);
                let min_w = dst_wa.width.min(240);
                let min_h = dst_wa.height.min(160);
                let w = (rw_f * dw).round().clamp(min_w as f32, dw) as i32;
                let h = (rh_f * dh).round().clamp(min_h as f32, dh) as i32;
                let x = (dst_wa.x + (rx * dw).round() as i32)
                    .clamp(dst_wa.x, (dst_wa.x + dst_wa.width - w).max(dst_wa.x));
                let y = (dst_wa.y + (ry * dh).round() as i32)
                    .clamp(dst_wa.y, (dst_wa.y + dst_wa.height - h).max(dst_wa.y));
                RectI32::new(x, y, w, h)
            };
            let new_last = map_rect(last_rect);
            let new_tiled = tiled_rect.map(map_rect);
            if let Ok(mut m) = rw.meta.lock() {
                m.monitor = target_name.to_string();
                m.last_rect = new_last;
                m.tiled_rect = new_tiled;
                m.tile_workarea = Some(dst_wa);
                if let Some(sr) = m.saved_floating_rect.as_mut() {
                    *sr = map_rect(*sr);
                }
            }
            rw.configure_rect(new_last);
            self.place_space_window(rw, (new_last.x, new_last.y));
        }
    }

    /// Re-homes windows whose workspace lies inside the active multi-monitor viewport onto the
    /// monitor currently assigned to that workspace slot, shifting or scaling geometry cleanly.
    pub fn sync_windows_to_viewport(&mut self) {
        let wins = self.windows.clone();
        let mut retile_pairs: HashSet<(usize, String)> = HashSet::new();

        for rw in wins {
            let app_id = rw.app_id();
            if rw.is_hidden_helper() || is_desktop_icons_window(&app_id) {
                continue;
            }
            let (ws, sticky, cur_mon, last_rect, tiled_rect, tile_workarea, has_fs_space) =
                match rw.meta.lock() {
                    Ok(m) => (
                        m.workspace,
                        m.sticky,
                        m.monitor.clone(),
                        m.last_rect,
                        m.tiled_rect,
                        m.tile_workarea,
                        m.fullscreen_space.is_some(),
                    ),
                    Err(_) => continue,
                };
            let is_fs = has_fs_space || rw.is_fullscreen();
            if sticky || !self.is_workspace_visible(ws) {
                continue;
            }
            let Some(target_out) = self.output_for_workspace(ws) else {
                continue;
            };
            let target_name = target_out.name();
            if !cur_mon.is_empty() && cur_mon == target_name {
                continue;
            }
            let dst_geo = self.output_geometry_rect(&target_out);
            let dst_wa = self.output_workarea(&target_out);
            let src_wa = self
                .output_by_name(&cur_mon)
                .map(|o| self.output_workarea(&o))
                .or_else(|| self.removed_output_workareas.get(&cur_mon).copied())
                .or(tile_workarea)
                .unwrap_or(dst_wa);

            self.relocate_window_between_workareas(
                &rw,
                &target_name,
                is_fs,
                last_rect,
                tiled_rect,
                src_wa,
                dst_wa,
                dst_geo,
            );
            if self.tiling.settings.tiling_window_mode && self.is_auto_tile_candidate(&rw) {
                retile_pairs.insert((ws, target_name));
            }
        }

        for (ws, mon) in retile_pairs {
            self.retile_workspace_monitor(ws, &mon);
        }
    }

    fn update_focus_after_viewport_change(&mut self) {
        let keep_focus = self
            .focused_window_id
            .and_then(|fid| self.windows.iter().find(|w| w.id == fid))
            .is_some_and(|w| {
                w.meta
                    .lock()
                    .map(|m| !m.minimized && (m.sticky || self.is_workspace_visible(m.workspace)))
                    .unwrap_or(false)
            });
        if keep_focus {
            return;
        }
        if let Some(next_id) = self.next_focus_candidate(0, None) {
            self.focus_window_internal(next_id, false);
        } else {
            self.focused_window_id = None;
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
    }

    pub fn active_output(&self) -> Option<Output> {
        let px = self.pointer_location.x as i32;
        let py = self.pointer_location.y as i32;
        for out in &self.outputs {
            if let Some(geo) = self.space.output_geometry(out) {
                if geo.contains((px, py)) {
                    return Some(out.clone());
                }
            }
        }
        self.primary_output_name
            .as_deref()
            .and_then(|n| self.outputs.iter().find(|o| o.name() == n).cloned())
            .or_else(|| self.outputs.first().cloned())
    }

    pub fn output_workarea(&self, output: &Output) -> RectI32 {
        let geo = self
            .space
            .output_geometry(output)
            .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1920, 1080).into()));
        let mut map = layer_map_for_output(output);
        map.arrange();
        let nz = map.non_exclusive_zone();
        RectI32::new(geo.loc.x + nz.loc.x, geo.loc.y + nz.loc.y, nz.size.w.max(64), nz.size.h.max(64))
    }

    pub fn memory_stats(&self) -> MemoryStats {
        let now = Instant::now();
        {
            let guard = self.last_mem_stats.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, stats)) = guard.as_ref() {
                if now.saturating_duration_since(*at) < Duration::from_secs(1) {
                    return stats.clone();
                }
            }
        }
        self.refresh_memory_stats(now)
    }

    fn refresh_memory_stats(&self, now: Instant) -> MemoryStats {
        let proc_mem = ringo_ipc::read_self_memory();
        let stats = MemoryStats {
            rss_kib: proc_mem.rss_kib,
            hwm_kib: proc_mem.hwm_kib,
            live_windows: self.windows.len() as u64,
            live_surfaces: self.live_surface_count,
            fbo_pool_entries: self.fbo_pool.total_entries(),
            texture_cache_entries: self.wallpaper.cache_entries(),
            live_animations: self.animations.live_count(),
        };
        let mut guard = self.last_mem_stats.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((now, stats.clone()));
        stats
    }

    pub fn build_snapshot_fresh_mem(&mut self) -> CompositorEvent {
        let _ = self.refresh_memory_stats(Instant::now());
        self.build_snapshot()
    }

    pub fn build_snapshot(&self) -> CompositorEvent {
        let active_ws = self.workspaces.active();
        let win_ws = self.visible_window_workspaces();
        let workspaces = self.workspaces.snapshots(&win_ws);

        let windows: Vec<WindowSnapshot> = self
            .windows
            .iter()
            .filter(|w| !w.is_hidden_helper())
            .map(|w| {
                let resolved_pid = self.resolve_window_pid(w);
                w.snapshot(self.focused_window_id, resolved_pid)
            })
            .collect();

        let monitors: Vec<MonitorSnapshot> = self
            .outputs
            .iter()
            .map(|out| {
                let name = out.name();
                let geo = self
                    .space
                    .output_geometry(out)
                    .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1920, 1080).into()));
                let refresh_mhz = out.current_mode().map(|m| m.refresh).unwrap_or(60000);
                let props = out.physical_properties();
                let primary = self.primary_output_name.as_deref() == Some(name.as_str());
                let mon_ws = self.workspace_for_output(&name);
                let fullscreen = self.output_has_effective_fullscreen(&name);
                let vm_blocked = windows
                    .iter()
                    .any(|w| w.monitor == name && w.workspace == mon_ws && w.is_vm && !w.minimized);
                MonitorSnapshot {
                    name: name.clone(),
                    make: props.make,
                    model: props.model,
                    serial: self.output_serials.get(&name).cloned().unwrap_or_default(),
                    x: geo.loc.x,
                    y: geo.loc.y,
                    width: geo.size.w,
                    height: geo.size.h,
                    scale: out.current_scale().fractional_scale(),
                    refresh_mhz,
                    primary,
                    fullscreen,
                    vm_blocked,
                    workarea: self.output_workarea(out),
                    wallpaper_luma: self.wallpaper.top_luma(self.glass_config.appearance),
                }
            })
            .collect();

        CompositorEvent::Snapshot {
            monitors,
            workspaces,
            active_workspace: active_ws,
            windows,
            focused_window: self.focused_window_id,
            overview_active: self.overlays.overview_active,
            app_grid_active: self.overlays.app_grid_active,
            locked: self.overlays.locked,
            wallpaper_luma: self.wallpaper.top_luma(self.glass_config.appearance),
            appearance: self.glass_config.appearance,
            memory: self.memory_stats(),
        }
    }

    pub fn emit_event(&mut self, event: CompositorEvent) {
        if let Some(mut ipc) = self.ipc.take() {
            ipc.broadcast_with_handle(&event, &self.loop_handle, |st: &mut RingoState| {
                st.poll_ipc_clients();
            });
            self.ipc = Some(ipc);
        }
        if let Some(tx) = &self.dbus_tx {
            let _ = tx.send(event);
        }
    }

    /// Queues a keyboard volume/mute action on an ordered background worker so `wpctl`
    /// never blocks the compositor event loop and always emits an OSD event carrying
    /// the real resulting percentage level and mute state.
    pub fn request_audio_control(&mut self, req: crate::input::AudioControlRequest) {
        if let Some(tx) = &self.audio_tx {
            if tx.send(req).is_ok() {
                return;
            }
            self.audio_tx = None;
        }
        let (osd_tx, osd_rx) = smithay::reexports::calloop::channel::channel::<OsdEvent>();
        if let Err(err) = self.loop_handle.insert_source(osd_rx, |event, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg(osd) = event {
                state.emit_event(CompositorEvent::Osd(osd));
            }
        }) {
            tracing::warn!("failed to register audio OSD calloop channel: {err}");
            return;
        }
        let (req_tx, req_rx) = std::sync::mpsc::channel::<crate::input::AudioControlRequest>();
        if std::thread::Builder::new()
            .name("ringo-audio-osd".to_string())
            .spawn(move || {
                while let Ok(request) = req_rx.recv() {
                    let ev = crate::input::execute_audio_control_request(request);
                    if osd_tx.send(ev).is_err() {
                        break;
                    }
                }
            })
            .is_ok()
        {
            let _ = req_tx.send(req);
            self.audio_tx = Some(req_tx);
        }
    }

    fn is_window_actively_visible(&self, win: &Window) -> bool {
        let Some(rw) = self.ringo_window_for_space_elem(win) else {
            return true;
        };
        let (minimized, ws, sticky) = rw
            .meta
            .lock()
            .map(|m| (m.minimized, m.workspace, m.sticky))
            .unwrap_or((false, 0, true));
        if minimized && !self.animations.is_window_minimizing(rw.id) {
            return false;
        }
        let now = Instant::now();
        self.animations.overview_progress() > 0.001
            || sticky
            || self.animations.workspace_progress_2d(now).is_some()
            || self.is_workspace_visible(ws)
    }

    fn visible_window_fallback_output(&self, win: &Window, out: &Output) -> Option<Output> {
        if !self.is_window_actively_visible(win) {
            return None;
        }
        let owner_out = self
            .space
            .outputs_for_element(win)
            .into_iter()
            .max_by_key(|o| o.current_mode().map(|m| m.refresh).unwrap_or(60_000));
        if owner_out.as_ref() == Some(out) {
            return Some(out.clone());
        }
        if owner_out.is_none()
            && self.ringo_window_for_space_elem(win).is_some_and(|rw| {
                rw.meta
                    .lock()
                    .map(|m| m.monitor == out.name())
                    .unwrap_or(false)
            })
        {
            return Some(out.clone());
        }
        None
    }

    /// Updates per-surface primary scanout outputs from DRM `RenderElementStates`, delivers
    /// per-output scanout DMA-BUF feedback (enabling zero-copy direct scanout for fullscreen
    /// clients), and collects `OutputPresentationFeedback` to complete on the matching VBlank.
    pub fn post_render_output(
        &self,
        out: &Output,
        render_states: &RenderElementStates,
        scanout_feedback: Option<&DmabufFeedback>,
    ) -> OutputPresentationFeedback {
        let mut pres_feedback = OutputPresentationFeedback::new(out);

        fn compare<'a>(
            current: &'a Output,
            _current_state: &'a smithay::backend::renderer::element::RenderElementState,
            next: &'a Output,
            _next_state: &'a smithay::backend::renderer::element::RenderElementState,
        ) -> &'a Output {
            let cur_hz = current.current_mode().map(|m| m.refresh).unwrap_or(60_000);
            let next_hz = next.current_mode().map(|m| m.refresh).unwrap_or(60_000);
            if next_hz > cur_hz {
                next
            } else {
                current
            }
        }

        let out_geo_opt = self.space.output_geometry(out);
        for win in self.space.elements() {
            win.with_surfaces(|surface, states| {
                update_surface_primary_scanout_output(surface, out, states, render_states, compare);
            });
            let is_fullscreen = self.ringo_window_for_space_elem(win).is_some_and(|rw| {
                out_geo_opt.map_or_else(
                    || rw.is_fullscreen(),
                    |og| self.is_window_effective_fullscreen(rw, og),
                )
            });
            let fallback_out = self.visible_window_fallback_output(win, out);
            if let Some(fb) = select_dmabuf_feedback_for_surface(
                false,
                is_fullscreen,
                scanout_feedback,
                self.default_dmabuf_feedback.as_ref(),
            ) {
                win.send_dmabuf_feedback(
                    out,
                    |s, states| surface_primary_scanout_output(s, states).or_else(|| fallback_out.clone()),
                    |_, _| fb,
                );
            }
            win.take_presentation_feedback(
                &mut pres_feedback,
                |s, states| surface_primary_scanout_output(s, states).or_else(|| fallback_out.clone()),
                |surface, _| surface_presentation_feedback_flags_from_states(surface, render_states),
            );
        }

        let map = layer_map_for_output(out);
        for ls in map.layers() {
            ls.with_surfaces(|surface, states| {
                update_surface_primary_scanout_output(surface, out, states, render_states, compare);
            });
            if let Some(fb) = select_dmabuf_feedback_for_surface(
                true,
                false,
                scanout_feedback,
                self.default_dmabuf_feedback.as_ref(),
            ) {
                ls.send_dmabuf_feedback(out, surface_primary_scanout_output, |_, _| fb);
            }
            ls.take_presentation_feedback(
                &mut pres_feedback,
                surface_primary_scanout_output,
                |surface, _| surface_presentation_feedback_flags_from_states(surface, render_states),
            );
        }

        for or_x11 in &self.override_redirect_x11 {
            if let Some(wl) = or_x11.wl_surface() {
                take_presentation_feedback_surface_tree(
                    &wl,
                    &mut pres_feedback,
                    |_, _| Some(out.clone()),
                    |surface, _| surface_presentation_feedback_flags_from_states(surface, render_states),
                );
            }
        }

        pres_feedback
    }

    /// Drains `wl_surface.frame` callbacks for all surfaces rendered on `out` so they can be
    /// fired cleanly upon the matching hardware DRM VBlank (or output-paced interval on empty frames).
    pub fn take_rendered_frame_callbacks_for_output(&self, out: &Output) -> Vec<WlCallback> {
        let mut callbacks = Vec::new();
        let out_geo = self.space.output_geometry(out);

        for win in self.space.elements() {
            if let Some(surface) = win.wl_surface() {
                let fallback_out = self.visible_window_fallback_output(win, out);
                take_surface_tree_frame_callbacks(
                    &surface,
                    out,
                    fallback_out.as_ref(),
                    &mut callbacks,
                    false,
                );
                for (popup, _) in PopupManager::popups_for_surface(&surface) {
                    take_surface_tree_frame_callbacks(
                        popup.wl_surface(),
                        out,
                        fallback_out.as_ref(),
                        &mut callbacks,
                        false,
                    );
                }
            }
        }

        let map = layer_map_for_output(out);
        for ls in map.layers() {
            let surface = ls.wl_surface();
            take_surface_tree_frame_callbacks(surface, out, None, &mut callbacks, false);
            for (popup, _) in PopupManager::popups_for_surface(surface) {
                take_surface_tree_frame_callbacks(
                    popup.wl_surface(),
                    out,
                    None,
                    &mut callbacks,
                    false,
                );
            }
        }

        for or_x11 in &self.override_redirect_x11 {
            if let Some(wl) = or_x11.wl_surface() {
                let g = or_x11.geometry();
                if out_geo.is_none_or(|og| og.overlaps(g)) {
                    take_surface_tree_frame_callbacks(&wl, out, None, &mut callbacks, true);
                }
            }
        }

        if let Some(lock_surf) = self.lock_surfaces.get(&out.name()) {
            take_surface_tree_frame_callbacks(
                lock_surf.wl_surface(),
                out,
                None,
                &mut callbacks,
                true,
            );
        }

        callbacks
    }

    /// Sends throttled fallback `wl_surface.frame` callbacks ONLY for occluded or offscreen
    /// surfaces that currently have no primary scanout output (`surface_primary_scanout_output == None`).
    pub fn send_throttled_frame_callbacks_for_output(&self, out: &Output) {
        let elapsed = self.start_time.elapsed();
        let win_throttle = std::time::Duration::from_millis(250);
        let layer_throttle = std::time::Duration::from_millis(100);

        for win in self.space.elements() {
            if self.is_window_actively_visible(win)
                && (!self.space.outputs_for_element(win).is_empty()
                    || self.ringo_window_for_space_elem(win).is_some_and(|rw| {
                        rw.meta
                            .lock()
                            .map(|m| !m.monitor.is_empty())
                            .unwrap_or(false)
                    }))
            {
                continue;
            }
            let outputs = self.space.outputs_for_element(win);
            let owner_out = outputs
                .into_iter()
                .max_by_key(|o| o.current_mode().map(|m| m.refresh).unwrap_or(60_000));
            if owner_out.as_ref().is_some_and(|o| o != out) {
                continue;
            }
            if let Some(surface) = win.wl_surface() {
                send_throttled_surface_tree(&surface, elapsed, win_throttle);
                for (popup, _) in PopupManager::popups_for_surface(&surface) {
                    send_throttled_surface_tree(popup.wl_surface(), elapsed, win_throttle);
                }
            }
        }

        let map = layer_map_for_output(out);
        for ls in map.layers() {
            let surface = ls.wl_surface();
            send_throttled_surface_tree(surface, elapsed, layer_throttle);
            for (popup, _) in PopupManager::popups_for_surface(surface) {
                send_throttled_surface_tree(popup.wl_surface(), elapsed, layer_throttle);
            }
        }
    }

    /// Completes a batch of `wl_surface.frame` callbacks with the compositor's current timestamp.
    pub fn finish_frame_callbacks(&self, callbacks: Vec<WlCallback>) {
        if callbacks.is_empty() {
            return;
        }
        let time_ms = self.start_time.elapsed().as_millis() as u32;
        for cb in callbacks {
            cb.done(time_ms);
        }
    }

    /// Sends `wl_surface.frame` callbacks ONLY for surfaces whose primary scanout output is
    /// `out` (preventing multi-monitor 144Hz + 60Hz beat-frequency frame callback storms).
    pub fn send_frame_callbacks_for_output(&self, out: &Output) {
        let elapsed = self.start_time.elapsed();
        let out_geo = self.space.output_geometry(out);

        for win in self.space.elements() {
            let fallback_out = self
                .space
                .outputs_for_element(win)
                .into_iter()
                .max_by_key(|o| o.current_mode().map(|m| m.refresh).unwrap_or(60_000));
            win.send_frame(out, elapsed, Some(std::time::Duration::from_millis(250)), |surface, states| {
                surface_primary_scanout_output(surface, states).or_else(|| fallback_out.clone())
            });
        }
        let map = layer_map_for_output(out);
        for ls in map.layers() {
            ls.send_frame(out, elapsed, Some(std::time::Duration::from_millis(100)), surface_primary_scanout_output);
        }
        for or_x11 in &self.override_redirect_x11 {
            if let Some(wl) = or_x11.wl_surface() {
                let g = or_x11.geometry();
                let on_out = out_geo.is_none_or(|og| og.overlaps(g));
                if on_out {
                    send_frames_surface_tree(
                        &wl,
                        out,
                        elapsed,
                        Some(std::time::Duration::ZERO),
                        |_, _| Some(out.clone()),
                    );
                }
            }
        }
        if let Some(lock_surf) = self.lock_surfaces.get(&out.name()) {
            send_frames_surface_tree(
                lock_surf.wl_surface(),
                out,
                elapsed,
                Some(std::time::Duration::ZERO),
                |_, _| Some(out.clone()),
            );
        }
    }

    pub fn send_all_frame_callbacks(&self) {
        for out in &self.outputs {
            self.send_frame_callbacks_for_output(out);
        }
    }

    pub fn flush_snapshot_if_dirty(&mut self) {
        if self.snapshot_dirty {
            self.snapshot_dirty = false;
            let _ = self.display_handle.flush_clients();
            let snap = self.build_snapshot();
            self.emit_event(snap);
        }
    }

    pub fn register_wayland_window(&mut self, window: Window) {
        let output = self.active_output();
        let monitor_name = output.as_ref().map(|o| o.name()).unwrap_or_default();
        let wa = output
            .as_ref()
            .map(|o| self.output_workarea(o))
            .unwrap_or_else(|| RectI32::new(0, 32, 1920, 970));

        let mon_ws = self.workspace_for_output(&monitor_name);
        let rw = RingoWindow::new_wayland(window.clone(), mon_ws, monitor_name);
        let app_id = rw.app_id();
        let (w, h) = rw.current_size();
        let is_desktop_icons = is_desktop_icons_window(&app_id);
        let (x, y) = if is_spotlight_window(&app_id) {
            apply_spotlight_rule(wa, w, h)
        } else if is_desktop_icons {
            if let Ok(mut meta) = rw.meta.lock() {
                meta.sticky = true;
            }
            (wa.x, wa.y)
        } else {
            (wa.x + ((wa.width - w) / 2).max(0), wa.y + ((wa.height - h) / 2).max(0))
        };

        let ssd_h = rw.ssd_height();
        if let Ok(mut meta) = rw.meta.lock() {
            meta.last_rect = RectI32::new(x, y, w, h);
            meta.applied_ssd_h = ssd_h;
            meta.mapped = true;
        }
        window.user_data().insert_if_missing(|| RingoWindowIdTag(rw.id));
        // Map initially at bottom without focus/reconcile; initial wl_surface.commit
        // promotes normal windows once `xdg_toplevel.set_app_id` has been processed.
        self.map_window_at_bottom(&window, (x, y + ssd_h));
        self.windows.push(rw);
        self.rebuild_window_indices();
    }

    /// Updates `elem`'s position in `self.space` without altering stacking order or any
    /// window's `Activated` state.
    ///
    /// Smithay's `Space::map_element` unconditionally moves the element to the top of
    /// `Space::elements()` even when `activate == false`, which would otherwise raise
    /// background tiled, XWayland, or late-committing windows in front of the active window.
    pub fn move_window_preserving_z_order(&mut self, elem: &Window, location: (i32, i32)) {
        let prev_order: Vec<Window> = self.space.elements().cloned().collect();
        let prev_idx = prev_order.iter().position(|w| w == elem);
        self.space.map_element(elem.clone(), location, false);
        if let Some(idx) = prev_idx {
            for above in &prev_order[idx + 1..] {
                self.space.raise_element(above, false);
            }
        }
    }

    /// Places `rw`'s client surface in `self.space` at the content origin corresponding to
    /// outer frame top-left `outer_loc`, preserving stacking order.
    pub fn place_space_window(&mut self, rw: &RingoWindow, outer_loc: (i32, i32)) {
        let ssd_h = rw.ssd_height();
        if let Some(elem) = self.space_window_for(rw) {
            self.move_window_preserving_z_order(&elem, (outer_loc.0, outer_loc.1 + ssd_h));
        }
    }

    /// Maps `elem` at the very bottom of `self.space` without disturbing the active window's
    /// stacking order or `Activated` state (used for desktop-icons surfaces).
    pub fn map_window_at_bottom(&mut self, elem: &Window, location: (i32, i32)) {
        let prev_order: Vec<Window> = self.space.elements().cloned().collect();
        self.space.map_element(elem.clone(), location, false);
        for above in &prev_order {
            if above != elem {
                self.space.raise_element(above, false);
            }
        }
    }

    pub fn client_id_for_surface(&self, surface: &WlSurface) -> Option<ClientId> {
        self.display_handle
            .get_client(surface.id())
            .ok()
            .map(|c| c.id())
    }

    /// Picks the next window to focus after `exclude_id` is closed or minimized.
    ///
    /// Priority:
    /// 1. Explicit `xdg_toplevel` parent window (e.g. System Settings owning a closing FileDialog).
    /// 2. Most recently focused eligible window (`mru_windows`).
    /// 3. Topmost eligible window in `space.elements().rev()`.
    /// 4. Fallback to `windows.iter().rev()`.
    pub fn next_focus_candidate(
        &self,
        exclude_id: u64,
        preferred_parent: Option<&WlSurface>,
    ) -> Option<u64> {
        let is_eligible = |w: &RingoWindow| -> bool {
            if w.id == exclude_id
                || w.is_hidden_helper()
                || w.is_minimized()
                || is_desktop_icons_window(&w.app_id())
            {
                return false;
            }
            w.meta
                .lock()
                .map(|m| self.is_workspace_visible(m.workspace) || m.sticky)
                .unwrap_or(false)
        };

        if let Some(parent_wl) = preferred_parent {
            if let Some(parent_win) = self
                .windows
                .iter()
                .find(|w| w.wl_surface().as_ref() == Some(parent_wl) && is_eligible(w))
            {
                return Some(parent_win.id);
            }
        }
        for &mru_id in &self.mru_windows {
            if let Some(w) = self.windows.iter().find(|w| w.id == mru_id && is_eligible(w)) {
                return Some(w.id);
            }
        }
        for elem in self.space.elements().rev() {
            if let Some(w) = self.ringo_window_for_space_elem(elem).filter(|rw| is_eligible(rw)) {
                return Some(w.id);
            }
        }
        self.windows.iter().rev().find(|w| is_eligible(w)).map(|w| w.id)
    }

    /// Validates an `xdg_activation_v1` request to prevent background clients from stealing
    /// focus or raising themselves in front of the active window (e.g. System Settings when
    /// a `dconf`/theme/portal setting changes).
    pub fn should_grant_activation(
        &self,
        token_data: &smithay::wayland::xdg_activation::XdgActivationTokenData,
        target_id: u64,
    ) -> bool {
        const MAX_TOKEN_AGE: std::time::Duration = std::time::Duration::from_secs(10);
        // Allow enough grace for Spotlight / launcher handoffs to existing Flatpak or
        // D-Bus-activated windows after the launcher itself dismisses.
        const RECENT_CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

        if token_data.timestamp.elapsed() > MAX_TOKEN_AGE {
            return false;
        }

        // Target is already focused or no window holds focus.
        if self.focused_window_id == Some(target_id) || self.focused_window_id.is_none() {
            return true;
        }

        // Compositor-created external token (e.g. `CompositorCommand::LaunchApp`).
        if token_data.client_id.is_none() {
            return true;
        }

        // Resolve the client that created the token (preferring `token_data.surface` when set).
        let origin_client = token_data
            .surface
            .as_ref()
            .and_then(|s| self.client_id_for_surface(s))
            .or_else(|| token_data.client_id.clone());

        // Trusted desktop shell layer-surface clients (`ringo-shell-ui`: Dock, Panel, NC, etc.).
        let from_layer_client = token_data.surface.as_ref().is_some_and(|s| {
            self.layer_surfaces.iter().any(|(_, ls, _)| ls.wl_surface() == s)
        }) || origin_client.as_ref().is_some_and(|cid| {
            self.layer_surfaces
                .iter()
                .any(|(_, ls, _)| self.client_id_for_surface(ls.wl_surface()).as_ref() == Some(cid))
        });
        if from_layer_client {
            return true;
        }

        // Regular client-to-client focus handoff requires a user-input serial AND an
        // authorized requesting origin (currently focused window, Spotlight, or a focused
        // window that just closed within the handoff grace period).
        if token_data.serial.is_none() {
            return false;
        }

        if let Some(fw) = self
            .focused_window_id
            .and_then(|fid| self.windows.iter().find(|w| w.id == fid))
        {
            if let Some(fw_surf) = fw.wl_surface() {
                if token_data.surface.as_ref() == Some(&fw_surf) {
                    return true;
                }
                if let Some(fw_cid) = self.client_id_for_surface(&fw_surf) {
                    if origin_client.as_ref() == Some(&fw_cid) {
                        return true;
                    }
                }
            }
        }

        let from_spotlight = self.windows.iter().any(|w| {
            is_spotlight_window(&w.app_id())
                && w.wl_surface().is_some_and(|s| {
                    token_data.surface.as_ref() == Some(&s)
                        || (origin_client.is_some()
                            && self.client_id_for_surface(&s) == origin_client)
                })
        });
        if from_spotlight {
            return true;
        }

        if let Some((closed_cid, closed_at)) = &self.recent_closed_focused_client {
            if closed_at.elapsed() <= RECENT_CLOSE_GRACE
                && origin_client.as_ref() == Some(closed_cid)
            {
                return true;
            }
        }

        false
    }

    pub fn space_window_for(&self, rw: &RingoWindow) -> Option<Window> {
        if let Some(wl) = rw.as_wayland() {
            return Some(wl.clone());
        }
        if let Some(x11) = rw.as_x11() {
            return self
                .space
                .elements()
                .find(|w| w.x11_surface() == Some(x11))
                .cloned();
        }
        None
    }

    pub fn ringo_window_for_space_elem(&self, elem: &Window) -> Option<&RingoWindow> {
        if let Some(tag) = elem.user_data().get::<RingoWindowIdTag>() {
            if let Some(rw) = self.ringo_window_by_id(tag.0) {
                if rw.matches_space_window(elem) {
                    return Some(rw);
                }
            }
        }
        self.windows.iter().find(|rw| rw.matches_space_window(elem))
    }

    pub fn remove_window_by_id(&mut self, id: u64) {
        if let Some(pos) = self.windows.iter().position(|w| w.id == id) {
            let rw = self.windows.remove(pos);
            self.rebuild_window_indices();
            let app_id = rw.app_id();
            let preferred_parent = rw
                .as_wayland()
                .and_then(|w| w.toplevel())
                .and_then(|t| t.parent());
            let was_focused = self.focused_window_id == Some(id);
            if was_focused {
                if let Some(surf) = rw.wl_surface() {
                    if let Some(cid) = self.client_id_for_surface(&surf) {
                        self.recent_closed_focused_client = Some((cid, Instant::now()));
                    }
                }
            }
            let (last_rect, monitor, workspace, minimized, hidden_helper, committed, tiled_rect, launcher_origin) =
                rw.meta
                    .lock()
                    .map(|m| {
                        (
                            m.last_rect,
                            m.monitor.clone(),
                            m.workspace,
                            m.minimized,
                            m.hidden_helper,
                            m.first_buffer_committed,
                            m.tiled_rect,
                            m.launcher_origin.clone(),
                        )
                    })
                    .unwrap_or((RectI32::default(), String::new(), 0, false, false, false, None, None));
            let was_candidate = !hidden_helper && self.is_auto_tile_candidate(&rw);
            if let Some(elem) = self.space_window_for(&rw) {
                self.space.unmap_elem(&elem);
            }
            if let Some(surf) = rw.wl_surface() {
                self.idle_inhibitors.remove(&surf);
                self.shortcut_inhibitors.remove(&surf);
            }
            if committed && !minimized && !hidden_helper && !is_desktop_icons_window(&app_id) {
                let launcher_target = launcher_origin
                    .as_ref()
                    .and_then(|o| self.resolve_launcher_close_target(o, &monitor));
                self.animations.start_closing_window_with_target(
                    id,
                    last_rect,
                    monitor.clone(),
                    workspace,
                    is_spotlight_window(&app_id),
                    self.tiling.settings.tiling_window_mode,
                    launcher_target,
                );
            } else {
                self.animations.remove_window(id);
            }
            self.tiling.clear_window(id);
            self.mru_windows.retain(|&w| w != id);
            self.show_desktop_hidden.retain(|&w| w != id);
            self.scratchpad_windows.retain(|&w| w != id);
            if self.hovered_ssd_cluster == Some(id) {
                self.hovered_ssd_cluster = None;
            }
            if self.hovered_ssd_button.is_some_and(|(wid, _)| wid == id) {
                self.hovered_ssd_button = None;
            }
            if self.last_titlebar_click.is_some_and(|(wid, _)| wid == id) {
                self.last_titlebar_click = None;
            }
            if hidden_helper {
                if was_focused {
                    self.focused_window_id = self.next_focus_candidate(id, preferred_parent.as_ref());
                    if let Some(next_id) = self.focused_window_id {
                        self.focus_window(next_id);
                    } else if let Some(kb) = self.seat.get_keyboard() {
                        kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
                    }
                }
                self.cancel_interactive_grab_for_window(id);
                return;
            }
            if was_candidate && self.tiling.settings.tiling_window_mode {
                self.reclaim_tiling_mode_on_leave(workspace, &monitor, tiled_rect);
            }
            self.sync_tiling_overlays();
            if was_focused {
                self.focused_window_id = self.next_focus_candidate(id, preferred_parent.as_ref());
                if let Some(next_id) = self.focused_window_id {
                    self.focus_window(next_id);
                } else {
                    let kb = self.seat.get_keyboard();
                    if let Some(kb) = kb {
                        kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
                    }
                }
            }
            if let Some((_, remap)) = self.workspaces.remove_fullscreen_space_remapped(id) {
                self.apply_workspace_remap(&remap);
            }
            if self
                .overlays
                .overview_drag
                .as_ref()
                .is_some_and(|d| d.window_id == id)
            {
                if self.overlays.clear_overview_drag() {
                    self.cursor_status = CursorImageStatus::default_named();
                }
            } else if self.overlays.overview_active {
                self.overlays.bump();
            }
            self.reconcile_workspaces();
            self.cancel_interactive_grab_for_window(id);
            self.emit_event(CompositorEvent::WindowRemoved(id));
            self.snapshot_dirty = true;
            self.needs_redraw = true;
        }
    }

    pub fn remove_dead_windows(&mut self) {
        let dead_ids: Vec<u64> = self
            .windows
            .iter()
            .filter(|w| !w.alive())
            .map(|w| w.id)
            .collect();
        for id in dead_ids {
            self.remove_window_by_id(id);
        }
        self.override_redirect_x11.retain(|s| s.alive());
        self.layer_surfaces.retain(|(_, ls, _)| ls.alive());
    }

    pub fn focus_window(&mut self, id: u64) {
        self.focus_window_internal(id, true);
    }

    pub fn focus_window_internal(&mut self, id: u64, raise_tile_group: bool) {
        let Some(idx) = self.windows.iter().position(|w| w.id == id) else {
            return;
        };
        let rw = self.windows[idx].clone();
        if rw.is_hidden_helper() {
            return;
        }
        let target_ws = rw.workspace();
        let is_sticky = rw.meta.lock().map(|m| m.sticky).unwrap_or(false);
        if !self.is_workspace_visible(target_ws) && !is_sticky {
            let from = self.workspaces.active();
            let from_row = self.workspaces.active_row();
            let vis = self.visible_monitor_count();
            if let Some(desired_vp) = self.workspaces.viewport_for_workspace(target_ws, vis) {
                if self.workspaces.switch_to_for_monitors(desired_vp, vis) {
                    self.sync_windows_to_viewport();
                    self.animations.start_workspace_switch_2d(
                        from,
                        from_row,
                        self.workspaces.active(),
                        self.workspaces.active_row(),
                    );
                }
            }
        }
        let mut unminimized = false;
        let mut unminimized_needs_refit = false;
        if rw.is_minimized() {
            if let Ok(mut meta) = rw.meta.lock() {
                meta.minimized = false;
                if meta.needs_workarea_refit {
                    meta.needs_workarea_refit = false;
                    unminimized_needs_refit = true;
                }
            }
            unminimized = true;
            let mon = rw.meta.lock().map(|m| m.monitor.clone()).ok();
            let target = self.dock_rect_for_monitor(&rw.app_id(), mon.as_deref());
            self.animations.start_window_on_output(
                id,
                WindowAnimKind::Unminimize,
                target,
                mon.unwrap_or_default(),
            );
        }
        self.show_desktop_hidden.retain(|&w| w != id);
        self.mru_windows.retain(|&w| w != id);
        self.mru_windows.insert(0, id);

        // Raise complementing windows in the same tile group first (`enable-raise-tile-group`).
        if raise_tile_group
            && self.tiling.settings.enable_raise_tile_group
            && !self.tiling.settings.disable_tile_groups
        {
            let group_ids = self.tiling.tile_group_for(id);
            if group_ids.len() > 1 {
                for gid in group_ids {
                    if gid == id {
                        continue;
                    }
                    if let Some(gw) = self.windows.iter().find(|w| w.id == gid).cloned() {
                        let visible = gw
                            .meta
                            .lock()
                            .map(|m| !m.minimized && (self.is_workspace_visible(m.workspace) || m.sticky))
                            .unwrap_or(false);
                        if visible {
                            if let Some(elem) = self.space_window_for(&gw) {
                                self.space.raise_element(&elem, false);
                            }
                            if let Some(x11) = gw.as_x11() {
                                if let Some(xwm) = &mut self.xwm {
                                    let _ = xwm.raise_window(x11);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Update activation flags.
        for w in &self.windows {
            w.set_activated(w.id == id);
        }
        // Raise focused window last so it stays on top of its tile group.
        // Never lift desktop-icons windows above normal application windows.
        if !is_desktop_icons_window(&rw.app_id()) {
            if let Some(elem) = self.space_window_for(&rw) {
                self.space.raise_element(&elem, true);
            }
            if let Some(x11) = rw.as_x11() {
                if let Some(xwm) = &mut self.xwm {
                    let _ = xwm.raise_window(x11);
                }
            }
        }
        self.focused_window_id = Some(id);
        if let Some(kb) = self.seat.get_keyboard() {
            if let Some(x11) = rw.as_x11() {
                if x11.wl_surface().is_some() {
                    kb.set_focus(
                        self,
                        Some(crate::protocols::KeyboardFocusTarget::X11(x11.clone())),
                        SERIAL_COUNTER.next_serial(),
                    );
                } else {
                    // Clear previous focus until `surface_associated` binds the XWayland `wl_surface`,
                    // preventing key leaks and avoiding Smithay's `focus == old_focus` early return.
                    kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
                }
            } else if let Some(surf) = rw.wl_surface() {
                kb.set_focus(
                    self,
                    Some(crate::protocols::KeyboardFocusTarget::Wayland(surf)),
                    SERIAL_COUNTER.next_serial(),
                );
            }
        }
        if self.tiling.settings.focus_hint != 0 {
            self.tiling.focus_hint_flash = Some((id, Instant::now()));
        }
        if unminimized && self.tiling.settings.tiling_window_mode {
            self.auto_tile_on_window_open(id, true);
        } else if unminimized_needs_refit {
            self.refit_tiled_windows_for_workareas(Some(id));
        }
        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    pub fn sync_x11_active_window(
        &self,
        focused: Option<&crate::protocols::KeyboardFocusTarget>,
    ) {
        if let Some(ewmh) = &self.x11_ewmh {
            let win_id = match focused {
                Some(crate::protocols::KeyboardFocusTarget::X11(x11)) => x11.window_id(),
                _ => 0,
            };
            ewmh.set_active_window(win_id);
        }
    }

    pub fn output_by_name(&self, name: &str) -> Option<Output> {
        self.outputs.iter().find(|o| o.name() == name).cloned()
    }

    pub fn output_geometry_rect(&self, output: &Output) -> RectI32 {
        let g = self
            .space
            .output_geometry(output)
            .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1920, 1080).into()));
        RectI32::new(g.loc.x, g.loc.y, g.size.w, g.size.h)
    }

    pub fn output_for_window(&self, rw: &RingoWindow) -> Option<Output> {
        let mon = rw.meta.lock().map(|m| m.monitor.clone()).unwrap_or_default();
        self.output_by_name(&mon).or_else(|| self.active_output())
    }

    /// Returns normal tileable windows in top-to-bottom stacking order.
    pub fn stacked_tileable_windows(
        &self,
        monitor: Option<&str>,
        all_workspaces: bool,
        include_minimized: bool,
    ) -> Vec<RingoWindow> {
        let mut ordered: Vec<RingoWindow> = Vec::new();
        let mut seen = HashSet::new();

        for space_win in self.space.elements().rev() {
            if let Some(rw) = self.ringo_window_for_space_elem(space_win) {
                if seen.insert(rw.id) {
                    ordered.push(rw.clone());
                }
            }
        }
        for rw in self.windows.iter().rev() {
            if seen.insert(rw.id) {
                ordered.push(rw.clone());
            }
        }

        let mut non_minimized = Vec::new();
        let mut minimized = Vec::new();
        for rw in ordered {
            let app_id = rw.app_id();
            if rw.is_hidden_helper()
                || is_spotlight_window(&app_id)
                || is_desktop_icons_window(&app_id)
                || is_shell_ui_window(&app_id)
                || rw.is_override_redirect()
            {
                continue;
            }
            let (ws, mon, is_min, sticky, has_fs) = rw
                .meta
                .lock()
                .map(|m| (m.workspace, m.monitor.clone(), m.minimized, m.sticky, m.fullscreen_space.is_some()))
                .unwrap_or((0, String::new(), false, false, false));
            if has_fs {
                continue;
            }
            if !all_workspaces && !self.is_workspace_visible(ws) && !sticky {
                continue;
            }
            if let Some(m_filter) = monitor {
                if mon != m_filter {
                    continue;
                }
            }
            if is_min {
                if include_minimized {
                    minimized.push(rw);
                }
            } else {
                non_minimized.push(rw);
            }
        }
        non_minimized.extend(minimized);
        non_minimized
    }

    /// Returns the topmost visible non-overlapped tile group on `monitor` (`tilingWindowManager.js::getTopTileGroup`).
    pub fn top_tile_group_for_monitor(
        &self,
        monitor: &str,
        skip_window_id: Option<u64>,
    ) -> Vec<TiledWindowInfo> {
        let open = self.stacked_tileable_windows(Some(monitor), false, false);
        let mut ignored_rects: Vec<RectI32> = Vec::new();

        if self.tiling.settings.enable_raise_tile_group || self.tiling.settings.disable_tile_groups {
            for rw in &open {
                if Some(rw.id) == skip_window_id {
                    continue;
                }
                let (is_tiled, tiled_rect, last_rect, tiled_state) = rw
                    .meta
                    .lock()
                    .map(|m| (m.is_tiled, m.tiled_rect, m.last_rect, m.tiled))
                    .unwrap_or((false, None, RectI32::default(), TiledState::None));

                if is_tiled {
                    if let Some(tr) = tiled_rect {
                        let overlaps_ignored = ignored_rects.iter().any(|r| r.overlap(tr));
                        if overlaps_ignored {
                            ignored_rects.push(tr);
                        } else {
                            let group_ids = self.tiling.tile_group_for(rw.id);
                            let ids = if group_ids.is_empty() { vec![rw.id] } else { group_ids };
                            let mut out = Vec::new();
                            for gid in ids {
                                if Some(gid) == skip_window_id {
                                    continue;
                                }
                                if let Some(gw) = open.iter().find(|w| w.id == gid) {
                                    if let Ok(m) = gw.meta.lock() {
                                        if m.is_tiled {
                                            if let Some(r) = m.tiled_rect {
                                                out.push(TiledWindowInfo { id: gid, tiled_rect: r });
                                            }
                                        }
                                    }
                                }
                            }
                            return out;
                        }
                    }
                } else {
                    if tiled_state == TiledState::Maximized {
                        break;
                    }
                    ignored_rects.push(tiled_rect.unwrap_or(last_rect));
                }
            }
            Vec::new()
        } else {
            let mut result: Vec<TiledWindowInfo> = Vec::new();
            for rw in &open {
                if Some(rw.id) == skip_window_id {
                    continue;
                }
                let (is_tiled, tiled_rect, last_rect, tiled_state) = rw
                    .meta
                    .lock()
                    .map(|m| (m.is_tiled, m.tiled_rect, m.last_rect, m.tiled))
                    .unwrap_or((false, None, RectI32::default(), TiledState::None));
                if is_tiled {
                    if let Some(tr) = tiled_rect {
                        let overlaps = ignored_rects.iter().any(|r| r.overlap(tr))
                            || result.iter().any(|r| r.tiled_rect.overlap(tr));
                        if overlaps {
                            ignored_rects.push(tr);
                        } else {
                            result.push(TiledWindowInfo { id: rw.id, tiled_rect: tr });
                        }
                    }
                } else {
                    if tiled_state == TiledState::Maximized {
                        break;
                    }
                    ignored_rects.push(tiled_rect.unwrap_or(last_rect));
                }
            }
            result
        }
    }

    fn build_tile_group_for_monitor(
        &self,
        monitor: &str,
        newly_tiled_id: u64,
        newly_tiled_rect: RectI32,
    ) -> Vec<u64> {
        let open = self.stacked_tileable_windows(Some(monitor), false, false);
        let mut result_ids = vec![newly_tiled_id];
        let mut result_rects = vec![newly_tiled_rect];
        let mut ignored_ids: HashSet<u64> = HashSet::new();
        let mut ignored_rects: Vec<RectI32> = Vec::new();

        for rw in &open {
            if rw.id == newly_tiled_id || ignored_ids.contains(&rw.id) || result_ids.contains(&rw.id) {
                continue;
            }
            let (is_tiled, tiled_rect, last_rect, tiled_state) = rw
                .meta
                .lock()
                .map(|m| (m.is_tiled, m.tiled_rect, m.last_rect, m.tiled))
                .unwrap_or((false, None, RectI32::default(), TiledState::None));

            if is_tiled {
                let raw_group = self.tiling.tile_group_for(rw.id);
                let group_ids = if raw_group.is_empty() { vec![rw.id] } else { raw_group };
                let mut group_members = Vec::new();
                for gid in group_ids {
                    if let Some(gw) = open.iter().find(|w| w.id == gid) {
                        if let Ok(m) = gw.meta.lock() {
                            if m.is_tiled {
                                if let Some(r) = m.tiled_rect {
                                    group_members.push((gid, r));
                                }
                            }
                        }
                    }
                }
                if group_members.is_empty() {
                    if let Some(r) = tiled_rect {
                        group_members.push((rw.id, r));
                    }
                }

                let overlaps = group_members.iter().any(|(_, r)| {
                    result_rects.iter().any(|rr| rr.overlap(*r))
                        || ignored_rects.iter().any(|ir| ir.overlap(*r))
                });
                if overlaps {
                    for (gid, r) in group_members {
                        ignored_ids.insert(gid);
                        ignored_rects.push(r);
                    }
                } else {
                    for (gid, r) in group_members {
                        if !result_ids.contains(&gid) {
                            result_ids.push(gid);
                            result_rects.push(r);
                        }
                    }
                }
            } else {
                if tiled_state == TiledState::Maximized {
                    break;
                }
                ignored_ids.insert(rw.id);
                ignored_rects.push(tiled_rect.unwrap_or(last_rect));
            }
        }
        result_ids
    }

    /// Tiles a window to an arbitrary logical `logical_rect` inside the target monitor's workarea.
    #[allow(clippy::too_many_arguments)]
    pub fn tile_window_to_rect(
        &mut self,
        id: u64,
        logical_rect: RectI32,
        monitor_name: Option<String>,
        open_popup: bool,
        ignore_ta: bool,
        fake_tile: bool,
        explicit_group: Option<Vec<u64>>,
    ) {
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let is_fs_space = rw.meta.lock().map(|m| m.fullscreen_space.is_some()).unwrap_or(false);
        if is_fs_space {
            self.toggle_fullscreen_space(id);
        }

        let output = monitor_name
            .as_deref()
            .and_then(|n| self.output_by_name(n))
            .or_else(|| self.output_for_window(&rw));
        let Some(output) = output else {
            return;
        };
        let mon_name = output.name();
        let wa = self.output_workarea(&output);
        let mon_ws = self.workspace_for_output(&mon_name);

        if !fake_tile {
            self.tiling.clear_window(id);
        }

        let is_maximize = classify_tiled_state(logical_rect, wa) == TiledState::Maximized;
        let actual_rect = if is_maximize && !self.tiling.settings.maximize_with_gap {
            wa
        } else {
            rect_add_gaps(logical_rect, wa, &self.tiling.settings)
        };
        let coarse_state = classify_tiled_state(logical_rect, wa);

        let old_rect = {
            let mut meta = rw.meta.lock().unwrap_or_else(|e| e.into_inner());
            let prev = meta.last_rect;
            if meta.saved_floating_rect.is_none()
                && !meta.is_tiled
                && meta.tiled == TiledState::None
                && meta.first_buffer_committed
            {
                meta.saved_floating_rect = Some(prev);
            }
            if !fake_tile {
                meta.minimized = false;
                meta.workspace = mon_ws;
            }
            meta.monitor = mon_name.clone();
            meta.is_tiled = !is_maximize;
            meta.tiled_rect = Some(logical_rect);
            meta.tile_workarea = Some(wa);
            meta.tile_ratios = TileRatios::from_rect(logical_rect, wa);
            meta.needs_workarea_refit = false;
            meta.tiled = coarse_state;
            prev
        };

        // Release `meta` lock before calling any RingoWindow method (mutex hygiene).
        rw.set_fullscreen(false);
        rw.set_maximized(is_maximize && !self.tiling.settings.maximize_with_gap);
        rw.configure_rect(actual_rect);
        self.place_space_window(&rw, (actual_rect.x, actual_rect.y));
        if !fake_tile {
            self.start_geometry_anim_retargeted(id, old_rect, actual_rect);
        }

        if !fake_tile {
            self.focus_window_internal(id, false);
        }

        if !is_maximize && !fake_tile {
            if let Some(group) = explicit_group {
                self.tiling.update_tile_group(&group);
            } else if ignore_ta || self.tiling.settings.disable_tile_groups {
                self.tiling.update_tile_group(&[id]);
            } else {
                let group = self.build_tile_group_for_monitor(&mon_name, id, logical_rect);
                self.tiling.update_tile_group(&group);
            }

            if open_popup
                && !ignore_ta
                && !self.tiling.settings.tiling_window_mode
                && !self.tiling.settings.disable_tile_groups
                && self.tiling.settings.enable_tiling_popup
            {
                self.try_open_tiling_popup(&mon_name, true);
            }
        }

        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Untiles a tiled or maximized window and restores its pre-tile floating size/position.
    pub fn untile_window(
        &mut self,
        id: u64,
        restore_full_pos: bool,
        pointer_anchor: Option<(f64, f64)>,
    ) -> Option<RectI32> {
        let rw = self.windows.iter().find(|w| w.id == id)?.clone();
        let output = self.output_for_window(&rw)?;
        let wa = self.output_workarea(&output);

        let (old_rect, target_rect) = {
            let mut meta = rw.meta.lock().unwrap_or_else(|e| e.into_inner());
            let current = meta.last_rect;
            let saved = meta.saved_floating_rect.take().unwrap_or(RectI32::new(
                wa.x + wa.width / 8,
                wa.y + wa.height / 8,
                (wa.width * 3 / 4).max(400),
                (wa.height * 3 / 4).max(300),
            ));
            let restored = if restore_full_pos {
                saved
            } else if let Some((px, py)) = pointer_anchor {
                let frac_x = if current.width > 0 {
                    ((px - current.x as f64) / current.width as f64).clamp(0.1, 0.9)
                } else {
                    0.5
                };
                let nx = (px - frac_x * saved.width as f64).round() as i32;
                let ny = (py - 18.0).round() as i32;
                RectI32::new(nx, ny.max(wa.y), saved.width, saved.height)
            } else {
                RectI32::new(current.x, current.y, saved.width, saved.height)
            };
            meta.is_tiled = false;
            meta.tiled_rect = None;
            meta.tile_workarea = None;
            meta.tile_ratios = None;
            meta.needs_workarea_refit = false;
            meta.tiled = TiledState::None;
            (current, restored)
        };

        self.tiling.clear_window(id);
        rw.set_maximized(false);
        rw.configure_rect(target_rect);
        self.place_space_window(&rw, (target_rect.x, target_rect.y));
        if restore_full_pos && self.tiling.settings.enable_untile_animations {
            self.start_geometry_anim_retargeted(id, old_rect, target_rect);
        }
        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
        Some(target_rect)
    }

    /// Returns `true` when `rw` participates in forced Tiling Window Mode auto-layout.
    /// Dialogs/sheets, Spotlight, Desktop Icons, override-redirect, minimized, and fullscreen windows stay excluded.
    pub fn is_auto_tile_candidate(&self, rw: &RingoWindow) -> bool {
        let app_id = rw.app_id();
        if rw.is_hidden_helper()
            || is_spotlight_window(&app_id)
            || is_desktop_icons_window(&app_id)
            || is_shell_ui_window(&app_id)
            || rw.is_override_redirect()
            || rw.is_minimized()
            || rw.is_fullscreen()
        {
            return false;
        }
        if rw
            .meta
            .lock()
            .map(|m| m.fullscreen_space.is_some())
            .unwrap_or(false)
        {
            return false;
        }
        let monitor = rw
            .meta
            .lock()
            .map(|m| m.monitor.clone())
            .unwrap_or_default();
        if let Some(out) = self.outputs.iter().find(|o| o.name() == monitor) {
            if let Some(out_geo) = self.space.output_geometry(out) {
                if self.is_window_effective_fullscreen(rw, out_geo) {
                    return false;
                }
            }
        }
        if let Some(wl) = rw.as_wayland() {
            if wl.toplevel().and_then(|t| t.parent()).is_some() {
                return false;
            }
        }
        if let Some(x11) = rw.as_x11() {
            if x11.is_transient_for().is_some() {
                return false;
            }
            if !matches!(
                x11.window_type(),
                None | Some(smithay::xwayland::xwm::WmWindowType::Normal)
            ) {
                return false;
            }
        }
        true
    }

    /// Starts a geometry glide animation from the window's live interpolated visual rect
    /// (preventing jumps when rapid tiling/swapping retargets an in-flight transition).
    pub fn start_geometry_anim_retargeted(
        &mut self,
        id: u64,
        fallback_from: RectI32,
        to: RectI32,
    ) {
        let from = self
            .animations
            .current_window_visual_rect(id, Instant::now(), fallback_from);
        if from == to || from.width <= 0 || from.height <= 0 {
            return;
        }
        let out_name = self
            .ringo_window_by_id(id)
            .and_then(|w| w.meta.lock().ok().map(|m| m.monitor.clone()))
            .unwrap_or_default();
        if self.tiling.settings.tiling_window_mode {
            self.animations.start_window_on_output(
                id,
                WindowAnimKind::TilingGeometry { from, to },
                None,
                out_name,
            );
        } else if self.tiling.settings.enable_tile_animations {
            self.animations.start_window_on_output(
                id,
                WindowAnimKind::Geometry { from, to },
                None,
                out_name,
            );
        }
    }

    fn apply_tiling_mode_rect(
        &mut self,
        id: u64,
        logical_rect: RectI32,
        mon_name: &str,
        wa: RectI32,
        animate: bool,
    ) {
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let is_maximize = classify_tiled_state(logical_rect, wa) == TiledState::Maximized;
        let maximize_with_gap = self.tiling.settings.maximize_with_gap;
        let actual_rect = if is_maximize && !maximize_with_gap {
            wa
        } else {
            rect_add_gaps(logical_rect, wa, &self.tiling.settings)
        };
        let coarse_state = classify_tiled_state(logical_rect, wa);

        let old_rect = {
            let mut meta = rw.meta.lock().unwrap_or_else(|e| e.into_inner());
            let prev = meta.last_rect;
            if meta.saved_floating_rect.is_none()
                && !meta.is_tiled
                && meta.tiled == TiledState::None
                && meta.first_buffer_committed
            {
                meta.saved_floating_rect = Some(prev);
            }
            meta.monitor = mon_name.to_string();
            meta.is_tiled = !is_maximize;
            meta.tiled_rect = Some(logical_rect);
            meta.tile_workarea = Some(wa);
            meta.tile_ratios = TileRatios::from_rect(logical_rect, wa);
            meta.needs_workarea_refit = false;
            meta.tiled = coarse_state;
            prev
        };

        // Always release `meta` lock before calling RingoWindow methods (mutex hygiene).
        rw.set_fullscreen(false);
        rw.set_maximized(is_maximize && !maximize_with_gap);
        rw.configure_rect(actual_rect);
        self.place_space_window(&rw, (actual_rect.x, actual_rect.y));
        if animate {
            self.start_geometry_anim_retargeted(id, old_rect, actual_rect);
        }
    }

    fn tiling_mode_candidates_on(&self, workspace: usize, mon_name: &str) -> Vec<TiledWindowInfo> {
        let mut out = Vec::new();
        for rw in &self.windows {
            if !self.is_auto_tile_candidate(rw) {
                continue;
            }
            let (ws, mon, sticky, tiled_rect, last_rect) = rw
                .meta
                .lock()
                .map(|m| {
                    (
                        m.workspace,
                        m.monitor.clone(),
                        m.sticky,
                        m.tiled_rect,
                        m.last_rect,
                    )
                })
                .unwrap_or((0, String::new(), false, None, RectI32::default()));
            if (ws == workspace || sticky) && mon == mon_name {
                out.push(TiledWindowInfo {
                    id: rw.id,
                    tiled_rect: tiled_rect.unwrap_or(last_rect),
                });
            }
        }
        out
    }

    fn sync_tiling_mode_group(&mut self, ids: &[u64]) {
        if ids.len() >= 2 {
            self.tiling.update_tile_group(ids);
        } else if let Some(&only_id) = ids.first() {
            self.tiling.clear_window(only_id);
        }
    }

    /// Inserts `id` into the forced Tile Assistant layout for its `(workspace, monitor)`.
    /// 1 window = maximized; 2+ windows = non-overlapping full workarea partition.
    pub fn auto_tile_on_window_open(&mut self, id: u64, animate_new: bool) {
        if !self.tiling.settings.tiling_window_mode {
            return;
        }
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        if !self.is_auto_tile_candidate(&rw) {
            return;
        }
        let (ws, mon_name) = rw
            .meta
            .lock()
            .map(|m| (m.workspace, m.monitor.clone()))
            .unwrap_or((self.workspaces.active(), String::new()));
        let Some(output) = self.output_by_name(&mon_name).or_else(|| self.active_output()) else {
            return;
        };
        let mon = output.name();
        let wa = self.output_workarea(&output);

        let existing: Vec<TiledWindowInfo> = self
            .tiling_mode_candidates_on(ws, &mon)
            .into_iter()
            .filter(|w| w.id != id)
            .collect();
        let preferred = self.focused_window_id.filter(|&f| f != id);
        let (updates, new_rect) = compute_tiling_mode_insert(wa, &existing, preferred);

        for (uid, urect) in updates {
            self.apply_tiling_mode_rect(uid, urect, &mon, wa, true);
        }
        self.apply_tiling_mode_rect(id, new_rect, &mon, wa, animate_new);

        let mut group_ids: Vec<u64> = existing.into_iter().map(|w| w.id).collect();
        group_ids.push(id);
        self.sync_tiling_mode_group(&group_ids);
        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Reclaims space vacated when a window closes, minimizes, or leaves `(workspace, mon_name)`.
    pub fn reclaim_tiling_mode_on_leave(
        &mut self,
        workspace: usize,
        mon_name: &str,
        freed_rect: Option<RectI32>,
    ) {
        if !self.tiling.settings.tiling_window_mode {
            return;
        }
        let Some(output) = self.output_by_name(mon_name) else {
            return;
        };
        let wa = self.output_workarea(&output);
        let remaining = self.tiling_mode_candidates_on(workspace, mon_name);
        if remaining.is_empty() {
            return;
        }
        let plan = compute_tiling_mode_reclaim(wa, &remaining, freed_rect);
        for (wid, rect) in &plan {
            let current = self
                .windows
                .iter()
                .find(|w| w.id == *wid)
                .and_then(|w| w.meta.lock().ok().and_then(|m| m.tiled_rect));
            if current != Some(*rect) {
                self.apply_tiling_mode_rect(*wid, *rect, mon_name, wa, true);
            }
        }
        let group_ids: Vec<u64> = remaining.into_iter().map(|w| w.id).collect();
        self.sync_tiling_mode_group(&group_ids);
        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Reconciles `(workspace, mon_name)` to a clean non-overlapping full partition.
    pub fn retile_workspace_monitor(&mut self, workspace: usize, mon_name: &str) {
        if !self.tiling.settings.tiling_window_mode {
            return;
        }
        let Some(output) = self.output_by_name(mon_name) else {
            return;
        };
        let wa = self.output_workarea(&output);
        let candidates = self.tiling_mode_candidates_on(workspace, mon_name);
        if candidates.is_empty() {
            return;
        }
        let rects: Vec<RectI32> = candidates.iter().map(|w| w.tiled_rect).collect();
        let all_have_tile_meta = candidates.iter().all(|c| {
            self.windows
                .iter()
                .find(|w| w.id == c.id)
                .and_then(|w| w.meta.lock().ok())
                .is_some_and(|m| m.tiled_rect.is_some() && m.tile_workarea == Some(wa))
        });
        if all_have_tile_meta && is_valid_full_partition(wa, &rects) {
            let ids: Vec<u64> = candidates.iter().map(|w| w.id).collect();
            self.sync_tiling_mode_group(&ids);
            return;
        }
        let slots = compute_tiling_mode_partition(wa, candidates.len());
        let ids: Vec<u64> = candidates.iter().map(|w| w.id).collect();
        for (w, slot) in candidates.into_iter().zip(slots) {
            self.apply_tiling_mode_rect(w.id, slot, mon_name, wa, true);
        }
        self.sync_tiling_mode_group(&ids);
        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Enforces Tiling Window Mode across every `(workspace, monitor)` pair with open windows.
    pub fn retile_all_active_outputs(&mut self) {
        if !self.tiling.settings.tiling_window_mode {
            return;
        }
        let mut pairs: HashSet<(usize, String)> = HashSet::new();
        for rw in &self.windows {
            if !self.is_auto_tile_candidate(rw) {
                continue;
            }
            if let Ok(m) = rw.meta.lock() {
                if !m.monitor.is_empty() {
                    pairs.insert((m.workspace, m.monitor.clone()));
                }
            }
        }
        for (ws, mon) in pairs {
            self.retile_workspace_monitor(ws, &mon);
        }
    }

    /// Smoothly swaps the tile slots of `id_a` and `id_b` in parallel using Hyprland glide curves.
    pub fn swap_tiled_windows(
        &mut self,
        id_a: u64,
        id_b: u64,
        override_origin_a: Option<RectI32>,
    ) {
        if id_a == id_b {
            return;
        }
        let (Some(win_a), Some(win_b)) = (
            self.windows.iter().find(|w| w.id == id_a).cloned(),
            self.windows.iter().find(|w| w.id == id_b).cloned(),
        ) else {
            return;
        };
        let (rect_a, mon_a, ws_a) = win_a
            .meta
            .lock()
            .map(|m| (m.tiled_rect.unwrap_or(m.last_rect), m.monitor.clone(), m.workspace))
            .unwrap_or((RectI32::default(), String::new(), 0));
        let (rect_b, mon_b) = win_b
            .meta
            .lock()
            .map(|m| (m.tiled_rect.unwrap_or(m.last_rect), m.monitor.clone()))
            .unwrap_or((RectI32::default(), String::new()));

        let slot_a = override_origin_a.unwrap_or(rect_a);
        let slot_b = rect_b;
        let (Some(out_a), Some(out_b)) = (self.output_by_name(&mon_a), self.output_by_name(&mon_b))
        else {
            return;
        };
        let wa_a = self.output_workarea(&out_a);
        let wa_b = self.output_workarea(&out_b);

        if mon_a == mon_b {
            self.apply_tiling_mode_rect(id_a, slot_b, &mon_a, wa_a, true);
            self.apply_tiling_mode_rect(id_b, slot_a, &mon_a, wa_a, true);
            let ids: Vec<u64> = self
                .tiling_mode_candidates_on(ws_a, &mon_a)
                .into_iter()
                .map(|w| w.id)
                .collect();
            self.sync_tiling_mode_group(&ids);
        } else {
            self.apply_tiling_mode_rect(id_a, slot_b, &mon_b, wa_b, true);
            self.apply_tiling_mode_rect(id_b, slot_a, &mon_a, wa_a, true);
        }
        self.focus_window_internal(id_a, false);
        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Swaps the focused tiled window with its nearest neighbor in `dir`.
    pub fn swap_focused_in_direction(&mut self, dir: Direction) {
        let Some(fid) = self.focused_window_id else {
            return;
        };
        let Some(fw) = self.windows.iter().find(|w| w.id == fid).cloned() else {
            return;
        };
        let (ws, mon, curr_opt) = fw
            .meta
            .lock()
            .map(|m| (m.workspace, m.monitor.clone(), m.tiled_rect))
            .unwrap_or((self.workspaces.active(), String::new(), None));
        let Some(curr) = curr_opt else {
            return;
        };
        let cands = self.tiling_mode_candidates_on(ws, &mon);
        if cands.len() < 2 {
            return;
        }
        let rects: Vec<RectI32> = cands.iter().map(|w| w.tiled_rect).collect();
        if let Some(nr) = rect_get_neighbor(curr, &rects, dir, true) {
            if let Some(target) = cands.iter().find(|w| w.id != fid && w.tiled_rect == nr) {
                self.swap_tiled_windows(fid, target.id, None);
            }
        }
    }

    /// Focuses the nearest visible window in `dir` on visible workspaces.
    pub fn focus_window_in_direction(&mut self, dir: Direction) {
        let candidates: Vec<(u64, RectI32)> = self
            .windows
            .iter()
            .filter_map(|w| {
                let app_id = w.app_id();
                if w.is_hidden_helper()
                    || is_desktop_icons_window(&app_id)
                    || is_spotlight_window(&app_id)
                {
                    return None;
                }
                let m = w.meta.lock().ok()?;
                if m.minimized || (!self.is_workspace_visible(m.workspace) && !m.sticky) {
                    return None;
                }
                let rect = m.tiled_rect.unwrap_or(m.last_rect);
                if rect.is_empty() {
                    return None;
                }
                Some((w.id, rect))
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        let Some(fid) = self.focused_window_id else {
            if let Some(mru) = self
                .mru_ordered_windows()
                .into_iter()
                .find(|w| candidates.iter().any(|(id, _)| *id == w.id))
            {
                self.focus_window(mru.id);
            }
            return;
        };
        let Some((_, cur_rect)) = candidates.iter().find(|(id, _)| *id == fid).copied() else {
            self.focus_window(candidates[0].0);
            return;
        };
        let (cx, cy) = cur_rect.center();
        let best = candidates
            .into_iter()
            .filter(|(id, _)| *id != fid)
            .filter_map(|(id, rect)| {
                let (ox, oy) = rect.center();
                let dx = ox - cx;
                let dy = oy - cy;
                let score = match dir {
                    Direction::West if dx < 0 => Some((-dx) + 2 * dy.abs()),
                    Direction::East if dx > 0 => Some(dx + 2 * dy.abs()),
                    Direction::North if dy < 0 => Some((-dy) + 2 * dx.abs()),
                    Direction::South if dy > 0 => Some(dy + 2 * dx.abs()),
                    _ => None,
                }?;
                Some((score, id))
            })
            .min_by_key(|&(score, _)| score);
        if let Some((_, best_id)) = best {
            self.focus_window(best_id);
        }
    }

    /// Swaps a tiled window with its neighbor if one exists in `dir`, otherwise snaps/restores.
    pub fn swap_or_snap_in_direction(&mut self, dir: Direction) {
        if let Some(fid) = self.focused_window_id {
            if let Some(fw) = self.windows.iter().find(|w| w.id == fid).cloned() {
                let (ws, mon, curr_opt) = fw
                    .meta
                    .lock()
                    .map(|m| (m.workspace, m.monitor.clone(), m.tiled_rect))
                    .unwrap_or((self.workspaces.active(), String::new(), None));
                if let Some(curr) = curr_opt {
                    let cands = self.tiling_mode_candidates_on(ws, &mon);
                    if cands.len() >= 2 {
                        let rects: Vec<RectI32> = cands.iter().map(|w| w.tiled_rect).collect();
                        if let Some(nr) = rect_get_neighbor(curr, &rects, dir, true) {
                            if let Some(target) = cands.iter().find(|w| w.id != fid && w.tiled_rect == nr) {
                                self.swap_tiled_windows(fid, target.id, None);
                                return;
                            }
                        }
                    }
                }
            }
            let fallback = match dir {
                Direction::West => TileAction::LeftHalf,
                Direction::East => TileAction::RightHalf,
                Direction::North => TileAction::Maximize,
                Direction::South => TileAction::Restore,
            };
            self.execute_tile_action(Some(fid), fallback);
        }
    }

    /// Toggles the focused window between floating and tiled states (`Super+T`).
    pub fn toggle_floating_tiling(&mut self) {
        let Some(id) = self.focused_window_id else {
            return;
        };
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let (is_tiled, coarse, before_rect) = rw
            .meta
            .lock()
            .map(|m| (m.is_tiled, m.tiled, m.last_rect))
            .unwrap_or((false, TiledState::None, RectI32::default()));
        let label = if is_tiled || coarse != TiledState::None {
            self.untile_window(id, true, None);
            "フローティング"
        } else {
            self.execute_tile_action(Some(id), TileAction::AutoTile);
            let after_tiled = rw
                .meta
                .lock()
                .map(|m| m.is_tiled || m.tiled != TiledState::None || m.last_rect != before_rect)
                .unwrap_or(false);
            if !after_tiled {
                self.apply_tile_state(id, TiledState::Maximized);
            }
            "タイリング"
        };
        self.emit_event(CompositorEvent::Osd(OsdEvent {
            kind: ringo_ipc::OsdKind::Custom,
            level: None,
            max_level: None,
            muted: false,
            icon_name: Some("view-grid-symbolic".into()),
            label: Some(label.into()),
        }));
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Toggles horizontal/vertical split orientation for the focused window (`Super+J`).
    pub fn toggle_window_split(&mut self) {
        let Some(id) = self.focused_window_id else {
            return;
        };
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let (ws, mon, coarse) = rw
            .meta
            .lock()
            .map(|m| (m.workspace, m.monitor.clone(), m.tiled))
            .unwrap_or((self.workspaces.active(), String::new(), TiledState::None));
        if self.tiling.settings.tiling_window_mode && self.is_auto_tile_candidate(&rw) {
            let cands = self.tiling_mode_candidates_on(ws, &mon);
            if cands.len() >= 2 {
                let first_id = cands[0].id;
                let second_id = cands[1].id;
                if let (Some(w0), Some(w1)) = (
                    self.windows.iter().position(|w| w.id == first_id),
                    self.windows.iter().position(|w| w.id == second_id),
                ) {
                    self.windows.swap(w0, w1);
                }
                self.retile_workspace_monitor(ws, &mon);
                return;
            }
        }
        let next = match coarse {
            TiledState::LeftHalf | TiledState::RightHalf => TileAction::TopHalf,
            _ => TileAction::LeftHalf,
        };
        self.execute_tile_action(Some(id), next);
    }

    /// Toggles Ringo tiling window mode and persists it to dconf (`Super+L` / `Super+Alt+L`).
    pub fn toggle_tiling_window_mode(&mut self) {
        let next = !self.tiling.settings.tiling_window_mode;
        self.apply_ipc_command(CompositorCommand::SetTilingWindowMode(next));
        spawn_detached(
            &format!(
                "dconf write /org/ringo/shell/extensions/desktop/tiling-window-mode {}",
                if next { "true" } else { "false" }
            ),
            &[],
        );
        self.emit_event(CompositorEvent::Osd(OsdEvent {
            kind: ringo_ipc::OsdKind::Custom,
            level: None,
            max_level: None,
            muted: false,
            icon_name: Some("view-grid-symbolic".into()),
            label: Some(if next {
                "タイリングウィンドウモード: オン".into()
            } else {
                "タイリングウィンドウモード: オフ".into()
            }),
        }));
    }

    /// Pops the focused window out as floating and toggles sticky (all-Spaces pin) (`Super+O`).
    pub fn pop_window_out(&mut self) {
        let Some(id) = self.focused_window_id else {
            return;
        };
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let is_tiled = rw
            .meta
            .lock()
            .map(|m| m.is_tiled || m.tiled != TiledState::None)
            .unwrap_or(false);
        if is_tiled {
            self.untile_window(id, true, None);
        }
        let sticky_now = if let Ok(mut m) = rw.meta.lock() {
            m.sticky = !m.sticky;
            m.sticky
        } else {
            return;
        };
        self.emit_event(CompositorEvent::Osd(OsdEvent {
            kind: ringo_ipc::OsdKind::Custom,
            level: None,
            max_level: None,
            muted: false,
            icon_name: Some("view-pin-symbolic".into()),
            label: Some(if sticky_now {
                "ピン留め (全スペース表示): オン".into()
            } else {
                "ピン留め (全スペース表示): オフ".into()
            }),
        }));
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Moves the focused window to/from the scratchpad (`Super+Alt+S`).
    pub fn move_focused_to_scratchpad(&mut self) {
        let Some(id) = self.focused_window_id else {
            return;
        };
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        if is_desktop_icons_window(&rw.app_id()) {
            return;
        }
        if let Some(pos) = self.scratchpad_windows.iter().position(|&wid| wid == id) {
            self.scratchpad_windows.remove(pos);
            self.emit_event(CompositorEvent::Osd(OsdEvent {
                kind: ringo_ipc::OsdKind::Custom,
                level: None,
                max_level: None,
                muted: false,
                icon_name: Some("window-restore-symbolic".into()),
                label: Some("スクラッチパッドから解除".into()),
            }));
        } else {
            self.scratchpad_windows.push(id);
            self.minimize_window(id);
            self.emit_event(CompositorEvent::Osd(OsdEvent {
                kind: ringo_ipc::OsdKind::Custom,
                level: None,
                max_level: None,
                muted: false,
                icon_name: Some("window-minimize-symbolic".into()),
                label: Some("スクラッチパッドへ移動".into()),
            }));
        }
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Toggles visibility of the scratchpad window(s) on the active workspace (`Super+S`).
    pub fn toggle_scratchpad(&mut self) {
        let alive_ids: HashSet<u64> = self.windows.iter().map(|w| w.id).collect();
        self.scratchpad_windows.retain(|id| alive_ids.contains(id));
        if self.scratchpad_windows.is_empty() {
            self.emit_event(CompositorEvent::Osd(OsdEvent {
                kind: ringo_ipc::OsdKind::Custom,
                level: None,
                max_level: None,
                muted: false,
                icon_name: Some("dialog-information-symbolic".into()),
                label: Some("スクラッチパッドは空です".into()),
            }));
            return;
        }
        let visible_sp: Vec<u64> = self
            .scratchpad_windows
            .iter()
            .copied()
            .filter(|id| {
                self.windows
                    .iter()
                    .find(|w| w.id == *id)
                    .and_then(|w| w.meta.lock().ok())
                    .is_some_and(|m| !m.minimized && self.is_workspace_visible(m.workspace))
            })
            .collect();
        if !visible_sp.is_empty() {
            for id in visible_sp {
                self.minimize_window(id);
            }
            return;
        }
        let target_id = *self.scratchpad_windows.last().unwrap();
        let Some(rw) = self.windows.iter().find(|w| w.id == target_id).cloned() else {
            return;
        };
        let output = self
            .output_for_window(&rw)
            .or_else(|| self.outputs.first().cloned());
        if let Some(out) = output {
            let wa = self.output_workarea(&out);
            let mon_name = out.name();
            let mon_ws = self.workspace_for_output(&mon_name);
            let w = (wa.width as f32 * 0.70).round() as i32;
            let h = (wa.height as f32 * 0.70).round() as i32;
            let w = w.clamp(320, wa.width.max(320));
            let h = h.clamp(240, wa.height.max(240));
            let x = wa.x + (wa.width - w) / 2;
            let y = wa.y + (wa.height - h) / 2;
            let rect = RectI32::new(x, y, w, h);
            if let Ok(mut m) = rw.meta.lock() {
                m.workspace = mon_ws;
                m.monitor = mon_name;
                m.minimized = false;
                m.is_tiled = false;
                m.tiled = TiledState::None;
                m.tiled_rect = None;
                m.last_rect = rect;
            }
            rw.configure_rect(rect);
            self.place_space_window(&rw, (x, y));
        } else {
            let active_ws = self.workspaces.active();
            if let Ok(mut m) = rw.meta.lock() {
                m.workspace = active_ws;
                m.minimized = false;
            }
        }
        self.focus_window(target_id);
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Sends close requests to all normal windows on visible workspaces (`Ctrl+Alt+Delete`).
    pub fn close_all_windows(&mut self) {
        let targets: Vec<RingoWindow> = self
            .windows
            .iter()
            .filter(|w| {
                !w.is_hidden_helper()
                    && self.is_workspace_visible(w.workspace())
                    && !is_desktop_icons_window(&w.app_id())
            })
            .cloned()
            .collect();
        for w in targets {
            w.send_close();
        }
    }

    /// Resizes the focused window by `(dw, dh)` clamped inside its monitor workarea.
    pub fn resize_focused_window(&mut self, dw: i32, dh: i32) {
        let Some(id) = self.focused_window_id else {
            return;
        };
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let Some(output) = self.output_for_window(&rw) else {
            return;
        };
        let wa = self.output_workarea(&output);
        let (is_tiled, cur_rect) = rw
            .meta
            .lock()
            .map(|m| (m.is_tiled || m.tiled != TiledState::None, m.tiled_rect.unwrap_or(m.last_rect)))
            .unwrap_or((false, RectI32::default()));
        if is_tiled {
            self.untile_window(id, false, None);
        }
        let max_w = wa.width.max(240);
        let max_h = wa.height.max(160);
        let new_w = (cur_rect.width + dw).clamp(240, max_w);
        let new_h = (cur_rect.height + dh).clamp(160, max_h);
        let new_x = cur_rect.x.clamp(wa.x, wa.x + (wa.width - new_w).max(0));
        let new_y = cur_rect.y.clamp(wa.y, wa.y + (wa.height - new_h).max(0));
        let new_rect = RectI32::new(new_x, new_y, new_w, new_h);
        if let Ok(mut m) = rw.meta.lock() {
            m.last_rect = new_rect;
        }
        rw.configure_rect(new_rect);
        self.place_space_window(&rw, (new_x, new_y));
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Switches to the previously active workspace (`Super+Ctrl+Tab`).
    pub fn switch_former_workspace(&mut self) {
        let from = self.workspaces.active();
        let from_row = self.workspaces.active_row();
        if self
            .workspaces
            .switch_to_former_for_monitors(self.visible_monitor_count())
        {
            self.finish_workspace_switch(from, from_row, true);
        }
    }

    /// Moves keyboard focus (and pointer when empty) to the next/previous monitor (`Ctrl+Alt+Tab`).
    pub fn focus_monitor_delta(&mut self, delta: i32) {
        if self.outputs.len() < 2 {
            return;
        }
        let current_name = self
            .focused_window_id
            .and_then(|fid| self.windows.iter().find(|w| w.id == fid))
            .and_then(|w| w.meta.lock().ok().map(|m| m.monitor.clone()))
            .or_else(|| {
                let px = self.pointer_location.x.round() as i32;
                let py = self.pointer_location.y.round() as i32;
                self.outputs.iter().find_map(|o| {
                    let g = self.space.output_geometry(o)?;
                    let r = RectI32::new(g.loc.x, g.loc.y, g.size.w, g.size.h);
                    r.contains(px, py).then(|| o.name())
                })
            });
        let cur_idx = current_name
            .as_deref()
            .and_then(|n| self.outputs.iter().position(|o| o.name() == n))
            .unwrap_or(0);
        let len = self.outputs.len() as isize;
        let next_idx = (cur_idx as isize + delta as isize).rem_euclid(len) as usize;
        let target_out = self.outputs[next_idx].clone();
        let target_name = target_out.name();
        let target_ws = self.workspace_for_output(&target_name);
        if let Some(win) = self.mru_ordered_windows().into_iter().find(|w| {
            let app_id = w.app_id();
            if w.is_hidden_helper()
                || is_desktop_icons_window(&app_id)
                || is_spotlight_window(&app_id)
            {
                return false;
            }
            w.meta
                .lock()
                .ok()
                .is_some_and(|m| !m.minimized && (m.workspace == target_ws || m.sticky) && m.monitor == target_name)
        }) {
            self.focus_window(win.id);
        } else if let Some(geo) = self.space.output_geometry(&target_out) {
            self.pointer_location = (
                geo.loc.x as f64 + geo.size.w as f64 * 0.5,
                geo.loc.y as f64 + geo.size.h as f64 * 0.5,
            )
                .into();
            self.needs_redraw = true;
        }
    }

    /// Moves the focused window to the nearest monitor in `dir` (`Super+Shift+Ctrl+Arrows`).
    pub fn move_focused_to_monitor_direction(&mut self, dir: Direction) {
        if self.outputs.len() < 2 {
            return;
        }
        let Some(id) = self.focused_window_id else {
            return;
        };
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let Some(cur_out) = self.output_for_window(&rw) else {
            return;
        };
        let cur_name = cur_out.name();
        let Some(cur_geo) = self.space.output_geometry(&cur_out) else {
            return;
        };
        let cx = cur_geo.loc.x + cur_geo.size.w / 2;
        let cy = cur_geo.loc.y + cur_geo.size.h / 2;
        let target_out = self
            .outputs
            .iter()
            .filter(|o| o.name() != cur_name)
            .filter_map(|o| {
                let g = self.space.output_geometry(o)?;
                let ox = g.loc.x + g.size.w / 2;
                let oy = g.loc.y + g.size.h / 2;
                let dx = ox - cx;
                let dy = oy - cy;
                let score = match dir {
                    Direction::West if dx < 0 => Some((-dx) + 2 * dy.abs()),
                    Direction::East if dx > 0 => Some(dx + 2 * dy.abs()),
                    Direction::North if dy < 0 => Some((-dy) + 2 * dx.abs()),
                    Direction::South if dy > 0 => Some(dy + 2 * dx.abs()),
                    _ => None,
                }?;
                Some((score, o.clone()))
            })
            .min_by_key(|(s, _)| *s)
            .map(|(_, o)| o);
        let Some(dest_out) = target_out else {
            return;
        };
        let dest_name = dest_out.name();
        let dest_wa = self.output_workarea(&dest_out);
        let (ws, last_rect, tiled_rect, was_tiled) = rw
            .meta
            .lock()
            .map(|m| (m.workspace, m.last_rect, m.tiled_rect, m.is_tiled))
            .unwrap_or((self.workspaces.active(), RectI32::default(), None, false));
        let w = last_rect.width.clamp(240, dest_wa.width.max(240));
        let h = last_rect.height.clamp(160, dest_wa.height.max(160));
        let x = dest_wa.x + (dest_wa.width - w) / 2;
        let y = dest_wa.y + (dest_wa.height - h) / 2;
        let new_rect = RectI32::new(x, y, w, h);
        let dest_ws = self.workspace_for_output(&dest_name);
        let tiling_candidate =
            self.tiling.settings.tiling_window_mode && self.is_auto_tile_candidate(&rw);
        if was_tiled {
            self.tiling.clear_window(id);
        }
        if let Ok(mut m) = rw.meta.lock() {
            m.monitor = dest_name.clone();
            if !m.sticky {
                m.workspace = dest_ws;
            }
            m.is_tiled = false;
            m.tiled = TiledState::None;
            m.tiled_rect = None;
            if !tiling_candidate {
                m.last_rect = new_rect;
            }
        }
        if tiling_candidate {
            self.reclaim_tiling_mode_on_leave(ws, &cur_name, tiled_rect);
            self.auto_tile_on_window_open(id, true);
        } else {
            rw.configure_rect(new_rect);
            self.place_space_window(&rw, (x, y));
        }
        self.reconcile_workspaces();
        self.focus_window(id);
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Toggles window and screen gaps between saved values (default 8px) and 0px (`Super+Shift+BackSpace`).
    pub fn toggle_window_gaps(&mut self) {
        let s = &mut self.tiling.settings;
        let has_gaps = s.window_gap > 0
            || s.single_screen_gap > 0
            || s.screen_top_gap > 0
            || s.screen_left_gap > 0
            || s.screen_right_gap > 0
            || s.screen_bottom_gap > 0;
        let next_vals = if has_gaps {
            self.saved_gaps = Some([
                s.window_gap,
                s.single_screen_gap,
                s.screen_top_gap,
                s.screen_left_gap,
                s.screen_right_gap,
                s.screen_bottom_gap,
            ]);
            [0, 0, 0, 0, 0, 0]
        } else {
            self.saved_gaps.take().unwrap_or([8, 8, 8, 8, 8, 8])
        };
        s.window_gap = next_vals[0];
        s.single_screen_gap = next_vals[1];
        s.screen_top_gap = next_vals[2];
        s.screen_left_gap = next_vals[3];
        s.screen_right_gap = next_vals[4];
        s.screen_bottom_gap = next_vals[5];
        self.settings.tiling_gap = next_vals[0];
        self.settings.tiling = self.tiling.settings.clone();
        self.retile_all_active_outputs();
        self.emit_event(CompositorEvent::Osd(OsdEvent {
            kind: ringo_ipc::OsdKind::Custom,
            level: None,
            max_level: None,
            muted: false,
            icon_name: Some("view-grid-symbolic".into()),
            label: Some(format!("ウィンドウ間隔: {}px", next_vals[0])),
        }));
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Emits an OSD showing the current date and time (`Super+Ctrl+Alt+T`).
    pub fn show_time_osd(&mut self) {
        let now = chrono::Local::now().format("%Y年%m月%d日 %H:%M:%S").to_string();
        self.emit_event(CompositorEvent::Osd(OsdEvent {
            kind: ringo_ipc::OsdKind::Custom,
            level: None,
            max_level: None,
            muted: false,
            icon_name: Some("preferences-system-time-symbolic".into()),
            label: Some(now),
        }));
    }

    pub fn toggle_tiling_to_rect(&mut self, id: u64, logical_rect: RectI32, ignore_ta: bool) {
        let already_same = self
            .windows
            .iter()
            .find(|w| w.id == id)
            .and_then(|w| w.meta.lock().ok())
            .is_some_and(|m| m.tiled_rect == Some(logical_rect));
        if already_same {
            self.untile_window(id, true, None);
        } else {
            self.tile_window_to_rect(id, logical_rect, None, !ignore_ta, ignore_ta, false, None);
        }
    }

    /// Executes any Tile Assistant keyboard shortcut (`keybindingHandler.js`).
    pub fn execute_tile_action(&mut self, id: Option<u64>, action: TileAction) {
        if action == TileAction::ToggleTilingPopup {
            let next = !self.tiling.settings.enable_tiling_popup;
            self.tiling.settings.enable_tiling_popup = next;
            if !next {
                self.tiling.popup = None;
                self.sync_tiling_overlays();
            }
            self.emit_event(CompositorEvent::Osd(OsdEvent {
                kind: ringo_ipc::OsdKind::Custom,
                level: None,
                max_level: None,
                muted: false,
                icon_name: Some("view-grid-symbolic".into()),
                label: Some(if next {
                    "スナップアシスト: オン".into()
                } else {
                    "スナップアシスト: オフ".into()
                }),
            }));
            self.needs_redraw = true;
            return;
        }

        let Some(id) = id else {
            return;
        };

        if action == TileAction::OpenSnapLayouts {
            self.open_snap_layouts_modal(id);
            return;
        }

        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let Some(output) = self.output_for_window(&rw) else {
            return;
        };
        let mon_name = output.name();
        let wa = self.output_workarea(&output);
        let (is_tiled, tiled_rect, last_rect, coarse, has_saved, win_ws) = rw
            .meta
            .lock()
            .map(|m| {
                (
                    m.is_tiled,
                    m.tiled_rect,
                    m.last_rect,
                    m.tiled,
                    m.saved_floating_rect.is_some(),
                    m.workspace,
                )
            })
            .unwrap_or((false, None, RectI32::default(), TiledState::None, false, self.workspaces.active()));
        let is_maximized = coarse == TiledState::Maximized || tiled_rect == Some(wa);

        if self.tiling.settings.tiling_window_mode && self.is_auto_tile_candidate(&rw) {
            let cands = self.tiling_mode_candidates_on(win_ws, &mon_name);
            if cands.len() <= 1 {
                self.apply_tiling_mode_rect(id, wa, &mon_name, wa, true);
                self.sync_tiling_overlays();
                self.snapshot_dirty = true;
                self.needs_redraw = true;
                return;
            }
            match action {
                TileAction::LeftHalf | TileAction::LeftHalfIgnoreTa => {
                    self.swap_focused_in_direction(Direction::West);
                }
                TileAction::RightHalf | TileAction::RightHalfIgnoreTa => {
                    self.swap_focused_in_direction(Direction::East);
                }
                TileAction::TopHalf | TileAction::TopHalfIgnoreTa | TileAction::Maximize => {
                    self.swap_focused_in_direction(Direction::North);
                }
                TileAction::BottomHalf | TileAction::BottomHalfIgnoreTa | TileAction::Restore => {
                    self.swap_focused_in_direction(Direction::South);
                }
                TileAction::AutoTile => {
                    self.retile_workspace_monitor(win_ws, &mon_name);
                }
                _ => {
                    self.retile_workspace_monitor(win_ws, &mon_name);
                }
            }
            return;
        }

        match action {
            TileAction::Restore => {
                if is_tiled || is_maximized || has_saved {
                    self.untile_window(id, true, None);
                }
            }
            TileAction::Center => {
                if is_tiled {
                    if let Some(curr) = tiled_rect {
                        let centered = RectI32::new(
                            wa.x + (wa.width - curr.width) / 2,
                            wa.y + (wa.height - curr.height) / 2,
                            curr.width,
                            curr.height,
                        );
                        if centered != curr {
                            self.tile_window_to_rect(id, centered, Some(mon_name), false, false, false, None);
                        }
                    }
                } else if !is_maximized {
                    let nx = wa.x + (wa.width - last_rect.width) / 2;
                    let ny = wa.y + (wa.height - last_rect.height) / 2;
                    let rect = RectI32::new(nx, ny, last_rect.width, last_rect.height);
                    rw.configure_rect(rect);
                    self.place_space_window(&rw, (rect.x, rect.y));
                    self.snapshot_dirty = true;
                    self.needs_redraw = true;
                }
            }
            TileAction::AutoTile => {
                if is_maximized {
                    self.untile_window(id, true, None);
                } else {
                    let top_group = self.top_tile_group_for_monitor(&mon_name, if !is_tiled { Some(id) } else { None });
                    let occ: Vec<RectI32> = top_group.iter().map(|w| w.tiled_rect).collect();
                    let best = get_best_free_rect(&occ, wa, tiled_rect);
                    self.toggle_tiling_to_rect(id, best, false);
                }
            }
            TileAction::MaximizeVertically => {
                let curr = tiled_rect.unwrap_or(last_rect);
                if has_saved && curr.height == wa.height {
                    if curr.width == wa.width {
                        let saved = rw.meta.lock().ok().and_then(|m| m.saved_floating_rect).unwrap_or(curr);
                        let rect = RectI32::new(wa.x, saved.y.clamp(wa.y, wa.y2() - 64), wa.width, saved.height.min(wa.height));
                        self.tile_window_to_rect(id, rect, Some(mon_name), false, false, false, None);
                    } else {
                        self.untile_window(id, true, None);
                    }
                } else if has_saved {
                    let rect = RectI32::new(curr.x, wa.y, curr.width, wa.height);
                    self.tile_window_to_rect(id, rect, Some(mon_name), false, false, false, None);
                } else {
                    let w = (curr.width + self.tiling.settings.even_window_gap()).min(wa.width);
                    let x = (curr.x - self.tiling.settings.even_window_gap() / 2)
                        .max(wa.x)
                        .min(wa.x2() - w);
                    self.tile_window_to_rect(id, RectI32::new(x, wa.y, w, wa.height), Some(mon_name), false, false, false, None);
                }
            }
            TileAction::MaximizeHorizontally => {
                let curr = tiled_rect.unwrap_or(last_rect);
                if has_saved && curr.width == wa.width {
                    if curr.height == wa.height {
                        let saved = rw.meta.lock().ok().and_then(|m| m.saved_floating_rect).unwrap_or(curr);
                        let rect = RectI32::new(saved.x.clamp(wa.x, wa.x2() - 64), wa.y, saved.width.min(wa.width), wa.height);
                        self.tile_window_to_rect(id, rect, Some(mon_name), false, false, false, None);
                    } else {
                        self.untile_window(id, true, None);
                    }
                } else if has_saved {
                    let rect = RectI32::new(wa.x, curr.y, wa.width, curr.height);
                    self.tile_window_to_rect(id, rect, Some(mon_name), false, false, false, None);
                } else {
                    let h = (curr.height + self.tiling.settings.even_window_gap()).min(wa.height);
                    let y = (curr.y - self.tiling.settings.even_window_gap() / 2)
                        .max(wa.y)
                        .min(wa.y2() - h);
                    self.tile_window_to_rect(id, RectI32::new(wa.x, y, wa.width, h), Some(mon_name), false, false, false, None);
                }
            }
            act if act.ignores_ta() => {
                if let Some(rect) = default_tile_rect(act, wa) {
                    self.toggle_tiling_to_rect(id, rect, true);
                }
            }
            other => {
                let top_group = self.top_tile_group_for_monitor(&mon_name, Some(id));
                let occ: Vec<RectI32> = top_group.iter().map(|w| w.tiled_rect).collect();
                match self.tiling.settings.dynamic_keybinding_behavior {
                    1 => {
                        let full_group = self.top_tile_group_for_monitor(&mon_name, None);
                        let dir = match other {
                            TileAction::Maximize | TileAction::TopHalf => Some(Direction::North),
                            TileAction::BottomHalf => Some(Direction::South),
                            TileAction::LeftHalf => Some(Direction::West),
                            TileAction::RightHalf => Some(Direction::East),
                            _ => None,
                        };
                        if is_tiled && full_group.len() > 1 {
                            if let (Some(d), Some(curr_r)) = (dir, tiled_rect) {
                                let rects: Vec<RectI32> = full_group.iter().map(|w| w.tiled_rect).collect();
                                if let Some(nr) = rect_get_neighbor(curr_r, &rects, d, false) {
                                    if let Some(target) = full_group.iter().find(|w| w.tiled_rect == nr) {
                                        self.focus_window(target.id);
                                        return;
                                    }
                                }
                            }
                        }
                        if let Some(rect) = adaptive_tile_rect(other, wa, &occ, &self.tiling.settings) {
                            self.toggle_tiling_to_rect(id, rect, false);
                        }
                    }
                    2 | 3 => {
                        let win_style = self.tiling.settings.dynamic_keybinding_behavior == 3;
                        match resolve_dynamic_tiling_state(is_tiled, is_maximized, tiled_rect, wa, other, win_style) {
                            DynamicTileDecision::Untile => {
                                self.untile_window(id, true, None);
                            }
                            DynamicTileDecision::Minimize => {
                                self.minimize_window(id);
                            }
                            DynamicTileDecision::TileActionNoAnim(a) => {
                                if let Some(rect) = adaptive_tile_rect(a, wa, &occ, &self.tiling.settings) {
                                    self.tile_window_to_rect(id, rect, Some(mon_name), true, false, false, None);
                                }
                            }
                            DynamicTileDecision::ToggleAction(a) => {
                                if let Some(rect) = adaptive_tile_rect(a, wa, &occ, &self.tiling.settings) {
                                    self.toggle_tiling_to_rect(id, rect, false);
                                }
                            }
                        }
                    }
                    _ => {
                        if let Some(rect) = adaptive_tile_rect(other, wa, &occ, &self.tiling.settings) {
                            self.toggle_tiling_to_rect(id, rect, false);
                        }
                    }
                }
            }
        }
    }

    pub fn apply_tile_state(&mut self, id: u64, state: TiledState) {
        if state == TiledState::None {
            self.untile_window(id, true, None);
            return;
        }
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let Some(output) = self.output_for_window(&rw) else {
            return;
        };
        let mon_name = output.name();
        let wa = self.output_workarea(&output);
        if state == TiledState::Maximized {
            self.tile_window_to_rect(id, wa, Some(mon_name), false, false, false, None);
            return;
        }
        let action = TileAction::from_tiled_state(state);
        let top_group = self.top_tile_group_for_monitor(&mon_name, Some(id));
        let occ: Vec<RectI32> = top_group.iter().map(|w| w.tiled_rect).collect();
        if let Some(rect) = adaptive_tile_rect(action, wa, &occ, &self.tiling.settings) {
            self.tile_window_to_rect(id, rect, Some(mon_name), true, false, false, None);
        }
    }

    /// Opens the Windows 11 Snap Assist (Tiling Popup) if unambiguous free space & candidate windows exist.
    pub fn try_open_tiling_popup(&mut self, monitor_name: &str, allow_consecutive: bool) {
        let Some(output) = self.output_by_name(monitor_name) else {
            return;
        };
        let wa = self.output_workarea(&output);
        let top_group = self.top_tile_group_for_monitor(monitor_name, None);
        if top_group.is_empty() {
            return;
        }
        let occ: Vec<RectI32> = top_group.iter().map(|w| w.tiled_rect).collect();
        let Some(free_rect) = get_free_screen(&occ, wa) else {
            return;
        };

        let group_ids: HashSet<u64> = top_group.iter().map(|w| w.id).collect();
        let all_ws = self.tiling.settings.tiling_popup_all_workspace;
        let open = self.stacked_tileable_windows(None, all_ws, true);
        let candidates: Vec<TilingPopupCandidate> = open
            .into_iter()
            .filter(|w| !group_ids.contains(&w.id))
            .take(12)
            .map(|w| {
                let (ws, min, rect) = w
                    .meta
                    .lock()
                    .map(|m| (m.workspace, m.minimized, m.last_rect))
                    .unwrap_or((0, false, RectI32::new(0, 0, 800, 600)));
                let aspect = if rect.height > 0 {
                    (rect.width as f32 / rect.height as f32).clamp(0.6, 2.2)
                } else {
                    1.5
                };
                TilingPopupCandidate {
                    window_id: w.id,
                    app_id: w.app_id(),
                    title: w.title(),
                    workspace: ws,
                    minimized: min,
                    aspect_ratio: aspect,
                }
            })
            .collect();

        if candidates.is_empty() {
            return;
        }

        if self.overlays.overview_active {
            self.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);
            self.animations.set_overview_state(ringo_ipc::OverviewMode::Closed);
        }
        if self.overlays.clear_overview_drag() {
            self.cursor_status = CursorImageStatus::default_named();
        }
        self.overlays.app_grid_active = false;
        self.overlays.switcher_active = false;
        self.tiling.snap_layouts_modal = None;
        self.tiling.popup = Some(TilingPopupState {
            monitor_name: monitor_name.to_string(),
            workarea: wa,
            free_rect,
            candidates,
            selected_index: 0,
            allow_consecutive,
            shift_held: false,
            alt_held: false,
        });
        self.sync_tiling_overlays();
        self.needs_redraw = true;
    }

    pub fn confirm_tiling_popup(&mut self, index: Option<usize>, shift_held: bool, alt_held: bool) {
        let Some(mut popup) = self.tiling.popup.take() else {
            return;
        };
        if let Some(i) = index {
            if i < popup.candidates.len() {
                popup.selected_index = i;
            }
        }
        popup.shift_held = shift_held;
        popup.alt_held = alt_held;
        let target_rect = popup.effective_target_rect();
        let monitor_name = popup.monitor_name.clone();
        let allow_consecutive = popup.allow_consecutive;
        let chosen = popup.selected_window_id();
        self.sync_tiling_overlays();

        if let Some(wid) = chosen {
            self.tile_window_to_rect(
                wid,
                target_rect,
                Some(monitor_name),
                allow_consecutive,
                false,
                false,
                None,
            );
        }
    }

    pub fn open_snap_layouts_modal(&mut self, window_id: u64) {
        let Some(rw) = self.windows.iter().find(|w| w.id == window_id).cloned() else {
            return;
        };
        let Some(output) = self.output_for_window(&rw) else {
            return;
        };
        let wa = self.output_workarea(&output);
        if self.overlays.overview_active {
            self.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);
            self.animations.set_overview_state(ringo_ipc::OverviewMode::Closed);
        }
        if self.overlays.clear_overview_drag() {
            self.cursor_status = CursorImageStatus::default_named();
        }
        self.overlays.app_grid_active = false;
        self.overlays.switcher_active = false;
        self.tiling.popup = None;
        self.tiling.snap_layouts_modal = Some(SnapLayoutModalState {
            target_window_id: window_id,
            monitor_name: output.name(),
            workarea: wa,
            selected_layout: 0,
            selected_zone: 0,
        });
        self.sync_tiling_overlays();
        self.needs_redraw = true;
    }

    pub fn confirm_snap_layouts_modal(&mut self) {
        let Some(modal) = self.tiling.snap_layouts_modal.take() else {
            return;
        };
        self.sync_tiling_overlays();
        if self.tiling.settings.tiling_window_mode {
            let ws = self
                .windows
                .iter()
                .find(|w| w.id == modal.target_window_id)
                .map(|w| w.workspace())
                .unwrap_or_else(|| self.workspaces.active());
            let other_ids: Vec<u64> = self
                .tiling_mode_candidates_on(ws, &modal.monitor_name)
                .into_iter()
                .filter(|w| w.id != modal.target_window_id)
                .map(|w| w.id)
                .collect();
            let assignments = compute_snap_layout_assignments(
                modal.workarea,
                modal.selected_layout,
                modal.selected_zone,
                modal.target_window_id,
                &other_ids,
            );
            let group_ids: Vec<u64> = assignments.iter().map(|&(id, _)| id).collect();
            for (wid, rect) in assignments {
                self.apply_tiling_mode_rect(wid, rect, &modal.monitor_name, modal.workarea, true);
            }
            self.sync_tiling_mode_group(&group_ids);
            self.focus_window_internal(modal.target_window_id, false);
            self.sync_tiling_overlays();
            self.snapshot_dirty = true;
            self.needs_redraw = true;
            return;
        }
        let rect = modal.current_zone_rect();
        self.tile_window_to_rect(
            modal.target_window_id,
            rect,
            Some(modal.monitor_name),
            true,
            false,
            false,
            None,
        );
    }

    pub fn dismiss_tiling_modals(&mut self) {
        self.tiling.popup = None;
        self.tiling.snap_layouts_modal = None;
        self.sync_tiling_overlays();
        self.needs_redraw = true;
    }

    /// Decides which action a hardware power button press should trigger at `now`,
    /// enforcing debounce and sleep/resume grace periods.
    pub fn decide_power_button(
        &mut self,
        action: ringo_ipc::PowerButtonAction,
        now: Instant,
    ) -> PowerButtonDispatch {
        if self
            .last_power_button_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < POWER_BUTTON_DEBOUNCE)
        {
            return PowerButtonDispatch::Ignored;
        }
        if self
            .last_sleep_or_resume_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < POWER_BUTTON_RESUME_GRACE)
        {
            return PowerButtonDispatch::Ignored;
        }
        self.last_power_button_at = Some(now);
        match action {
            ringo_ipc::PowerButtonAction::Nothing => PowerButtonDispatch::Ignored,
            ringo_ipc::PowerButtonAction::Suspend => PowerButtonDispatch::Suspend,
            ringo_ipc::PowerButtonAction::Hibernate => PowerButtonDispatch::Hibernate,
            ringo_ipc::PowerButtonAction::Interactive => {
                if self.overlays.locked {
                    PowerButtonDispatch::Ignored
                } else {
                    PowerButtonDispatch::ShowSystemMenu
                }
            }
        }
    }

    /// Dispatches a hardware power button press according to `action`.
    pub fn execute_power_button(
        &mut self,
        action: ringo_ipc::PowerButtonAction,
        now: Instant,
    ) -> PowerButtonDispatch {
        let dispatch = self.decide_power_button(action, now);
        tracing::info!(?action, ?dispatch, locked = self.overlays.locked, "power button event");
        match dispatch {
            PowerButtonDispatch::Ignored => {}
            PowerButtonDispatch::ShowSystemMenu => {
                self.dismiss_tiling_modals();
                self.overlays.clear_overview_drag();
                if self.overlays.overview_active
                    || self.overlays.app_grid_active
                    || self.overlays.switcher_active
                {
                    self.overlays.set_overview_mode(ringo_ipc::OverviewMode::Closed);
                    self.overlays.app_grid_active = false;
                    self.overlays.switcher_active = false;
                    self.overlays.bump();
                    self.overlays.clear_cache_if_idle();
                    self.cursor_status = CursorImageStatus::default_named();
                    self.animations
                        .set_overview_state(ringo_ipc::OverviewMode::Closed);
                    self.animations.set_overlay_target(self.overlays.any_active());
                    self.snapshot_dirty = true;
                    self.needs_redraw = true;
                }
                self.emit_event(CompositorEvent::ShowSystemMenu);
            }
            PowerButtonDispatch::Suspend => {
                self.last_sleep_or_resume_at = Some(now);
                spawn_detached("systemctl suspend", &[]);
            }
            PowerButtonDispatch::Hibernate => {
                self.last_sleep_or_resume_at = Some(now);
                spawn_detached("systemctl hibernate", &[]);
            }
        }
        dispatch
    }

    pub fn start_window_move_grab(&mut self, window_id: u64, pointer: Point<f64, Logical>) {
        self.dismiss_tiling_modals();
        let Some(rw) = self.windows.iter().find(|w| w.id == window_id).cloned() else {
            return;
        };
        let already_top_and_focused = self.focused_window_id == Some(window_id)
            && self
                .space_window_for(&rw)
                .is_some_and(|elem| self.space.elements().last() == Some(&elem));
        if !already_top_and_focused {
            self.focus_window(window_id);
        }
        let (rect, started_tiled, origin_tiled_rect, mut origin_monitor, origin_workspace) = rw
            .meta
            .lock()
            .map(|m| {
                (
                    m.last_rect,
                    m.is_tiled || m.tiled != TiledState::None,
                    m.tiled_rect,
                    m.monitor.clone(),
                    m.workspace,
                )
            })
            .unwrap_or((RectI32::default(), false, None, String::new(), self.workspaces.active()));
        if origin_monitor.is_empty() {
            origin_monitor = self
                .output_for_window(&rw)
                .map(|o| o.name())
                .unwrap_or_default();
        }
        let is_tile_cand = self.is_auto_tile_candidate(&rw);
        self.interactive_grab = Some(InteractiveGrab::Move {
            window_id,
            start_pointer: pointer,
            start_rect: rect,
            started_tiled,
            drag_untiled: !started_tiled,
            origin_tiled_rect,
            origin_monitor: origin_monitor.clone(),
            origin_workspace,
        });
        crate::input::begin_interactive_pointer_grab(self, pointer);
        if !started_tiled && is_tile_cand {
            if let Some(out) = self.active_output() {
                let wa = self.output_workarea(&out);
                self.tiling.begin_drag_with_origin(
                    window_id,
                    out.name(),
                    wa,
                    (pointer.x as i32, pointer.y as i32),
                    origin_tiled_rect,
                    origin_monitor,
                );
                self.sync_tiling_overlays();
            }
        }
    }

    pub fn finish_window_move_grab(
        &mut self,
        window_id: u64,
        origin_tiled_rect: Option<RectI32>,
        origin_monitor: String,
        origin_workspace: usize,
    ) {
        let is_tile_cand = self
            .windows
            .iter()
            .find(|w| w.id == window_id)
            .is_some_and(|rw| self.is_auto_tile_candidate(rw));
        if !is_tile_cand {
            let _ = self.tiling.finish_drag();
            self.tiling.clear_preview();
            self.sync_tiling_overlays();
            self.snapshot_dirty = true;
            self.needs_redraw = true;
            return;
        }
        if let Some(drag) = self.tiling.finish_drag() {
            let eff_origin_rect = drag.origin_tiled_rect.or(origin_tiled_rect);
            let eff_origin_mon = if !drag.origin_monitor.is_empty() {
                drag.origin_monitor.clone()
            } else {
                origin_monitor.clone()
            };
            if self.tiling.settings.tiling_window_mode {
                if let Some(target_id) = drag.swap_target_id {
                    if eff_origin_rect.is_some() && drag.monitor_name == eff_origin_mon {
                        if let Some(rw) = self.windows.iter().find(|w| w.id == window_id) {
                            if let Ok(mut m) = rw.meta.lock() {
                                m.monitor = eff_origin_mon.clone();
                                if !m.sticky {
                                    m.workspace = origin_workspace;
                                }
                            }
                        }
                        self.tiling.clear_preview();
                        self.swap_tiled_windows(window_id, target_id, eff_origin_rect);
                        return;
                    }
                }
            }
            if let Some(target_rect) = drag.preview_logical_rect {
                let mon = drag.monitor_name.clone();
                let is_adaptive = drag.mode == DragMoveMode::AdaptiveTiling;
                for (partner_id, partner_rect) in drag.split_updates {
                    self.tile_window_to_rect(
                        partner_id,
                        partner_rect,
                        Some(mon.clone()),
                        false,
                        false,
                        false,
                        None,
                    );
                }
                self.tile_window_to_rect(
                    window_id,
                    target_rect,
                    Some(mon.clone()),
                    !is_adaptive && !drag.ignore_ta && !self.tiling.settings.tiling_window_mode,
                    drag.ignore_ta,
                    false,
                    drag.replace_group_ids,
                );
                if self.tiling.settings.tiling_window_mode {
                    let dest_ws = self.workspace_for_output(&mon);
                    if !eff_origin_mon.is_empty()
                        && (eff_origin_mon != mon || origin_workspace != dest_ws)
                    {
                        self.reclaim_tiling_mode_on_leave(
                            origin_workspace,
                            &eff_origin_mon,
                            eff_origin_rect,
                        );
                    }
                    self.retile_workspace_monitor(dest_ws, &mon);
                }
                self.reconcile_workspaces();
            } else if self.tiling.settings.tiling_window_mode {
                let dest_mon = if !drag.last_pointer_monitor.is_empty() {
                    drag.last_pointer_monitor.clone()
                } else {
                    drag.monitor_name.clone()
                };
                if !eff_origin_mon.is_empty() && dest_mon != eff_origin_mon {
                    let dest_ws = self.workspace_for_output(&dest_mon);
                    if let Some(rw) = self.windows.iter().find(|w| w.id == window_id) {
                        if let Ok(mut m) = rw.meta.lock() {
                            m.monitor = dest_mon;
                            if !m.sticky {
                                m.workspace = dest_ws;
                            }
                            m.tiled_rect = None;
                            m.is_tiled = false;
                            m.tiled = TiledState::None;
                        }
                    }
                    self.reclaim_tiling_mode_on_leave(
                        origin_workspace,
                        &eff_origin_mon,
                        eff_origin_rect,
                    );
                    self.auto_tile_on_window_open(window_id, true);
                    self.reconcile_workspaces();
                } else {
                    if !eff_origin_mon.is_empty() {
                        if let Some(rw) = self.windows.iter().find(|w| w.id == window_id) {
                            if let Ok(mut m) = rw.meta.lock() {
                                m.monitor = eff_origin_mon.clone();
                                if !m.sticky {
                                    m.workspace = origin_workspace;
                                }
                            }
                        }
                    }
                    if let (Some(orig), Some(out)) =
                        (eff_origin_rect, self.output_by_name(&eff_origin_mon))
                    {
                        let wa = self.output_workarea(&out);
                        self.apply_tiling_mode_rect(window_id, orig, &eff_origin_mon, wa, true);
                    } else {
                        self.auto_tile_on_window_open(window_id, true);
                    }
                    if !eff_origin_mon.is_empty() {
                        let group_ids: Vec<u64> = self
                            .tiling_mode_candidates_on(origin_workspace, &eff_origin_mon)
                            .into_iter()
                            .map(|w| w.id)
                            .collect();
                        self.sync_tiling_mode_group(&group_ids);
                    }
                }
            }
        } else if self.tiling.settings.tiling_window_mode {
            let cur_mon = self
                .windows
                .iter()
                .find(|w| w.id == window_id)
                .and_then(|w| w.meta.lock().ok().map(|m| m.monitor.clone()))
                .unwrap_or_default();
            if !origin_monitor.is_empty() && !cur_mon.is_empty() && cur_mon != origin_monitor {
                let dest_ws = self.workspace_for_output(&cur_mon);
                if let Some(rw) = self.windows.iter().find(|w| w.id == window_id) {
                    if let Ok(mut m) = rw.meta.lock() {
                        if !m.sticky {
                            m.workspace = dest_ws;
                        }
                        m.tiled_rect = None;
                        m.is_tiled = false;
                        m.tiled = TiledState::None;
                    }
                }
                self.reclaim_tiling_mode_on_leave(
                    origin_workspace,
                    &origin_monitor,
                    origin_tiled_rect,
                );
                self.auto_tile_on_window_open(window_id, true);
                self.reconcile_workspaces();
            } else {
                if !origin_monitor.is_empty() {
                    if let Some(rw) = self.windows.iter().find(|w| w.id == window_id) {
                        if let Ok(mut m) = rw.meta.lock() {
                            m.monitor = origin_monitor.clone();
                            if !m.sticky {
                                m.workspace = origin_workspace;
                            }
                        }
                    }
                }
                if let (Some(orig), Some(out)) =
                    (origin_tiled_rect, self.output_by_name(&origin_monitor))
                {
                    let wa = self.output_workarea(&out);
                    self.apply_tiling_mode_rect(window_id, orig, &origin_monitor, wa, true);
                }
            }
        }
        self.tiling.clear_preview();
        self.sync_tiling_overlays();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    pub fn start_window_resize_grab(
        &mut self,
        window_id: u64,
        pointer: Point<f64, Logical>,
        left_edge: bool,
        right_edge: bool,
        top_edge: bool,
        bottom_edge: bool,
    ) {
        self.dismiss_tiling_modals();
        let Some(rw) = self.windows.iter().find(|w| w.id == window_id).cloned() else {
            return;
        };
        let already_top_and_focused = self.focused_window_id == Some(window_id)
            && self
                .space_window_for(&rw)
                .is_some_and(|elem| self.space.elements().last() == Some(&elem));
        if !already_top_and_focused {
            self.focus_window(window_id);
        }
        let (rect, is_tiled, tiled_rect, monitor) = rw
            .meta
            .lock()
            .map(|m| (m.last_rect, m.is_tiled, m.tiled_rect, m.monitor.clone()))
            .unwrap_or((RectI32::default(), false, None, String::new()));

        self.interactive_grab = Some(InteractiveGrab::Resize {
            window_id,
            start_pointer: pointer,
            start_rect: rect,
            left_edge,
            right_edge,
            top_edge,
            bottom_edge,
        });
        crate::input::begin_interactive_pointer_grab(self, pointer);

        if is_tiled {
            if let (Some(tr), Some(out)) = (tiled_rect, self.output_by_name(&monitor).or_else(|| self.active_output())) {
                let mon_name = out.name();
                let wa = self.output_workarea(&out);
                let top_group = self.top_tile_group_for_monitor(&mon_name, None);
                let ctrl_held = self
                    .seat
                    .get_keyboard()
                    .map(|k| k.modifier_state().ctrl)
                    .unwrap_or(false);
                self.tiling.resize_session = Some(ResizeGroupSession::start(
                    mon_name,
                    wa,
                    window_id,
                    tr,
                    &top_group,
                    left_edge,
                    right_edge,
                    top_edge,
                    bottom_edge,
                    ctrl_held,
                ));
            }
        } else {
            self.tiling.resize_session = None;
        }
    }

    pub fn finish_window_resize_grab(&mut self) {
        if let Some(session) = self.tiling.resize_session.take() {
            let wa = session.workarea;
            let mut ids = vec![session.window_id];
            for p in &session.partners {
                ids.push(p.window_id);
            }
            for wid in ids {
                if let Some(rw) = self.windows.iter().find(|w| w.id == wid).cloned() {
                    if let Ok(mut meta) = rw.meta.lock() {
                        if let Some(mut tr) = meta.tiled_rect {
                            if tr.y2() > wa.y2() {
                                tr.height = (wa.y2() - tr.y).max(64);
                                meta.tiled_rect = Some(tr);
                            }
                            meta.tile_workarea = Some(wa);
                            meta.tile_ratios = TileRatios::from_rect(tr, wa);
                            meta.tiled = classify_tiled_state(tr, wa);
                        }
                    }
                }
            }
        }
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    pub fn cancel_interactive_grab(&mut self) {
        if let Some(grab) = self.interactive_grab.take() {
            match grab {
                InteractiveGrab::Move { .. } => {
                    let _ = self.tiling.finish_drag();
                    self.tiling.clear_preview();
                    self.sync_tiling_overlays();
                }
                InteractiveGrab::Resize { .. } => {
                    self.tiling.resize_session = None;
                }
            }
            let time = self.start_time.elapsed().as_millis() as u32;
            crate::input::end_interactive_pointer_grab(self, None, time);
            crate::input::sync_pointer_focus_if_target_changed(self);
            self.snapshot_dirty = true;
            self.needs_redraw = true;
        }
    }

    pub fn cancel_interactive_grab_for_window(&mut self, id: u64) {
        let matches_win = match self.interactive_grab {
            Some(InteractiveGrab::Move { window_id, .. })
            | Some(InteractiveGrab::Resize { window_id, .. }) => window_id == id,
            None => false,
        };
        if matches_win {
            self.cancel_interactive_grab();
        }
    }

    /// Detects output workarea changes (e.g. Dock/panel/resize) and refits tiled windows proportionally
    /// (port of `desktop/ringo/ui/patches/tiling-assistant-dock-workarea.patch`).
    pub fn refit_tiled_windows_if_workarea_changed(&mut self) -> bool {
        let mut changed = false;
        for out in &self.outputs {
            let name = out.name();
            let wa = self.output_workarea(out);
            if self.tiling.last_workareas.get(&name).copied() != Some(wa) {
                self.tiling.last_workareas.insert(name, wa);
                changed = true;
            }
        }
        if changed {
            self.refit_tiled_windows_for_workareas(None);
        }
        changed
    }

    pub fn refit_tiled_windows_for_workareas(&mut self, only_window_id: Option<u64>) {
        let mut refits: Vec<(u64, String, RectI32, Option<TileRatios>, RectI32)> = Vec::new();
        for rw in &self.windows {
            if let Some(target_id) = only_window_id {
                if rw.id != target_id {
                    continue;
                }
            }
            let (mon, is_tiled, tiled_rect, old_wa, ratios, minimized) = rw
                .meta
                .lock()
                .map(|m| (m.monitor.clone(), m.is_tiled, m.tiled_rect, m.tile_workarea, m.tile_ratios, m.minimized))
                .unwrap_or((String::new(), false, None, None, None, false));
            let Some(tr) = tiled_rect else {
                continue;
            };
            let Some(out) = self.output_by_name(&mon) else {
                continue;
            };
            let new_wa = self.output_workarea(&out);
            if old_wa == Some(new_wa) {
                continue;
            }
            if minimized {
                if let Ok(mut m) = rw.meta.lock() {
                    m.needs_workarea_refit = true;
                }
                continue;
            }

            let (new_tile, new_ratios) = if !is_tiled {
                (
                    new_wa,
                    Some(TileRatios { x: 0.0, y: 0.0, x2: 1.0, y2: 1.0 }),
                )
            } else {
                let effective_ratios = ratios.or_else(|| old_wa.and_then(|owa| TileRatios::from_rect(tr, owa)));
                if let Some(r) = effective_ratios {
                    (r.to_rect(new_wa), Some(r))
                } else {
                    let mut clamped = tr;
                    if clamped.y < new_wa.y {
                        clamped.y = new_wa.y;
                    }
                    if clamped.y2() > new_wa.y2() {
                        clamped.height = (new_wa.y2() - clamped.y).max(64);
                    }
                    (clamped, TileRatios::from_rect(clamped, new_wa))
                }
            };
            refits.push((rw.id, mon, new_tile, new_ratios, new_wa));
        }

        for (wid, mon, new_tile, new_ratios, new_wa) in refits {
            self.tile_window_to_rect(wid, new_tile, Some(mon), false, false, true, None);
            if let Some(rw) = self.windows.iter().find(|w| w.id == wid) {
                if let Ok(mut m) = rw.meta.lock() {
                    m.tile_workarea = Some(new_wa);
                    m.tile_ratios = new_ratios;
                }
            }
        }
    }

    pub fn current_drag_modifiers(&self) -> DragModifiers {
        let mods = self
            .seat
            .get_keyboard()
            .map(|k| k.modifier_state())
            .unwrap_or_default();
        DragModifiers {
            ctrl: mods.ctrl,
            alt: mods.alt,
            shift: mods.shift,
            super_key: mods.logo,
            rmb: false,
        }
    }

    /// Synchronizes active Tile Assistant overlays into `self.overlays`.
    pub fn sync_tiling_overlays(&mut self) {
        self.overlays.tile_preview_overlay = self.tiling.drag.as_ref().and_then(|d| {
            d.preview_visual_rect.map(|r| TilePreviewOverlay {
                monitor_name: d.monitor_name.clone(),
                rect: r,
                partner_rects: d.partner_visual_rects.clone(),
                label: if d.swap_target_id.is_some() {
                    Some("位置を入れ替え".into())
                } else if d.mode == DragMoveMode::AdaptiveTiling {
                    Some("アダプティブ配置".into())
                } else if d.top_edge_toggled {
                    Some("上半分タイル".into())
                } else {
                    None
                },
            })
        });

        self.overlays.drag_layout_picker = self.tiling.drag.as_ref().and_then(|d| {
            if d.picker_visible {
                Some(DragLayoutPickerOverlay {
                    monitor_name: d.monitor_name.clone(),
                    workarea: d.picker_workarea,
                    expanded: d.picker_expanded,
                    hovered: d.picker_hovered,
                })
            } else {
                None
            }
        });

        self.overlays.snap_layout_modal = self.tiling.snap_layouts_modal.as_ref().map(|m| {
            let logical = m.current_zone_rect();
            let preview_rect = rect_add_gaps(logical, m.workarea, &self.tiling.settings);
            SnapLayoutModalOverlay {
                monitor_name: m.monitor_name.clone(),
                workarea: m.workarea,
                selected_layout: m.selected_layout,
                selected_zone: m.selected_zone,
                preview_rect,
            }
        });

        self.overlays.tiling_popup = self.tiling.popup.as_ref().map(|p| TilingPopupOverlay {
            monitor_name: p.monitor_name.clone(),
            workarea: p.workarea,
            free_rect: p.free_rect,
            target_rect: rect_add_gaps(p.effective_target_rect(), p.workarea, &self.tiling.settings),
            candidates: p.candidates.clone(),
            selected_index: p.selected_index,
            shift_held: p.shift_held,
            alt_held: p.alt_held,
        });

        let fh_mode = self.tiling.settings.focus_hint;
        self.overlays.focus_hint = if fh_mode != 0 {
            let color = ringo_ipc::parse_css_rgb(&self.tiling.settings.focus_hint_color)
                .unwrap_or([111, 131, 150]);
            let show_info = if fh_mode == 3 {
                self.focused_window_id.map(|id| (id, 210u8))
            } else {
                self.tiling.focus_hint_flash.and_then(|(id, started)| {
                    let elapsed = Instant::now().saturating_duration_since(started).as_millis();
                    if elapsed < 360 {
                        let t = 1.0 - (elapsed as f32 / 360.0);
                        Some((id, (220.0 * t).round() as u8))
                    } else {
                        None
                    }
                })
            };
            show_info.and_then(|(wid, alpha)| {
                let rw = self.windows.iter().find(|w| w.id == wid)?;
                let (mon, rect, min, fs, tiled) = rw
                    .meta
                    .lock()
                    .map(|m| (m.monitor.clone(), m.last_rect, m.minimized, m.fullscreen_space.is_some(), m.tiled))
                    .ok()?;
                if min || fs || (tiled == TiledState::Maximized && !self.tiling.settings.maximize_with_gap) {
                    return None;
                }
                Some(FocusHintOverlay {
                    monitor_name: mon,
                    rect,
                    color,
                    outline_size: self.tiling.settings.focus_hint_outline_size,
                    border_radius: self.tiling.settings.focus_hint_outline_border_radius,
                    alpha,
                })
            })
        } else {
            None
        };

        self.overlays.bump();
        self.overlays.clear_cache_if_idle();
        self.animations.set_overlay_target(self.overlays.any_active());
    }

    pub fn toggle_fullscreen_space(&mut self, id: u64) {
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let currently_fs = rw.meta.lock().map(|m| m.fullscreen_space).unwrap_or(None);
        if currently_fs.is_some() {
            let from_ws = self.workspaces.active();
            let from_row = self.workspaces.active_row();
            let mut return_ws = rw
                .meta
                .lock()
                .ok()
                .and_then(|mut m| {
                    m.fullscreen_space = None;
                    m.tiled = TiledState::None;
                    m.return_workspace.take()
                })
                .unwrap_or(0);
            if let Some((_, remap)) = self.workspaces.remove_fullscreen_space_remapped(id) {
                self.apply_workspace_remap(&remap);
                return_ws = remap.map_index(return_ws, 0);
            }
            rw.set_fullscreen(false);
            let target_ws = return_ws.min(self.workspaces.len().saturating_sub(1));
            if let Ok(mut m) = rw.meta.lock() {
                m.workspace = target_ws;
            }
            let vis = self.visible_monitor_count();
            if let Some(desired_vp) = self.workspaces.viewport_for_workspace(target_ws, vis) {
                self.workspaces.switch_to_for_monitors(desired_vp, vis);
            }
            self.sync_windows_to_viewport();
            let to_vp = self.workspaces.active();
            let to_row = self.workspaces.active_row();
            if from_ws != to_vp {
                self.animations
                    .start_workspace_switch_2d(from_ws, from_row, to_vp, to_row);
            }
            if self.tiling.settings.tiling_window_mode {
                self.auto_tile_on_window_open(id, true);
            } else {
                self.apply_tile_state(id, TiledState::None);
            }
        } else {
            let old_ws = rw.workspace();
            let old_vp = self.workspaces.active();
            let old_row = self.workspaces.active_row();
            let was_candidate = self.is_auto_tile_candidate(&rw);
            let old_tiled_rect = rw.meta.lock().ok().and_then(|m| m.tiled_rect);
            let title = rw.title();
            let (fs_idx, remap) = self.workspaces.create_fullscreen_space_remapped(id, &title);
            self.apply_workspace_remap(&remap);
            let old_ws = remap.map_index(old_ws, fs_idx);
            let old_vp = remap.map_index(old_vp, fs_idx);
            let monitor_name = rw.meta.lock().map(|m| m.monitor.clone()).unwrap_or_default();
            let vis = self.visible_monitor_count();
            let slot = self.output_slot_index(&monitor_name).unwrap_or(0);
            let (fs_row, fs_col) = self
                .workspaces
                .coords_of(fs_idx)
                .unwrap_or((self.workspaces.active_row(), 0));
            let desired_vp = self
                .workspaces
                .flat_index_clamped(fs_row, fs_col.saturating_sub(slot));
            self.workspaces.switch_to_for_monitors(desired_vp, vis);
            let new_vp = self.workspaces.active();
            let new_row = self.workspaces.active_row();
            let geo = self
                .output_for_workspace(fs_idx)
                .or_else(|| self.outputs.iter().find(|o| o.name() == monitor_name).cloned())
                .or_else(|| self.outputs.first().cloned())
                .and_then(|o| self.space.output_geometry(&o))
                .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1920, 1080).into()));
            let prev_rect = rw.meta.lock().map(|m| m.last_rect).unwrap_or_default();
            if let Ok(mut m) = rw.meta.lock() {
                if m.saved_floating_rect.is_none() {
                    m.saved_floating_rect = Some(m.last_rect);
                }
                m.return_workspace = Some(old_ws);
                m.fullscreen_space = Some(fs_idx);
                m.workspace = fs_idx;
                m.tiled = TiledState::Fullscreen;
            }
            rw.set_fullscreen(true);
            let fs_rect = RectI32::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
            rw.configure_rect(fs_rect);
            self.place_space_window(&rw, (geo.loc.x, geo.loc.y));
            self.sync_windows_to_viewport();
            if was_candidate && self.tiling.settings.tiling_window_mode {
                let reclaim_mon = self
                    .output_for_workspace(old_ws)
                    .map(|o| o.name())
                    .unwrap_or_else(|| monitor_name.clone());
                if !reclaim_mon.is_empty() {
                    self.reclaim_tiling_mode_on_leave(old_ws, &reclaim_mon, old_tiled_rect);
                }
            }
            self.focus_window_internal(id, false);
            if old_vp != new_vp {
                self.animations
                    .start_workspace_switch_2d(old_vp, old_row, new_vp, new_row);
            }
            if prev_rect.width > 0 && prev_rect.height > 0 {
                self.animations.start_window_on_output(
                    id,
                    WindowAnimKind::Geometry {
                        from: prev_rect,
                        to: fs_rect,
                    },
                    None,
                    monitor_name.clone(),
                );
            }
        }
        self.reconcile_workspaces();
        crate::input::sync_pointer_focus_if_target_changed(self);
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    pub fn minimize_window(&mut self, id: u64) {
        let Some(rw) = self.windows.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        if rw.is_hidden_helper() {
            if let Ok(mut m) = rw.meta.lock() {
                m.minimized = true;
            }
            return;
        }
        let app_id = rw.app_id();
        let (ws, mon, tiled_rect) = rw
            .meta
            .lock()
            .map(|m| (m.workspace, m.monitor.clone(), m.tiled_rect))
            .unwrap_or((self.workspaces.active(), String::new(), None));
        let was_candidate = self.is_auto_tile_candidate(&rw);
        let target = self.dock_rect_for_monitor(&app_id, (!mon.is_empty()).then_some(mon.as_str()));
        if let Ok(mut m) = rw.meta.lock() {
            m.minimized = true;
        }
        self.animations.start_window_on_output(
            id,
            WindowAnimKind::Minimize,
            target,
            mon.clone(),
        );
        if was_candidate && self.tiling.settings.tiling_window_mode {
            self.reclaim_tiling_mode_on_leave(ws, &mon, tiled_rect);
        }
        if self.focused_window_id == Some(id) {
            self.focused_window_id = self.next_focus_candidate(id, None);
            if let Some(next_id) = self.focused_window_id {
                self.focus_window(next_id);
            } else if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
        self.cancel_interactive_grab_for_window(id);
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    pub fn dock_rect_for(&self, app_id: &str) -> Option<RectI32> {
        self.dock_rect_for_monitor(app_id, None)
    }

    pub fn dock_rect_for_monitor(&self, app_id: &str, monitor: Option<&str>) -> Option<RectI32> {
        let key_desktop = format!("{app_id}.desktop");
        let lookup = |rects: &HashMap<String, RectI32>| -> Option<RectI32> {
            rects
                .get(app_id)
                .or_else(|| rects.get(&key_desktop))
                .copied()
                .or_else(|| {
                    rects.iter().find_map(|(k, v)| {
                        if k.eq_ignore_ascii_case(app_id) || k.eq_ignore_ascii_case(&key_desktop) {
                            Some(*v)
                        } else {
                            None
                        }
                    })
                })
        };
        if let Some(mon) = monitor {
            if let Some(rects) = self.dock_icon_rects.get(mon) {
                if let Some(r) = lookup(rects) {
                    return Some(r);
                }
            }
        }
        for rects in self.dock_icon_rects.values() {
            if let Some(r) = lookup(rects) {
                return Some(r);
            }
        }
        None
    }

    pub fn prune_pending_launcher_launches(&mut self) {
        const PENDING_TTL: std::time::Duration = std::time::Duration::from_secs(10);
        const MAX_PENDING: usize = 16;
        self.pending_launcher_launches
            .retain(|p| p.created_at.elapsed() <= PENDING_TTL);
        if self.pending_launcher_launches.len() > MAX_PENDING {
            let drain = self.pending_launcher_launches.len() - MAX_PENDING;
            self.pending_launcher_launches.drain(..drain);
        }
    }

    pub fn record_pending_launcher_launch(
        &mut self,
        desktop_id: String,
        match_hints: Vec<String>,
        activation_token: String,
        origin_rect: RectI32,
        origin_monitor: String,
    ) {
        if origin_rect.is_empty() {
            return;
        }
        self.prune_pending_launcher_launches();
        self.pending_launcher_launches.push(PendingLauncherLaunch {
            desktop_id,
            match_hints,
            activation_token,
            origin_rect,
            origin_monitor,
            created_at: Instant::now(),
        });
    }

    pub fn consume_pending_launch_by_token(&mut self, token: &str) -> Option<LauncherOrigin> {
        self.prune_pending_launcher_launches();
        let pos = self
            .pending_launcher_launches
            .iter()
            .rposition(|p| p.activation_token == token)?;
        let entry = self.pending_launcher_launches.remove(pos);
        Some(LauncherOrigin {
            desktop_id: entry.desktop_id,
            monitor: entry.origin_monitor,
            rect: entry.origin_rect,
        })
    }

    fn strip_desktop_suffix_once(raw: &str) -> &str {
        let trimmed = raw.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() > 8 && bytes[bytes.len() - 8..].eq_ignore_ascii_case(b".desktop") {
            &trimmed[..trimmed.len() - 8]
        } else {
            trimmed
        }
    }

    fn xdg_application_dirs() -> Vec<std::path::PathBuf> {
        let mut dirs = Vec::new();
        if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            dirs.push(std::path::PathBuf::from(data_home).join("applications"));
        } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            dirs.push(
                std::path::PathBuf::from(home)
                    .join(".local/share")
                    .join("applications"),
            );
        }
        let data_dirs = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
        for entry in data_dirs.split(':').filter(|s| !s.is_empty()) {
            dirs.push(std::path::PathBuf::from(entry).join("applications"));
        }
        dirs
    }

    fn desktop_entry_exists_in_dirs(
        desktop_file: &str,
        app_dirs: &[std::path::PathBuf],
    ) -> bool {
        if desktop_file.is_empty()
            || desktop_file == "."
            || desktop_file == ".."
            || desktop_file.contains('/')
            || desktop_file.contains('\\')
        {
            return false;
        }
        app_dirs.iter().any(|dir| dir.join(desktop_file).is_file())
    }

    fn resolve_gtk_launch_desktop_id_in_dirs(
        desktop_id: &str,
        app_dirs: &[std::path::PathBuf],
    ) -> String {
        let trimmed = desktop_id.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if trimmed.len() > 8 && trimmed.ends_with(".desktop") {
            if Self::desktop_entry_exists_in_dirs(trimmed, app_dirs) {
                return trimmed.to_string();
            }
            let with_ext = format!("{trimmed}.desktop");
            if Self::desktop_entry_exists_in_dirs(&with_ext, app_dirs) {
                return with_ext;
            }
            trimmed.to_string()
        } else {
            format!("{trimmed}.desktop")
        }
    }

    fn resolve_gtk_launch_desktop_id(desktop_id: &str) -> String {
        Self::resolve_gtk_launch_desktop_id_in_dirs(desktop_id, &Self::xdg_application_dirs())
    }

    fn shell_single_quote(arg: &str) -> String {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }

    fn strip_nix_wrapper_token(raw: &str) -> &str {
        let base = Self::strip_desktop_suffix_once(raw);
        if let Some(inner) = base.strip_prefix('.') {
            inner.strip_suffix("-wrapped").unwrap_or(base)
        } else {
            base.strip_suffix("-wrapped").unwrap_or(base)
        }
    }

    fn normalize_match_token(raw: &str) -> String {
        Self::strip_nix_wrapper_token(raw)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    }

    pub fn window_matches_hints(w: &RingoWindow, desktop_id: &str, hints: &[String]) -> bool {
        if Self::window_matches_app_id(w, desktop_id) {
            return true;
        }
        let gtk_id = w
            .meta
            .lock()
            .ok()
            .and_then(|m| m.gtk_menu.application_id.clone());
        let app_id = w.app_id();
        let wm_inst = w.wm_class_instance();
        let win_tokens: Vec<&str> = [
            app_id.as_str(),
            wm_inst.as_str(),
            gtk_id.as_deref().unwrap_or(""),
        ]
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect();

        for hint in hints {
            let hint_trimmed = hint.trim();
            let hs = Self::strip_nix_wrapper_token(hint);
            if hs.is_empty() {
                continue;
            }
            let hn = Self::normalize_match_token(hs);
            for wt in &win_tokens {
                let wt_trimmed = wt.trim();
                if wt_trimmed.eq_ignore_ascii_case(hint_trimmed)
                    || wt_trimmed.eq_ignore_ascii_case(hs)
                {
                    return true;
                }
                let ws = Self::strip_nix_wrapper_token(wt);
                if ws.eq_ignore_ascii_case(hs) {
                    return true;
                }
                if hn.len() >= 4 {
                    let wn = Self::normalize_match_token(ws);
                    if wn == hn {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn consume_pending_launch_for_window(
        &mut self,
        win: &RingoWindow,
        is_transient: bool,
    ) -> Option<LauncherOrigin> {
        let app_id = win.app_id();
        if is_transient
            || win.is_hidden_helper()
            || is_spotlight_window(&app_id)
            || is_desktop_icons_window(&app_id)
            || is_shell_ui_window(&app_id)
        {
            return None;
        }
        self.prune_pending_launcher_launches();
        if self.pending_launcher_launches.is_empty() {
            return None;
        }

        // Tier 2: explicit identity / match_hints match (newest first).
        if let Some(pos) = self
            .pending_launcher_launches
            .iter()
            .rposition(|p| Self::window_matches_hints(win, &p.desktop_id, &p.match_hints))
        {
            let entry = self.pending_launcher_launches.remove(pos);
            return Some(LauncherOrigin {
                desktop_id: entry.desktop_id,
                monitor: entry.origin_monitor,
                rect: entry.origin_rect,
            });
        }

        // Tier 3: newest top-level window mapping on the same monitor within 3.0s of launch.
        const FALLBACK_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);
        let win_mon = win
            .meta
            .lock()
            .map(|m| m.monitor.clone())
            .unwrap_or_default();
        if let Some(pos) = self.pending_launcher_launches.iter().rposition(|p| {
            p.created_at.elapsed() <= FALLBACK_WINDOW
                && (p.origin_monitor.is_empty()
                    || win_mon.is_empty()
                    || p.origin_monitor == win_mon)
        }) {
            let entry = self.pending_launcher_launches.remove(pos);
            return Some(LauncherOrigin {
                desktop_id: entry.desktop_id,
                monitor: entry.origin_monitor,
                rect: entry.origin_rect,
            });
        }
        None
    }

    pub fn rect_belongs_to_output(&self, output_name: &str, rect: RectI32) -> bool {
        if rect.is_empty() {
            return false;
        }
        let Some(out) = self.output_by_name(output_name) else {
            return true;
        };
        let Some(out_geo) = self.space.output_geometry(&out) else {
            return true;
        };
        let out_rect = RectI32::new(out_geo.loc.x, out_geo.loc.y, out_geo.size.w, out_geo.size.h);
        let (cx, cy) = rect.center();
        out_rect.contains(cx, cy) || out_rect.overlap(rect)
    }

    pub fn launcher_rect_for_monitor(&self, desktop_id: &str, monitor: &str) -> Option<RectI32> {
        let rects = self.launcher_icon_rects.get(monitor)?;
        let trimmed = desktop_id.trim();
        let stem = Self::strip_desktop_suffix_once(trimmed);
        let with_desktop = format!("{trimmed}.desktop");
        rects
            .get(trimmed)
            .or_else(|| rects.get(stem))
            .or_else(|| rects.get(&with_desktop))
            .copied()
            .or_else(|| {
                rects.iter().find_map(|(k, v)| {
                    let kt = k.trim();
                    let ks = Self::strip_desktop_suffix_once(kt);
                    if kt.eq_ignore_ascii_case(trimmed)
                        || kt.eq_ignore_ascii_case(stem)
                        || ks.eq_ignore_ascii_case(trimmed)
                        || ks.eq_ignore_ascii_case(stem)
                    {
                        Some(*v)
                    } else {
                        None
                    }
                })
            })
    }

    pub fn resolve_launcher_close_target(
        &self,
        origin: &LauncherOrigin,
        win_monitor: &str,
    ) -> Option<RectI32> {
        let target_mon = if win_monitor.is_empty() {
            origin.monitor.as_str()
        } else {
            win_monitor
        };
        let candidate = if let Some(live) = self.launcher_rect_for_monitor(&origin.desktop_id, target_mon) {
            Some(live)
        } else if self
            .launcher_icon_rects
            .get(target_mon)
            .is_some_and(|m| !m.is_empty())
            && (origin.monitor.is_empty() || origin.monitor == target_mon)
        {
            Some(origin.rect)
        } else {
            None
        }?;
        self.rect_belongs_to_output(target_mon, candidate)
            .then_some(candidate)
    }

    fn is_wine_tray_quit_app_id(app_id: &str) -> bool {
        app_id.eq_ignore_ascii_case("line.exe")
            || app_id.eq_ignore_ascii_case("linelauncher.exe")
    }

    fn cmdline_matches_wine_line(cmdline_bytes: &[u8]) -> bool {
        let cmdline = String::from_utf8_lossy(cmdline_bytes).to_ascii_lowercase();
        cmdline.contains("line.exe") || cmdline.contains("linelauncher.exe")
    }

    fn schedule_wine_line_quit(pid: u32) {
        let _ = std::thread::Builder::new()
            .name("ringo-line-quit".to_string())
            .spawn(move || {
                let cmdline_path = format!("/proc/{pid}/cmdline");
                // Give LINE.exe time to process WM_CLOSE and flush LINE.ini before escalating.
                std::thread::sleep(std::time::Duration::from_millis(400));
                let Ok(bytes) = std::fs::read(&cmdline_path) else {
                    return;
                };
                if !RingoState::cmdline_matches_wine_line(&bytes) {
                    return;
                }
                tracing::info!("QuitApp sending SIGTERM to tray-resident LINE pid={pid}");
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
                for _ in 0..15 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    let Ok(b) = std::fs::read(&cmdline_path) else {
                        return;
                    };
                    if !RingoState::cmdline_matches_wine_line(&b) {
                        return;
                    }
                }
                tracing::warn!("QuitApp escalating SIGKILL for stubborn LINE pid={pid}");
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            });
    }

    fn window_matches_app_id(w: &RingoWindow, target: &str) -> bool {
        let target_trimmed = target.trim();
        let target_stem = Self::strip_desktop_suffix_once(target_trimmed);
        let matches_tok = |tok: &str| {
            let t = tok.trim();
            !t.is_empty()
                && (t.eq_ignore_ascii_case(target_trimmed)
                    || t.eq_ignore_ascii_case(target_stem)
                    || format!("{t}.desktop").eq_ignore_ascii_case(target_trimmed))
        };
        if matches_tok(&w.app_id()) || matches_tok(&w.wm_class_instance()) {
            return true;
        }
        if let Some(gtk_id) = w
            .meta
            .lock()
            .ok()
            .and_then(|m| m.gtk_menu.application_id.clone())
        {
            if matches_tok(&gtk_id) {
                return true;
            }
        }
        false
    }

    pub fn apply_workspace_remap(&mut self, remap: &crate::wm::WorkspaceRemap) {
        let fallback = self.workspaces.active();
        self.apply_workspace_remap_with_fallback(remap, fallback);
    }

    pub fn apply_workspace_remap_with_fallback(
        &mut self,
        remap: &crate::wm::WorkspaceRemap,
        fallback: usize,
    ) {
        if remap.is_identity() {
            return;
        }
        for w in &self.windows {
            if let Ok(mut m) = w.meta.lock() {
                m.workspace = remap.map_index(m.workspace, fallback);
                if let Some(fs) = m.fullscreen_space.as_mut() {
                    *fs = remap.map_index(*fs, fallback);
                }
                if let Some(rw) = m.return_workspace.as_mut() {
                    *rw = remap.map_index(*rw, fallback);
                }
            }
        }
        self.animations.remap_workspaces(remap);
        if let Some(drag) = self.overlays.overview_drag.as_mut() {
            drag.source_workspace = remap.map_index(drag.source_workspace, fallback);
            if let Some(crate::render::overlay::OverviewDropTarget::Workspace { workspace, .. }) =
                &mut drag.hovered_target
            {
                if let Some(mapped) = remap.map_opt(*workspace) {
                    *workspace = mapped;
                } else {
                    drag.hovered_target = None;
                }
            }
        }
        if let Some(InteractiveGrab::Move { origin_workspace, .. }) = self.interactive_grab.as_mut() {
            *origin_workspace = remap.map_index(*origin_workspace, fallback);
        }
    }

    pub fn reconcile_workspaces(&mut self) {
        let win_ws = self.visible_window_workspaces();
        let remap = self
            .workspaces
            .reconcile_for_monitors_remapped(&win_ws, self.visible_monitor_count());
        self.apply_workspace_remap(&remap);
        self.sync_windows_to_viewport();
    }

    pub fn set_overview_mode(&mut self, mode: ringo_ipc::OverviewMode) {
        self.tiling.popup = None;
        self.tiling.snap_layouts_modal = None;
        if mode != ringo_ipc::OverviewMode::Closed {
            crate::input::deactivate_active_pointer_constraint(self);
            self.overlays.app_grid_active = false;
        }
        if self.overlays.set_overview_mode(mode) || mode == ringo_ipc::OverviewMode::Closed {
            self.cursor_status = CursorImageStatus::default_named();
        }
        if mode == ringo_ipc::OverviewMode::Closed {
            self.overlays.clear_cache_if_idle();
        }
        self.sync_tiling_overlays();
        self.animations.set_overview_state(mode);
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    pub fn handle_super_tap_at(&mut self, _now: Instant) {
        let next = if self.overlays.overview_active {
            ringo_ipc::OverviewMode::Closed
        } else {
            ringo_ipc::OverviewMode::AllWorkspaces
        };
        self.set_overview_mode(next);
    }

    fn finish_workspace_switch(
        &mut self,
        from: usize,
        from_row: usize,
        reconcile_row_leave: bool,
    ) {
        let to_row_initial = self.workspaces.active_row();
        if reconcile_row_leave && from_row != to_row_initial {
            self.reconcile_workspaces();
        }
        self.sync_windows_to_viewport();
        let to = self.workspaces.active();
        let to_row = self.workspaces.active_row();
        if self.overlays.overview_active {
            self.animations.clear_workspace_transition();
        } else {
            self.animations
                .start_workspace_switch_2d(from, from_row, to, to_row);
        }
        self.update_focus_after_viewport_change();
        if self.overlays.overview_active {
            self.overlays.bump();
        }
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    /// Re-centers newly launched regular Wayland windows inside the monitor workarea once their
    /// real first-buffer dimensions are known (avoiding off-center placement from the 800x600 fallback).
    pub fn center_window_on_first_commit(&mut self, win: &RingoWindow) {
        let app_id = win.app_id();
        if win.is_hidden_helper()
            || is_spotlight_window(&app_id)
            || is_desktop_icons_window(&app_id)
            || win.is_fullscreen()
        {
            return;
        }
        let is_tiled = win
            .meta
            .lock()
            .map(|m| m.tiled != TiledState::None)
            .unwrap_or(false);
        if is_tiled {
            return;
        }
        let Some(output) = self.output_for_window(win) else {
            return;
        };
        let wa = self.output_workarea(&output);
        let (w, h) = win.current_size();
        let (target_w, target_h, needs_clamp) = if wa.width > 0 && wa.height > 0 && (w > wa.width || h > wa.height) {
            (w.min(wa.width), h.min(wa.height), true)
        } else {
            (w, h, false)
        };
        let x = wa.x + ((wa.width - target_w) / 2).max(0);
        let y = wa.y + ((wa.height - target_h) / 2).max(0);
        let ssd_h = win.ssd_height();
        if let Ok(mut m) = win.meta.lock() {
            m.last_rect = RectI32::new(x, y, target_w, target_h);
            m.applied_ssd_h = ssd_h;
        }
        if needs_clamp {
            win.configure_rect_force(RectI32::new(x, y, target_w, target_h));
        }
        self.place_space_window(win, (x, y));
        self.needs_redraw = true;
    }

    pub fn reposition_spotlight_if_needed(&mut self, surface: &WlSurface) {
        let Some(rw) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
            .cloned()
        else {
            return;
        };
        if !is_spotlight_window(&rw.app_id()) {
            return;
        }
        // Keep Spotlight anchored to the monitor it first mapped on (OPERATIONS.md §2)
        // so moving the pointer to another monitor mid-typing never jumps the window.
        let Some(output) = self.output_for_window(&rw) else {
            return;
        };
        let wa = self.output_workarea(&output);
        let (w, h) = rw.current_size();
        let (x, y) = apply_spotlight_rule(wa, w, h);
        let ssd_h = rw.ssd_height();
        if let Ok(mut m) = rw.meta.lock() {
            m.last_rect = RectI32::new(x, y, w, h);
            m.applied_ssd_h = ssd_h;
        }
        self.place_space_window(&rw, (x, y));
        self.needs_redraw = true;
    }

    fn quit_matched_windows(
        &self,
        matching: &[RingoWindow],
        launcher_origin: Option<LauncherOrigin>,
    ) {
        let self_pid = std::process::id();
        let mut closed_pids: HashSet<u32> = HashSet::new();
        let mut line_pids: Vec<u32> = Vec::new();
        for w in matching {
            if let Some(ref origin) = launcher_origin {
                if let Ok(mut meta) = w.meta.lock() {
                    meta.launcher_origin = Some(origin.clone());
                }
            }
            if let Some(p) = self.resolve_window_pid(w) {
                if p > 1 && p != self_pid {
                    closed_pids.insert(p);
                }
            }
            w.send_close();
            if Self::is_wine_tray_quit_app_id(&w.app_id()) {
                if let Some(p) = self.resolve_window_pid(w) {
                    if p > 1 && p != self_pid && !line_pids.contains(&p) {
                        line_pids.push(p);
                    }
                }
            }
        }
        if !closed_pids.is_empty() {
            for hw in &self.windows {
                if hw.is_hidden_helper()
                    && self
                        .resolve_window_pid(hw)
                        .is_some_and(|p| closed_pids.contains(&p))
                {
                    hw.send_close();
                }
            }
        }
        for pid in line_pids {
            Self::schedule_wine_line_quit(pid);
        }
    }

    pub fn apply_ipc_command(&mut self, cmd: CompositorCommand) {
        match cmd {
            CompositorCommand::FocusWindow(id) => self.focus_window(id),
            CompositorCommand::MinimizeWindow(id) => self.minimize_window(id),
            CompositorCommand::UnminimizeWindow(id) => self.focus_window(id),
            CompositorCommand::CloseWindow(id) => {
                if let Some(w) = self.windows.iter().find(|w| w.id == id) {
                    w.send_close();
                }
            }
            CompositorCommand::ForceKillWindow(id) => self.force_kill_window(id),
            CompositorCommand::QuitApp(app_id) => {
                let matching: Vec<RingoWindow> = self
                    .windows
                    .iter()
                    .filter(|w| !w.is_hidden_helper() && Self::window_matches_app_id(w, &app_id))
                    .cloned()
                    .collect();
                self.quit_matched_windows(&matching, None);
            }
            CompositorCommand::QuitAppFromLauncher {
                desktop_id,
                match_hints,
                origin_rect,
                origin_monitor,
            } => {
                let matching: Vec<RingoWindow> = self
                    .windows
                    .iter()
                    .filter(|w| {
                        !w.is_hidden_helper()
                            && Self::window_matches_hints(w, &desktop_id, &match_hints)
                    })
                    .cloned()
                    .collect();
                let launcher_origin = (!origin_rect.is_empty()).then_some(LauncherOrigin {
                    desktop_id,
                    monitor: origin_monitor,
                    rect: origin_rect,
                });
                self.quit_matched_windows(&matching, launcher_origin);
            }
            CompositorCommand::LaunchApp {
                desktop_id,
                discrete_gpu,
                origin_rect,
                origin_monitor,
                match_hints,
            } => {
                let launch_id = Self::resolve_gtk_launch_desktop_id(&desktop_id);
                if !launch_id.is_empty() {
                    let activation_token = self
                        .xdg_activation_state
                        .create_external_token(None)
                        .0
                        .as_str()
                        .to_string();
                    if let Some(rect) = origin_rect {
                        self.record_pending_launcher_launch(
                            launch_id.clone(),
                            match_hints,
                            activation_token.clone(),
                            rect,
                            origin_monitor.unwrap_or_default(),
                        );
                    }
                    let mut env: Vec<(&str, &str)> = vec![
                        ("WAYLAND_DISPLAY", self.socket_name.as_str()),
                        ("XDG_ACTIVATION_TOKEN", activation_token.as_str()),
                    ];
                    if discrete_gpu {
                        env.push(("DRI_PRIME", "1"));
                    }
                    let cmd = format!("gtk-launch {}", Self::shell_single_quote(&launch_id));
                    crate::session::spawn_detached_scoped(&launch_id, &cmd, &env);
                }
            }
            CompositorCommand::SwitchWorkspace(idx) => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                if self
                    .workspaces
                    .switch_to_for_monitors(idx, self.visible_monitor_count())
                {
                    self.finish_workspace_switch(from, from_row, true);
                }
            }
            CompositorCommand::StepWorkspace(delta) => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                let has_vis = self.has_visible_normal_window();
                let (changed, remap) = self.workspaces.step_for_monitors_remapped(
                    delta,
                    self.visible_monitor_count(),
                    has_vis,
                );
                if !remap.is_identity() {
                    self.apply_workspace_remap(&remap);
                }
                if changed {
                    let from = remap.map_index(from, self.workspaces.active());
                    self.finish_workspace_switch(from, from_row, false);
                }
            }
            CompositorCommand::CreateWorkspace => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                let (idx, remap) = self
                    .workspaces
                    .create_desktop_space_in_row(self.workspaces.active_row());
                self.apply_workspace_remap(&remap);
                let from = remap.map_index(from, idx);
                let vis = self.visible_monitor_count();
                if let Some(target_vp) = self.workspaces.viewport_for_workspace(idx, vis) {
                    self.workspaces.switch_to_for_monitors(target_vp, vis);
                }
                self.finish_workspace_switch(from, from_row, false);
            }
            CompositorCommand::SwitchWorkspaceRow(row) => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                if self
                    .workspaces
                    .switch_to_row(row, self.visible_monitor_count())
                {
                    self.finish_workspace_switch(from, from_row, true);
                }
            }
            CompositorCommand::StepWorkspaceRow(delta) => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                if self.workspaces.step_row(delta, self.visible_monitor_count()) {
                    self.finish_workspace_switch(from, from_row, true);
                }
            }
            CompositorCommand::CreateWorkspaceRow => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                let vis = self.visible_monitor_count();
                let (_, first_flat, remap) = self.workspaces.create_row_below(vis);
                self.apply_workspace_remap(&remap);
                self.workspaces.switch_to_for_monitors(first_flat, vis);
                self.finish_workspace_switch(from, from_row, true);
            }
            CompositorCommand::CreateWorkspaceInRow(row) => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                let (idx, remap) = self.workspaces.create_desktop_space_in_row(row);
                self.apply_workspace_remap(&remap);
                let from = remap.map_index(from, idx);
                let vis = self.visible_monitor_count();
                if let Some(target_vp) = self.workspaces.viewport_for_workspace(idx, vis) {
                    self.workspaces.switch_to_for_monitors(target_vp, vis);
                }
                self.finish_workspace_switch(from, from_row, false);
            }
            CompositorCommand::RemoveWorkspace(flat_idx) => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                let evacuated_ids: Vec<u64> = self
                    .windows
                    .iter()
                    .filter(|w| w.workspace() == flat_idx)
                    .map(|w| w.id)
                    .collect();
                let vis = self.visible_monitor_count();
                if let Some((target_new_flat, remap)) =
                    self.workspaces.remove_workspace(flat_idx, vis)
                {
                    self.apply_workspace_remap_with_fallback(&remap, target_new_flat);
                    if self.tiling.settings.tiling_window_mode && !evacuated_ids.is_empty() {
                        for w in &self.windows {
                            if evacuated_ids.contains(&w.id) && self.is_auto_tile_candidate(w) {
                                if let Ok(mut m) = w.meta.lock() {
                                    m.tiled_rect = None;
                                    m.is_tiled = false;
                                    m.tiled = TiledState::None;
                                }
                                self.tiling.clear_window(w.id);
                            }
                        }
                    }
                    self.sync_windows_to_viewport();
                    if self.tiling.settings.tiling_window_mode && !evacuated_ids.is_empty() {
                        let mut mons: Vec<String> = self
                            .windows
                            .iter()
                            .filter(|w| w.workspace() == target_new_flat)
                            .filter_map(|w| w.meta.lock().ok().map(|m| m.monitor.clone()))
                            .filter(|m| !m.is_empty())
                            .collect();
                        mons.sort();
                        mons.dedup();
                        if mons.is_empty() {
                            if let Some(out) = self.output_for_workspace(target_new_flat) {
                                mons.push(out.name());
                            } else if let Some(out) = self.active_output() {
                                mons.push(out.name());
                            }
                        }
                        for mon in mons {
                            self.retile_workspace_monitor(target_new_flat, &mon);
                        }
                    }
                    let to = self.workspaces.active();
                    let to_row = self.workspaces.active_row();
                    if self.overlays.overview_active {
                        self.animations.clear_workspace_transition();
                    } else if let Some(mapped_from) = remap.map_opt(from) {
                        self.animations
                            .start_workspace_switch_2d(mapped_from, from_row, to, to_row);
                    }
                    self.update_focus_after_viewport_change();
                    if self.overlays.overview_active {
                        self.overlays.bump();
                    }
                    self.snapshot_dirty = true;
                    self.needs_redraw = true;
                }
            }
            CompositorCommand::RemoveWorkspaceRow(row) => {
                let from = self.workspaces.active();
                let from_row = self.workspaces.active_row();
                let win_ws: Vec<usize> = self.windows.iter().map(|w| w.workspace()).collect();
                if let Some(remap) = self.workspaces.remove_empty_row(row, &win_ws) {
                    self.apply_workspace_remap(&remap);
                    self.sync_windows_to_viewport();
                    let to = self.workspaces.active();
                    let to_row = self.workspaces.active_row();
                    if self.overlays.overview_active {
                        self.animations.clear_workspace_transition();
                    } else if let Some(mapped_from) = remap.map_opt(from) {
                        self.animations
                            .start_workspace_switch_2d(mapped_from, from_row, to, to_row);
                    }
                    self.update_focus_after_viewport_change();
                    if self.overlays.overview_active {
                        self.overlays.bump();
                    }
                    self.snapshot_dirty = true;
                    self.needs_redraw = true;
                }
            }
            CompositorCommand::MoveWindowToWorkspace { window_id, workspace } => {
                let move_info = self.windows.iter().find(|w| w.id == window_id).and_then(|w| {
                    if workspace < self.workspaces.len() {
                        let (old_ws, mut old_mon, tiled_rect) = w
                            .meta
                            .lock()
                            .ok()
                            .map(|m| (m.workspace, m.monitor.clone(), m.tiled_rect))?;
                        if old_mon.is_empty() {
                            old_mon = self
                                .output_for_window(w)
                                .map(|o| o.name())
                                .unwrap_or_default();
                        }
                        let was_cand = self.is_auto_tile_candidate(w);
                        if old_ws != workspace {
                            if let Ok(mut m) = w.meta.lock() {
                                m.workspace = workspace;
                                if was_cand && self.tiling.settings.tiling_window_mode {
                                    m.tiled_rect = None;
                                    m.is_tiled = false;
                                    m.tiled = TiledState::None;
                                }
                            }
                        }
                        Some((old_ws, old_mon, tiled_rect, was_cand))
                    } else {
                        None
                    }
                });
                if let Some((old_ws, old_mon, tiled_rect, was_cand)) = move_info {
                    self.tiling.clear_window(window_id);
                    self.sync_windows_to_viewport();
                    if was_cand && old_ws != workspace && self.tiling.settings.tiling_window_mode {
                        if !old_mon.is_empty() {
                            self.reclaim_tiling_mode_on_leave(old_ws, &old_mon, tiled_rect);
                        }
                        self.auto_tile_on_window_open(window_id, true);
                    }
                    self.reconcile_workspaces();
                    if old_ws != workspace {
                        self.update_focus_after_viewport_change();
                    }
                    if self.overlays.overview_active {
                        self.overlays.bump();
                    }
                    self.snapshot_dirty = true;
                    self.needs_redraw = true;
                }
            }
            CompositorCommand::ToggleOverview => {
                let next_mode = if self.overlays.overview_active {
                    ringo_ipc::OverviewMode::Closed
                } else {
                    ringo_ipc::OverviewMode::AllWorkspaces
                };
                self.set_overview_mode(next_mode);
            }
            CompositorCommand::SetOverviewMode(mode) => {
                self.set_overview_mode(mode);
            }
            CompositorCommand::ToggleAppGrid => {
                self.set_overview_mode(ringo_ipc::OverviewMode::Closed);
                crate::session::spawn_detached_scoped(
                    "nix-spotlight",
                    "nix-spotlight --all-apps",
                    &[("WAYLAND_DISPLAY", self.socket_name.as_str())],
                );
            }
            CompositorCommand::TileWindow { window_id, state } => {
                self.apply_tile_state(window_id, state);
            }
            CompositorCommand::OpenSnapLayouts => {
                if let Some(id) = self.focused_window_id {
                    self.open_snap_layouts_modal(id);
                }
            }
            CompositorCommand::SetTilingWindowMode(enabled) => {
                self.settings.tiling.tiling_window_mode = enabled;
                self.tiling.settings.tiling_window_mode = enabled;
                if enabled {
                    self.tiling.popup = None;
                    self.retile_all_active_outputs();
                }
                self.sync_tiling_overlays();
                self.snapshot_dirty = true;
                self.needs_redraw = true;
            }
            CompositorCommand::SetDockIconRects { monitor, rects } => {
                self.dock_icon_rects.insert(monitor, rects);
            }
            CompositorCommand::SetLauncherIconRects { monitor, rects } => {
                if rects.is_empty() {
                    self.launcher_icon_rects.remove(&monitor);
                } else {
                    self.launcher_icon_rects.insert(monitor, rects);
                }
            }
            CompositorCommand::LockScreen => {
                crate::input::deactivate_active_pointer_constraint(self);
                self.animations
                    .set_overview_state(ringo_ipc::OverviewMode::Closed);
                if self.overlays.clear_overview_drag() {
                    self.cursor_status = CursorImageStatus::default_named();
                }
                self.cancel_mouse_gesture();
                self.overlays.begin_lock();
                self.cancel_interactive_grab();
                self.notify_screen_lock_changed(true);
                self.snapshot_dirty = true;
                self.needs_redraw = true;
            }
            CompositorCommand::PowerAction(action) => match action {
                PowerAction::Lock => {
                    crate::input::deactivate_active_pointer_constraint(self);
                    self.animations
                        .set_overview_state(ringo_ipc::OverviewMode::Closed);
                    if self.overlays.clear_overview_drag() {
                        self.cursor_status = CursorImageStatus::default_named();
                    }
                    self.cancel_mouse_gesture();
                    self.overlays.begin_lock();
                    self.cancel_interactive_grab();
                    self.notify_screen_lock_changed(true);
                    self.snapshot_dirty = true;
                    self.needs_redraw = true;
                }
                PowerAction::Sleep => {
                    self.last_sleep_or_resume_at = Some(Instant::now());
                    spawn_detached("systemctl suspend", &[]);
                }
                PowerAction::Restart => spawn_detached("systemctl reboot", &[]),
                PowerAction::PowerOff => spawn_detached("systemctl poweroff", &[]),
                PowerAction::Logout => {
                    self.should_quit = true;
                    self.loop_signal.stop();
                }
            },
            CompositorCommand::UpdateGlassConfig(cfg) => {
                let appearance = cfg.appearance;
                self.glass_config = cfg;
                self.overlays.bump();
                self.snapshot_dirty = true;
                self.needs_redraw = true;

                self.settings_reload_gen = self.settings_reload_gen.wrapping_add(1);
                let gen = self.settings_reload_gen;
                let tx = self.settings_reload_tx();
                let wp_cap = self.wallpaper.target_max_size();
                let prev_wp_uri = self.wallpaper.last_uri().to_string();
                let _ = std::thread::Builder::new()
                    .name("ringo-settings-reload".to_string())
                    .spawn(move || {
                        let new_settings = read_ringo_settings();
                        let target_uri = match appearance {
                            AppearanceMode::Dark if !new_settings.wallpaper_uri_dark.is_empty() => {
                                new_settings.wallpaper_uri_dark.as_str()
                            }
                            _ => new_settings.wallpaper_uri_light.as_str(),
                        };
                        let predecoded_wp = if !target_uri.is_empty() && target_uri.trim() != prev_wp_uri {
                            crate::render::wallpaper::decode_wallpaper_uri(target_uri, wp_cap)
                        } else {
                            None
                        };
                        let _ = tx.send((gen, appearance, new_settings, predecoded_wp));
                    });
            }
            CompositorCommand::TriggerScreenshot { mode } => match mode {
                ScreenshotMode::CircleToSearch => {
                    self.emit_event(CompositorEvent::CircleToSearchTrigger);
                }
                other => {
                    if self.pending_screenshots.len() < 4 {
                        self.pending_screenshots.push(PendingScreenshot { mode: other, path: None });
                        self.needs_redraw = true;
                    } else {
                        tracing::warn!("dropping screenshot request: pending queue capped at 4");
                    }
                }
            },
            CompositorCommand::SetKeyboardFocusExclusive { .. } => {}
            CompositorCommand::RequestSnapshot => {
                self.snapshot_dirty = true;
            }
            CompositorCommand::NotificationActionInvoked { id, action_key } => {
                if let Some(tx) = &self.dbus_signal_tx {
                    let _ = tx.send(crate::dbus::DbusSignal::NotificationActionInvoked {
                        id,
                        action_key,
                    });
                }
            }
            CompositorCommand::NotificationClosedByUser { id, reason } => {
                if let Some(tx) = &self.dbus_signal_tx {
                    let _ = tx.send(crate::dbus::DbusSignal::NotificationClosed { id, reason });
                }
            }
            CompositorCommand::PolkitResponse { cookie, cancelled, .. } => {
                tracing::debug!("polkit response received for cookie={cookie} cancelled={cancelled}");
            }
            CompositorCommand::EndSessionResponse { action, confirmed } => {
                if confirmed {
                    match action {
                        ringo_ipc::EndSessionAction::Logout => {
                            self.should_quit = true;
                            self.loop_signal.stop();
                        }
                        ringo_ipc::EndSessionAction::Reboot => spawn_detached("systemctl reboot", &[]),
                        ringo_ipc::EndSessionAction::Shutdown => spawn_detached("systemctl poweroff", &[]),
                        ringo_ipc::EndSessionAction::Hibernate => {
                            self.last_sleep_or_resume_at = Some(Instant::now());
                            spawn_detached("systemctl hibernate", &[]);
                        }
                    }
                }
            }
        }
    }

    pub fn apply_dbus_event(&mut self, ev: DbusToCompEvent) {
        match ev {
            DbusToCompEvent::NotificationAdded(n) => {
                self.emit_event(CompositorEvent::NotificationAdded(n));
            }
            DbusToCompEvent::NotificationClosed(id) => {
                self.emit_event(CompositorEvent::NotificationClosed(id));
            }
            DbusToCompEvent::Osd(osd) => self.emit_event(CompositorEvent::Osd(osd)),
            DbusToCompEvent::LockScreen | DbusToCompEvent::SetScreenLockActive(true) => {
                crate::input::deactivate_active_pointer_constraint(self);
                self.animations
                    .set_overview_state(ringo_ipc::OverviewMode::Closed);
                self.cancel_mouse_gesture();
                self.overlays.begin_lock();
                self.cancel_interactive_grab();
                self.notify_screen_lock_changed(true);
                self.snapshot_dirty = true;
                self.needs_redraw = true;
            }
            DbusToCompEvent::SetScreenLockActive(false) => {
                if let Some(locker) = self.active_session_locker.take() {
                    let _ = locker;
                }
                self.overlays.locked = false;
                self.overlays.clear_cache_if_idle();
                self.notify_screen_lock_changed(false);
                self.snapshot_dirty = true;
                self.needs_redraw = true;
            }
            DbusToCompEvent::FocusApp(app_id) => {
                if let Some(id) = self
                    .windows
                    .iter()
                    .find(|w| Self::window_matches_app_id(w, &app_id))
                    .map(|w| w.id)
                {
                    self.focus_window(id);
                }
            }
            DbusToCompEvent::ActivateWindow(id) => self.focus_window(id),
            DbusToCompEvent::ToggleOverview => self.apply_ipc_command(CompositorCommand::ToggleOverview),
            DbusToCompEvent::ToggleAppGrid => self.apply_ipc_command(CompositorCommand::ToggleAppGrid),
            DbusToCompEvent::ShowForceQuit => self.emit_event(CompositorEvent::ShowForceQuit),
            DbusToCompEvent::PolkitPrompt(req) => self.emit_event(CompositorEvent::PolkitPrompt(req)),
            DbusToCompEvent::PolkitDismissed(cookie) => {
                self.emit_event(CompositorEvent::PolkitDismissed(cookie));
            }
            DbusToCompEvent::EndSessionPrompt(req) => {
                self.emit_event(CompositorEvent::EndSessionPrompt(req));
            }
            DbusToCompEvent::EndSessionDismissed => {
                self.emit_event(CompositorEvent::EndSessionDismissed);
            }
            DbusToCompEvent::PrepareForSleep(_starting) => {
                self.last_sleep_or_resume_at = Some(Instant::now());
            }
            DbusToCompEvent::ScreenshotRequest { path, mode } => {
                if self.pending_screenshots.len() < 4 {
                    self.pending_screenshots.push(PendingScreenshot {
                        mode,
                        path: Some(path),
                    });
                    self.needs_redraw = true;
                } else {
                    tracing::warn!("dropping D-Bus screenshot request: pending queue capped at 4");
                }
            }
            DbusToCompEvent::SetBrightness { output, value } => {
                self.set_brightness(output.as_deref(), value);
            }
            DbusToCompEvent::ResetBrightness => {
                self.reset_brightness();
            }
            DbusToCompEvent::ApplyMonitorsConfig { req, reply } => {
                let res = self.apply_monitors_config(req);
                if let Ok(mut slot) = reply.lock() {
                    if let Some(tx) = slot.take() {
                        let _ = tx.send(res);
                    }
                }
            }
        }
    }

    pub fn brightness_for_output(&self, output_name: &str) -> f64 {
        effective_brightness(self.global_brightness, &self.output_brightness, output_name)
    }

    pub fn set_brightness(&mut self, output: Option<&str>, value: f64) {
        let clamped = clamp_brightness(value);
        match output {
            Some(name) if !name.trim().is_empty() => {
                self.output_brightness.insert(name.to_string(), clamped);
            }
            _ => {
                self.global_brightness = clamped;
                self.output_brightness.clear();
            }
        }
        self.pending_brightness_save_at = Some(Instant::now() + Duration::from_millis(250));
        if let Some(tx) = &self.dbus_signal_tx {
            let _ = tx.send(crate::dbus::DbusSignal::UpdateBrightness {
                global: self.global_brightness,
                outputs: self.output_brightness.clone(),
            });
            let _ = tx.send(crate::dbus::DbusSignal::BrightnessChanged {
                output: output.unwrap_or("").to_string(),
                value: clamped,
            });
        }
        self.needs_redraw = true;
    }

    pub fn reset_brightness(&mut self) {
        self.global_brightness = 1.0;
        self.output_brightness.clear();
        self.pending_brightness_save_at = Some(Instant::now() + Duration::from_millis(250));
        if let Some(tx) = &self.dbus_signal_tx {
            let _ = tx.send(crate::dbus::DbusSignal::UpdateBrightness {
                global: 1.0,
                outputs: HashMap::new(),
            });
            let _ = tx.send(crate::dbus::DbusSignal::BrightnessChanged {
                output: String::new(),
                value: 1.0,
            });
        }
        self.needs_redraw = true;
    }

    pub fn apply_snap_target(&mut self, window_id: u64, target: EdgeSnapTarget) {
        self.apply_tile_state(window_id, target.to_tiled_state());
    }

    /// Runs a periodic compositor housekeeping tick (animations, PAM completion, dead windows).
    pub fn tick(&mut self) {
        let now = Instant::now();
        if self
            .pending_brightness_save_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.flush_pending_brightness_save();
        }
        if self.overlays.poll_pam() {
            self.active_session_locker = None;
            self.last_lock_clock_minute = None;
            self.notify_screen_lock_changed(false);
            self.snapshot_dirty = true;
            self.needs_redraw = true;
        }
        // Keep the lock screen clock fresh only across minute boundaries instead of spinning at 60-144 FPS.
        if self.overlays.locked {
            let minute = chrono::Utc::now().timestamp().div_euclid(60);
            if self.last_lock_clock_minute != Some(minute) {
                self.last_lock_clock_minute = Some(minute);
                self.needs_redraw = true;
            }
        } else if self.last_lock_clock_minute.is_some() {
            self.last_lock_clock_minute = None;
        }
        let was_animating = self.animations.is_animating();
        let finished = self.animations.tick(now);
        if was_animating || !finished.is_empty() || self.animations.is_animating() {
            match self.animations.dirty_outputs() {
                crate::render::animations::AnimDirtyOutputs::None => {
                    if !finished.is_empty() {
                        self.needs_redraw = true;
                    }
                }
                crate::render::animations::AnimDirtyOutputs::Specific(outs) => {
                    for name in outs {
                        self.mark_output_dirty(&name);
                    }
                }
                crate::render::animations::AnimDirtyOutputs::All => {
                    self.needs_redraw = true;
                }
            }
        }
        // Tick Tile Assistant timers (600ms top-edge hold, 150ms monitor-switch grace, focus hint).
        self.flush_pending_global_removals(now);
        if let Some(drag_mon) = self.tiling.drag.as_ref().map(|d| (d.window_id, d.monitor_name.clone(), d.last_pointer)) {
            if let Some(out) = self.output_by_name(&drag_mon.1).or_else(|| self.active_output()) {
                let mon_geo = self.output_geometry_rect(&out);
                let wa = self.output_workarea(&out);
                let top_group = self.top_tile_group_for_monitor(&out.name(), Some(drag_mon.0));
                let (changed, grace_expired) = self.tiling.tick_drag_timers(now, mon_geo, wa, &top_group);
                if grace_expired {
                    if let Some(ao) = self.active_output() {
                        let ao_geo = self.output_geometry_rect(&ao);
                        let ao_wa = self.output_workarea(&ao);
                        let ao_group = self.top_tile_group_for_monitor(&ao.name(), Some(drag_mon.0));
                        let wrect = self
                            .windows
                            .iter()
                            .find(|w| w.id == drag_mon.0)
                            .and_then(|w| w.meta.lock().ok().map(|m| m.last_rect))
                            .unwrap_or_default();
                        let mods = self.current_drag_modifiers();
                        self.tiling.update_drag(
                            drag_mon.2.0,
                            drag_mon.2.1,
                            &ao.name(),
                            ao_geo,
                            ao_wa,
                            wrect,
                            &ao_group,
                            mods,
                            now,
                        );
                    }
                }
                if changed {
                    self.sync_tiling_overlays();
                    self.needs_redraw = true;
                }
            }
        }
        if let Some((_, started)) = self.tiling.focus_hint_flash {
            if self.tiling.settings.focus_hint == 1 || self.tiling.settings.focus_hint == 2 {
                let elapsed_ms = now.saturating_duration_since(started).as_millis();
                if elapsed_ms >= 360 {
                    self.tiling.focus_hint_flash = None;
                    if let Some(fh) = self.overlays.focus_hint.take() {
                        self.mark_output_dirty(&fh.monitor_name);
                    }
                    self.overlays.bump();
                    self.overlays.clear_cache_if_idle();
                } else {
                    let t = 1.0 - (elapsed_ms as f32 / 360.0);
                    let next_alpha = (220.0 * t).round() as u8;
                    if let Some(fh) = self.overlays.focus_hint.as_mut() {
                        if fh.alpha != next_alpha {
                            fh.alpha = next_alpha;
                            let mon = fh.monitor_name.clone();
                            self.mark_output_dirty(&mon);
                        }
                    } else {
                        self.sync_tiling_overlays();
                        if let Some(fh) = self.overlays.focus_hint.as_ref() {
                            let mon = fh.monitor_name.clone();
                            self.mark_output_dirty(&mon);
                        }
                    }
                }
            }
        }
        if self.workarea_dirty {
            self.workarea_dirty = false;
            self.refit_tiled_windows_if_workarea_changed();
        }
        self.space.refresh();
        self.popups.cleanup();
        self.remove_dead_windows();
        self.flush_snapshot_if_dirty();
    }
}

#[derive(Default)]
struct RingoOccludedThrottleState(std::sync::Mutex<Option<std::time::Duration>>);

fn surface_owned_by_output(
    primary: Option<&Output>,
    fallback: Option<&Output>,
    out: &Output,
    ignore_primary: bool,
) -> bool {
    ignore_primary || primary.or(fallback) == Some(out)
}

fn take_surface_tree_frame_callbacks(
    surface: &WlSurface,
    out: &Output,
    fallback_out: Option<&Output>,
    out_callbacks: &mut Vec<WlCallback>,
    ignore_primary_check: bool,
) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |s, states, &()| {
            let primary = surface_primary_scanout_output(s, states);
            let owned_here = surface_owned_by_output(
                primary.as_ref(),
                fallback_out,
                out,
                ignore_primary_check,
            );
            if owned_here {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                out_callbacks.extend(attrs.current().frame_callbacks.drain(..));
            }
        },
        |_, _, &()| true,
    );
}

fn send_throttled_surface_tree(
    surface: &WlSurface,
    elapsed: std::time::Duration,
    throttle: std::time::Duration,
) {
    let time_ms = elapsed.as_millis() as u32;
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |s, states, &()| {
            // Never steal frame callbacks from surfaces owned by an active scanout output.
            if surface_primary_scanout_output(s, states).is_some() {
                return;
            }
            states
                .data_map
                .insert_if_missing_threadsafe(RingoOccludedThrottleState::default);
            let st = states
                .data_map
                .get::<RingoOccludedThrottleState>()
                .expect("RingoOccludedThrottleState inserted");
            let should_send = {
                let mut guard = st.0.lock().unwrap_or_else(|e| e.into_inner());
                let due = guard
                    .map(|last| elapsed.saturating_sub(last) >= throttle)
                    .unwrap_or(true);
                if due {
                    *guard = Some(elapsed);
                }
                due
            };
            if should_send {
                let drained: Vec<WlCallback> = {
                    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                    attrs.current().frame_callbacks.drain(..).collect()
                };
                for cb in drained {
                    cb.done(time_ms);
                }
            }
        },
        |_, _, &()| true,
    );
}

#[cfg(test)]
mod brightness_tests {
    use super::*;

    #[test]
    fn clamp_brightness_enforces_range_and_non_finite() {
        assert_eq!(clamp_brightness(1.5), 1.0);
        assert_eq!(clamp_brightness(0.0), MIN_BRIGHTNESS);
        assert_eq!(clamp_brightness(-0.2), MIN_BRIGHTNESS);
        assert_eq!(clamp_brightness(0.65), 0.65);
        assert_eq!(clamp_brightness(f64::NAN), 1.0);
        assert_eq!(clamp_brightness(f64::INFINITY), 1.0);
    }

    #[test]
    fn effective_brightness_prefers_output_override() {
        let mut outputs = HashMap::new();
        outputs.insert("DP-2".to_string(), 0.5);
        assert!((effective_brightness(0.8, &outputs, "DP-2") - 0.5).abs() < 1e-6);
        assert!((effective_brightness(0.8, &outputs, "HDMI-A-1") - 0.8).abs() < 1e-6);
    }

    #[test]
    fn brightness_state_json_round_trip_and_sanitization() {
        let mut outputs = HashMap::new();
        outputs.insert("DP-2".to_string(), 0.72);
        outputs.insert("HDMI-A-1".to_string(), 0.01);
        outputs.insert("   ".to_string(), 0.4);
        let raw = serde_json::to_string(&BrightnessStateFile {
            global: 1.4,
            outputs,
        })
        .unwrap();
        let parsed = parse_brightness_state(&raw);
        assert!((parsed.global - 1.0).abs() < 1e-6);
        assert!((parsed.outputs["DP-2"] - 0.72).abs() < 1e-6);
        assert!((parsed.outputs["HDMI-A-1"] - MIN_BRIGHTNESS).abs() < 1e-6);
        assert!(!parsed.outputs.contains_key("   "));

        let fallback = parse_brightness_state("{invalid");
        assert!((fallback.global - 1.0).abs() < 1e-6);
        assert!(fallback.outputs.is_empty());
    }

    #[test]
    fn wine_tray_quit_helpers_match_only_line_processes() {
        assert!(RingoState::is_wine_tray_quit_app_id("line.exe"));
        assert!(RingoState::is_wine_tray_quit_app_id("LINE.EXE"));
        assert!(RingoState::is_wine_tray_quit_app_id("linelauncher.exe"));
        assert!(!RingoState::is_wine_tray_quit_app_id("firefox"));
        assert!(!RingoState::is_wine_tray_quit_app_id("explorer.exe"));
        assert!(!RingoState::is_wine_tray_quit_app_id(""));

        assert!(RingoState::cmdline_matches_wine_line(
            b"C:\\users\\takeshi\\AppData\\Local\\LINE\\bin\\current\\LINE.exe\0run\0-t\0123\0"
        ));
        assert!(RingoState::cmdline_matches_wine_line(
            b"wine\0LineLauncher.exe\0"
        ));
        assert!(!RingoState::cmdline_matches_wine_line(
            b"/usr/bin/firefox\0--new-window\0"
        ));
        assert!(!RingoState::cmdline_matches_wine_line(b""));
    }

    #[test]
    fn apply_monitors_config_supports_four_monitors_and_persists_xml() {
        use crate::dbus::{ApplyLogicalMonitorRequest, ApplyMonitorsRequest};
        use smithay::output::{Mode as WlMode, PhysicalProperties, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-mon-test".into(),
            None,
        );
        state.is_nested_or_headless = true;

        let mode_fhd = WlMode {
            size: (1920, 1080).into(),
            refresh: 144_000,
        };
        let mode_qhd = WlMode {
            size: (2560, 1440).into(),
            refresh: 60_000,
        };
        for (idx, name) in ["DP-1", "DP-2", "HDMI-A-1", "HDMI-A-2"].iter().enumerate() {
            let out = Output::new(
                (*name).to_string(),
                PhysicalProperties {
                    size: (600, 340).into(),
                    subpixel: Subpixel::HorizontalRgb,
                    make: "RGO".to_string(),
                    model: format!("MON-{}", idx + 1),
                },
            );
            out.add_mode(mode_fhd);
            out.add_mode(mode_qhd);
            out.change_current_state(Some(mode_fhd), None, None, Some(((idx as i32) * 1920, 0).into()));
            out.set_preferred(mode_fhd);
            state.set_output_serial(name, format!("SN00{}", idx + 1));
            state.add_output(out, ((idx as i32) * 1920, 0).into(), idx == 0);
        }

        // Reject overlapping configs.
        let overlap_req = ApplyMonitorsRequest {
            serial: 1,
            method: 2,
            logical_monitors: vec![
                ApplyLogicalMonitorRequest {
                    x: 0,
                    y: 0,
                    scale: 1.0,
                    transform: 0,
                    primary: true,
                    monitors: vec![("DP-1".into(), "1920x1080@144.000".into())],
                },
                ApplyLogicalMonitorRequest {
                    x: 1000,
                    y: 0,
                    scale: 1.0,
                    transform: 0,
                    primary: false,
                    monitors: vec![("DP-2".into(), "1920x1080@144.000".into())],
                },
            ],
        };
        assert!(state.apply_monitors_config(overlap_req).is_err());

        // Apply 2x2 grid with negative base offset, 90deg rotation on DP-2, 1.25 scale on HDMI-A-2.
        let dir = std::env::temp_dir().join(format!("ringo-state-mon-test-{}", std::process::id()));
        let xml_path = dir.join("monitors.xml");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("RINGO_MONITORS_XML_PATH", &xml_path);

        let quad_req = ApplyMonitorsRequest {
            serial: 1,
            method: 2,
            logical_monitors: vec![
                ApplyLogicalMonitorRequest {
                    x: -100,
                    y: -50,
                    scale: 1.0,
                    transform: 0,
                    primary: false,
                    monitors: vec![("DP-1".into(), "1920x1080@144.000".into())],
                },
                ApplyLogicalMonitorRequest {
                    x: 1820,
                    y: -50,
                    scale: 1.0,
                    transform: 1, // 90 deg -> 1080x1920
                    primary: true,
                    monitors: vec![("DP-2".into(), "1920x1080@144.000".into())],
                },
                ApplyLogicalMonitorRequest {
                    x: -100,
                    y: 1030,
                    scale: 1.0,
                    transform: 0,
                    primary: false,
                    monitors: vec![("HDMI-1".into(), "1920x1080@144.000".into())],
                },
                ApplyLogicalMonitorRequest {
                    x: 1820,
                    y: 1870,
                    scale: 1.25, // 2560x1440 / 1.25 = 2048x1152
                    transform: 0,
                    primary: false,
                    monitors: vec![("HDMI-A-2".into(), "2560x1440@60.000".into())],
                },
            ],
        };
        state.apply_monitors_config(quad_req).expect("4-monitor config should succeed");
        std::env::remove_var("RINGO_MONITORS_XML_PATH");

        assert_eq!(state.primary_output_name.as_deref(), Some("DP-2"));
        let g1 = state.space.output_geometry(&state.output_by_name("DP-1").unwrap()).unwrap();
        let g2 = state.space.output_geometry(&state.output_by_name("DP-2").unwrap()).unwrap();
        let g3 = state.space.output_geometry(&state.output_by_name("HDMI-A-1").unwrap()).unwrap();
        let g4 = state.space.output_geometry(&state.output_by_name("HDMI-A-2").unwrap()).unwrap();
        assert_eq!((g1.loc.x, g1.loc.y, g1.size.w, g1.size.h), (0, 0, 1920, 1080));
        assert_eq!((g2.loc.x, g2.loc.y, g2.size.w, g2.size.h), (1920, 0, 1080, 1920));
        assert_eq!((g3.loc.x, g3.loc.y, g3.size.w, g3.size.h), (0, 1080, 1920, 1080));
        assert_eq!((g4.loc.x, g4.loc.y, g4.size.w, g4.size.h), (1920, 1920, 2048, 1152));

        let saved_raw = std::fs::read_to_string(&xml_path).unwrap();
        let saved = ringo_ipc::parse_monitors_xml(&saved_raw).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].logical_monitors.len(), 4);
        assert!(saved[0].logical_monitors[1].primary);
        assert_eq!(saved[0].logical_monitors[1].transform, ringo_ipc::MonitorTransform::Rotate90);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launcher_launch_correlation_and_close_target_resolution() {
        use smithay::output::{Mode as WlMode, PhysicalProperties, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-launcher-test".into(),
            None,
        );
        state.is_nested_or_headless = true;

        let mode = WlMode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        };
        for (idx, name) in ["DP-1", "DP-2"].iter().enumerate() {
            let out = Output::new(
                (*name).to_string(),
                PhysicalProperties {
                    size: (600, 340).into(),
                    subpixel: Subpixel::HorizontalRgb,
                    make: "RGO".to_string(),
                    model: format!("M-{idx}"),
                },
            );
            out.add_mode(mode);
            out.change_current_state(Some(mode), None, None, Some(((idx as i32) * 1920, 0).into()));
            out.set_preferred(mode);
            state.add_output(out, ((idx as i32) * 1920, 0).into(), idx == 1);
        }

        let r_dp2 = RectI32::new(2040, 180, 54, 54);
        let r_dp2_moved = RectI32::new(2200, 240, 54, 54);

        // Tier 1: exact token match.
        state.record_pending_launcher_launch(
            "org.ringo.FilesRs.desktop".into(),
            vec!["files-rs".into()],
            "tok-123".into(),
            r_dp2,
            "DP-2".into(),
        );
        let tok_hit = state.consume_pending_launch_by_token("tok-123").unwrap();
        assert_eq!(tok_hit.rect, r_dp2);
        assert!(state.consume_pending_launch_by_token("tok-123").is_none());

        // TTL pruning evicts entries older than 10s.
        state.pending_launcher_launches.push(PendingLauncherLaunch {
            desktop_id: "old.desktop".into(),
            match_hints: Vec::new(),
            activation_token: "tok-old".into(),
            origin_rect: r_dp2,
            origin_monitor: "DP-2".into(),
            created_at: Instant::now() - std::time::Duration::from_secs(12),
        });
        state.prune_pending_launcher_launches();
        assert!(state.pending_launcher_launches.is_empty());

        // Close target resolution: live icon rect overrides initial launch rect, fallback keeps origin
        // when launcher still has icons on that monitor, and clears when launcher is removed or on another monitor.
        let origin = LauncherOrigin {
            desktop_id: "org.ringo.FilesRs.desktop".into(),
            monitor: "DP-2".into(),
            rect: r_dp2,
        };
        assert_eq!(state.resolve_launcher_close_target(&origin, "DP-2"), None);

        state.apply_ipc_command(CompositorCommand::SetLauncherIconRects {
            monitor: "DP-2".into(),
            rects: HashMap::from([("org.ringo.FilesRs.desktop".into(), r_dp2_moved)]),
        });
        assert_eq!(
            state.resolve_launcher_close_target(&origin, "DP-2"),
            Some(r_dp2_moved)
        );
        // Moved window to DP-1 (no launcher there) -> None.
        assert_eq!(state.resolve_launcher_close_target(&origin, "DP-1"), None);

        // Launcher switched page (app not in live map, other app is) -> fallback to origin.rect on DP-2.
        state.apply_ipc_command(CompositorCommand::SetLauncherIconRects {
            monitor: "DP-2".into(),
            rects: HashMap::from([("other.desktop".into(), RectI32::new(2100, 180, 54, 54))]),
        });
        assert_eq!(
            state.resolve_launcher_close_target(&origin, "DP-2"),
            Some(r_dp2)
        );

        // Launcher removed -> empty map removes monitor -> None.
        state.apply_ipc_command(CompositorCommand::SetLauncherIconRects {
            monitor: "DP-2".into(),
            rects: HashMap::new(),
        });
        assert_eq!(state.resolve_launcher_close_target(&origin, "DP-2"), None);
    }

    #[test]
    fn output_disconnect_removes_global_queues_removal_and_flushes_expired_globals() {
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
            "ringo-hotplug-state-test".into(),
            None,
        );

        let make_out = |name: &str, x: i32| {
            let out = Output::new(
                name.into(),
                PhysicalProperties {
                    size: (600, 340).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Ringo".into(),
                    model: name.into(),
                },
            );
            let mode = Mode {
                size: (1920, 1080).into(),
                refresh: 60_000,
            };
            out.change_current_state(Some(mode), None, None, Some((x, 0).into()));
            out.set_preferred(mode);
            out
        };

        state.add_output(make_out("HDMI-A-1", 0), (0, 0).into(), false);
        state.add_output(make_out("DP-2", 1920), (1920, 0).into(), true);
        assert!(state.output_globals.contains_key("HDMI-A-1"));
        assert!(state.output_globals.contains_key("DP-2"));
        assert!(state.pending_global_removals.is_empty());

        state.remove_output_by_name("DP-2");
        assert!(!state.output_globals.contains_key("DP-2"));
        assert!(state.output_globals.contains_key("HDMI-A-1"));
        assert_eq!(state.pending_global_removals.len(), 1);
        assert_eq!(
            state.removed_output_workareas.get("DP-2").map(|r| r.x),
            Some(1920)
        );
        assert_eq!(
            state.primary_output_name.as_deref(),
            Some("HDMI-A-1")
        );

        // Before the 5s grace window expires, pending removals stay queued.
        state.flush_pending_global_removals(Instant::now());
        assert_eq!(state.pending_global_removals.len(), 1);

        // Past the grace window, expired globals are removed permanently.
        state.flush_pending_global_removals(Instant::now() + std::time::Duration::from_secs(6));
        assert!(state.pending_global_removals.is_empty());
    }

    #[test]
    fn select_dmabuf_feedback_restricts_scanout_to_fullscreen_toplevels() {
        let scanout = "scanout";
        let default = "default";

        // Layer surfaces never get scanout tranche feedback even when fullscreen flag is passed.
        assert_eq!(
            select_dmabuf_feedback_for_surface(true, false, Some(&scanout), Some(&default)),
            Some(&default)
        );
        assert_eq!(
            select_dmabuf_feedback_for_surface(true, true, Some(&scanout), Some(&default)),
            Some(&default)
        );
        // Normal (non-fullscreen) windows get default feedback.
        assert_eq!(
            select_dmabuf_feedback_for_surface(false, false, Some(&scanout), Some(&default)),
            Some(&default)
        );
        // Fullscreen application windows get scanout feedback (or fallback to default if unavailable).
        assert_eq!(
            select_dmabuf_feedback_for_surface(false, true, Some(&scanout), Some(&default)),
            Some(&scanout)
        );
        assert_eq!(
            select_dmabuf_feedback_for_surface(false, true, None, Some(&default)),
            Some(&default)
        );
        assert_eq!(
            select_dmabuf_feedback_for_surface::<&str>(false, false, Some(&scanout), None),
            None
        );
    }

    #[test]
    fn surface_owned_by_output_uses_fallback_for_active_rounded_or_occluded_windows() {
        use smithay::output::{Output, PhysicalProperties, Subpixel};

        let make_out = |name: &str| {
            Output::new(
                name.into(),
                PhysicalProperties {
                    size: (600, 340).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Ringo".into(),
                    model: name.into(),
                },
            )
        };
        let dp2 = make_out("DP-2");
        let hdmi = make_out("HDMI-A-1");

        // Rounded TextureShaderElement window or occluded root surface:
        // primary == None, fallback == Some(DP-2) -> true on DP-2, false on HDMI-A-1.
        assert!(surface_owned_by_output(None, Some(&dp2), &dp2, false));
        assert!(!surface_owned_by_output(None, Some(&dp2), &hdmi, false));

        // Primary scanout on HDMI-A-1 must not be stolen by fallback for DP-2.
        assert!(!surface_owned_by_output(Some(&hdmi), Some(&dp2), &dp2, false));
        assert!(surface_owned_by_output(Some(&hdmi), Some(&dp2), &hdmi, false));

        // Minimized / hidden-workspace windows (fallback == None) delegate to throttled fallback.
        assert!(!surface_owned_by_output(None, None, &dp2, false));
        assert!(surface_owned_by_output(None, None, &dp2, true));
    }

    #[test]
    fn rect_covers_output_matches_within_two_pixels() {
        let out_geo = Rectangle::new((2560, 0).into(), (2560, 1440).into());
        assert!(rect_covers_output(RectI32::new(2560, 0, 2560, 1440), out_geo));
        assert!(rect_covers_output(RectI32::new(2561, 1, 2558, 1439), out_geo));
        // Normal maximized window leaving room for panel/workarea must not match.
        assert!(!rect_covers_output(RectI32::new(2560, 32, 2560, 1408), out_geo));
        assert!(!rect_covers_output(RectI32::new(0, 0, 2560, 1440), out_geo));
    }

    #[test]
    fn resolve_gtk_launch_desktop_id_handles_double_desktop_suffix() {
        let base = std::env::temp_dir().join(format!(
            "ringo-comp-launch-id-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("ai.opencode.desktop.desktop"), "[Desktop Entry]\n").unwrap();
        std::fs::write(base.join("org.ringo.Terminal.desktop"), "[Desktop Entry]\n").unwrap();

        let dirs = vec![base.clone()];
        assert_eq!(
            RingoState::resolve_gtk_launch_desktop_id_in_dirs("ai.opencode.desktop.desktop", &dirs),
            "ai.opencode.desktop.desktop"
        );
        assert_eq!(
            RingoState::resolve_gtk_launch_desktop_id_in_dirs("ai.opencode.desktop", &dirs),
            "ai.opencode.desktop.desktop"
        );
        assert_eq!(
            RingoState::resolve_gtk_launch_desktop_id_in_dirs("org.ringo.Terminal.desktop", &dirs),
            "org.ringo.Terminal.desktop"
        );
        assert_eq!(
            RingoState::resolve_gtk_launch_desktop_id_in_dirs("org.ringo.Terminal", &dirs),
            "org.ringo.Terminal.desktop"
        );
        assert_eq!(
            RingoState::resolve_gtk_launch_desktop_id_in_dirs("subdir-app.desktop", &dirs),
            "subdir-app.desktop"
        );
        assert_eq!(
            RingoState::resolve_gtk_launch_desktop_id_in_dirs("   ", &dirs),
            ""
        );
        assert_eq!(
            RingoState::shell_single_quote("ai.opencode.desktop.desktop"),
            "'ai.opencode.desktop.desktop'"
        );
        assert_eq!(
            RingoState::shell_single_quote("it's.desktop"),
            "'it'\\''s.desktop'"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn strip_desktop_suffix_once_removes_at_most_one_suffix() {
        assert_eq!(
            RingoState::strip_desktop_suffix_once("ai.opencode.desktop.desktop"),
            "ai.opencode.desktop"
        );
        assert_eq!(
            RingoState::strip_desktop_suffix_once("ai.opencode.desktop"),
            "ai.opencode"
        );
        assert_eq!(
            RingoState::strip_desktop_suffix_once("org.ringo.Terminal.desktop"),
            "org.ringo.Terminal"
        );
        assert_eq!(
            RingoState::strip_desktop_suffix_once(".desktop"),
            ".desktop"
        );
    }
}
