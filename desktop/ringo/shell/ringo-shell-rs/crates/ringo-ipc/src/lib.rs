//! Shared IPC protocol, `monitors.xml` parser, settings reader, solar math, and memory stats
//! for `ringo-shell` (`ringo-comp`) and `ringo-shell-ui` (`ringo-ui`).

pub mod memory;
pub mod monitors_xml;
pub mod motion;
pub mod perf;
pub mod protocol;
pub mod settings;
pub mod sun;

pub use memory::{read_self_memory, MemoryStats, ProcessMemory};
pub use perf::{
    compute_pressure_score, compute_rounded_opaque_cross, AdaptiveInterval, BoundedLruCache,
    FramePacingController, OcclusionAccumulator, PressureGovernor, PressureLevel,
};
pub use monitors_xml::{
    match_monitors_config, monitors_xml_path, normalize_connector_name, parse_monitors_xml,
    save_monitors_xml, serialize_monitors_xml, upsert_monitors_config, ConnectedMonitorInfo,
    LogicalMonitorConfig, MonitorConfig, MonitorModeSpec, MonitorSpec, MonitorTransform,
};
pub use protocol::{
    read_capped_line, write_json_line, AppearanceMode, CompositorCommand, CompositorEvent,
    EndSessionAction, EndSessionRequest, GlassConfig, MonitorSnapshot, NotificationItem, OsdEvent,
    OsdKind, OverviewMode, PolkitRequest, PowerAction, RectI32, ScreenshotMode, TiledState,
    WindowSnapshot, WorkspaceSnapshot, IPC_MAX_LINE_BYTES,
};
pub use settings::{
    appearance_key, is_dynamic_accent_active, is_manual_active, is_multicolor_active,
    native_accent_hex, normalize_accent, parse_css_rgb, read_power_button_action,
    read_ringo_settings, refresh_accent_from_state_dir, resolve_accent_from_state,
    wallpaper_file_mtime_key, LiquidGlassSettings, MatugenSurfaceTokens, MouseSettings,
    PowerButtonAction, RingoSettingsSnapshot, TilingSettings, TouchpadSettings, VALID_ACCENTS,
};
pub use sun::{is_light_now, local_minutes_to_unix, sun_times, SunTimes, TOKYO_LAT, TOKYO_LON};

use std::path::PathBuf;

/// Returns `$XDG_RUNTIME_DIR/ringo-shell-ipc.sock`, falling back to `/tmp/ringo-shell-ipc-<uid>.sock`.
pub fn default_ipc_socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("ringo-shell-ipc.sock");
        }
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/ringo-shell-ipc-{uid}.sock"))
}
