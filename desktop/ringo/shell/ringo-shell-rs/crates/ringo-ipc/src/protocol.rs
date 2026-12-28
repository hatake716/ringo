//! Typed newline-delimited JSON IPC messages between `ringo-comp` and `ringo-ui`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};

use crate::memory::MemoryStats;

/// Hard maximum size for a single IPC message line (1 MiB) to prevent unbounded memory growth.
pub const IPC_MAX_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RectI32 {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl RectI32 {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x
            && py >= self.y
            && px < self.x.saturating_add(self.width)
            && py < self.y.saturating_add(self.height)
    }

    pub fn contains_inclusive(&self, px: i32, py: i32) -> bool {
        !self.is_empty()
            && px >= self.x
            && py >= self.y
            && px <= self.x2()
            && py <= self.y2()
    }

    pub const fn x2(&self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub const fn y2(&self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub const fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub const fn area(&self) -> i64 {
        if self.width <= 0 || self.height <= 0 {
            0
        } else {
            self.width as i64 * self.height as i64
        }
    }

    pub const fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    pub const fn horiz_overlap(&self, other: RectI32) -> bool {
        self.x < other.x2() && other.x < self.x2()
    }

    pub const fn vert_overlap(&self, other: RectI32) -> bool {
        self.y < other.y2() && other.y < self.y2()
    }

    pub const fn overlap(&self, other: RectI32) -> bool {
        !self.is_empty() && !other.is_empty() && self.horiz_overlap(other) && self.vert_overlap(other)
    }

    pub const fn contains_rect(&self, other: RectI32) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && other.x >= self.x
            && other.y >= self.y
            && other.x2() <= self.x2()
            && other.y2() <= self.y2()
    }

    pub fn intersect(&self, other: RectI32) -> Option<RectI32> {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.x2().min(other.x2());
        let y2 = self.y2().min(other.y2());
        if x2 > x1 && y2 > y1 {
            Some(RectI32::new(x1, y1, x2 - x1, y2 - y1))
        } else {
            None
        }
    }

    pub fn union(&self, other: RectI32) -> RectI32 {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return *self;
        }
        let x1 = self.x.min(other.x);
        let y1 = self.y.min(other.y);
        let x2 = self.x2().max(other.x2());
        let y2 = self.y2().max(other.y2());
        RectI32::new(x1, y1, x2 - x1, y2 - y1)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearanceMode {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TiledState {
    #[default]
    None,
    LeftHalf,
    RightHalf,
    TopHalf,
    BottomHalf,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Maximized,
    Fullscreen,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Sleep,
    Restart,
    PowerOff,
    Logout,
    Lock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndSessionAction {
    Logout,
    Reboot,
    Shutdown,
    Hibernate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotMode {
    Full,
    Area,
    Window,
    CircleToSearch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsdKind {
    Volume,
    Microphone,
    Brightness,
    KeyboardBrightness,
    CapsLock,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OsdEvent {
    pub kind: OsdKind,
    pub level: Option<f64>,
    pub max_level: Option<f64>,
    pub muted: bool,
    pub icon_name: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorSnapshot {
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
    pub refresh_mhz: i32,
    pub primary: bool,
    pub fullscreen: bool,
    pub vm_blocked: bool,
    pub workarea: RectI32,
    pub wallpaper_luma: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewMode {
    #[default]
    Closed,
    #[serde(alias = "standard")]
    AllWorkspaces,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub index: usize,
    #[serde(default)]
    pub row: usize,
    #[serde(default)]
    pub col: usize,
    pub name: String,
    pub is_fullscreen_space: bool,
    pub window_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSnapshot {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub wm_class: String,
    pub wm_class_instance: String,
    pub pid: Option<u32>,
    pub workspace: usize,
    pub monitor: String,
    pub rect: RectI32,
    pub focused: bool,
    pub minimized: bool,
    pub fullscreen: bool,
    pub tiled: TiledState,
    pub is_x11: bool,
    pub is_steam_game: bool,
    pub is_vm: bool,
    pub gtk_application_id: Option<String>,
    pub gtk_app_menu_object_path: Option<String>,
    pub gtk_menubar_object_path: Option<String>,
    pub gtk_window_object_path: Option<String>,
    pub gtk_unique_bus_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationItem {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub urgency: u8,
    pub expire_timeout_ms: i32,
    pub timestamp_unix: i64,
    pub resident: bool,
    pub transient: bool,
    pub desktop_entry: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitRequest {
    pub cookie: String,
    pub action_id: String,
    pub message: String,
    pub icon_name: String,
    pub identities: Vec<String>,
    pub prompt: Option<String>,
    pub echo_on: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndSessionRequest {
    pub action: EndSessionAction,
    pub timeout_secs: u32,
    pub inhibitors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlassConfig {
    pub enabled: bool,
    pub tint_strength: f64,
    pub blur_radius: f32,
    pub corner_radius: f32,
    pub appearance: AppearanceMode,
    pub accent_hex: String,
}

impl Default for GlassConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tint_strength: 0.5,
            blur_radius: 18.0,
            corner_radius: 12.0,
            appearance: AppearanceMode::Dark,
            accent_hex: "#0a84ff".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum CompositorEvent {
    Snapshot {
        monitors: Vec<MonitorSnapshot>,
        workspaces: Vec<WorkspaceSnapshot>,
        active_workspace: usize,
        windows: Vec<WindowSnapshot>,
        focused_window: Option<u64>,
        overview_active: bool,
        app_grid_active: bool,
        locked: bool,
        wallpaper_luma: f64,
        appearance: AppearanceMode,
        memory: MemoryStats,
    },
    WindowChanged(WindowSnapshot),
    WindowRemoved(u64),
    NotificationAdded(NotificationItem),
    NotificationClosed(u32),
    Osd(OsdEvent),
    PolkitPrompt(PolkitRequest),
    PolkitDismissed(String),
    EndSessionPrompt(EndSessionRequest),
    EndSessionDismissed,
    CircleToSearchTrigger,
    ToggleControlCenter,
    ToggleNotificationCenter,
    DismissChromeOverlays,
    ShowForceQuit,
    ShowSystemMenu,
    ShowKeybindings { tmux_only: bool },
    ShowClipboardManager,
    ToggleTopBar,
    ToggleAppearanceMode,
    ToggleDnd,
    NotificationDismissLatest,
    NotificationDismissAll,
    DockEdgeHover { monitor: String, active: bool },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum CompositorCommand {
    FocusWindow(u64),
    MinimizeWindow(u64),
    UnminimizeWindow(u64),
    CloseWindow(u64),
    ForceKillWindow(u64),
    QuitApp(String),
    QuitAppFromLauncher {
        desktop_id: String,
        #[serde(default)]
        match_hints: Vec<String>,
        origin_rect: RectI32,
        origin_monitor: String,
    },
    LaunchApp {
        desktop_id: String,
        #[serde(default)]
        discrete_gpu: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_rect: Option<RectI32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_monitor: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        match_hints: Vec<String>,
    },
    SwitchWorkspace(usize),
    StepWorkspace(i32),
    CreateWorkspace,
    SwitchWorkspaceRow(usize),
    StepWorkspaceRow(i32),
    CreateWorkspaceRow,
    CreateWorkspaceInRow(usize),
    RemoveWorkspace(usize),
    RemoveWorkspaceRow(usize),
    MoveWindowToWorkspace {
        window_id: u64,
        workspace: usize,
    },
    ToggleOverview,
    SetOverviewMode(OverviewMode),
    ToggleAppGrid,
    TileWindow {
        window_id: u64,
        state: TiledState,
    },
    OpenSnapLayouts,
    SetTilingWindowMode(bool),
    SetDockIconRects {
        monitor: String,
        rects: HashMap<String, RectI32>,
    },
    SetLauncherIconRects {
        monitor: String,
        rects: HashMap<String, RectI32>,
    },
    LockScreen,
    PowerAction(PowerAction),
    NotificationActionInvoked {
        id: u32,
        action_key: String,
    },
    NotificationClosedByUser {
        id: u32,
        reason: u32,
    },
    PolkitResponse {
        cookie: String,
        password: Option<String>,
        cancelled: bool,
    },
    EndSessionResponse {
        action: EndSessionAction,
        confirmed: bool,
    },
    UpdateGlassConfig(GlassConfig),
    TriggerScreenshot {
        mode: ScreenshotMode,
    },
    SetKeyboardFocusExclusive {
        active: bool,
    },
    RequestSnapshot,
}

/// Writes a single JSON line followed by `\n`, failing if it exceeds `IPC_MAX_LINE_BYTES`.
pub fn write_json_line<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    let encoded = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if encoded.len() + 1 > IPC_MAX_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "IPC message exceeds {} bytes ({} bytes)",
                IPC_MAX_LINE_BYTES,
                encoded.len()
            ),
        ));
    }
    writer.write_all(&encoded)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Reads a single newline-terminated line with a strict `max_bytes` cap.
/// Returns `Ok(None)` on clean EOF.
pub fn read_capped_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if total == 0 {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "IPC line exceeded max byte limit",
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(take);
            break;
        } else {
            let len = available.len();
            if total + len > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "IPC line exceeded max byte limit",
                ));
            }
            buf.extend_from_slice(available);
            reader.consume(len);
            total += len;
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn ipc_event_and_command_round_trip() {
        let ev = CompositorEvent::Snapshot {
            monitors: vec![MonitorSnapshot {
                name: "DP-2".into(),
                make: "ACR".into(),
                model: "VG271 P".into(),
                serial: "0x85208c88".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale: 1.0,
                refresh_mhz: 143855,
                primary: true,
                fullscreen: false,
                vm_blocked: false,
                workarea: RectI32::new(1920, 28, 1920, 972),
                wallpaper_luma: 0.42,
            }],
            workspaces: vec![WorkspaceSnapshot {
                index: 0,
                row: 0,
                col: 0,
                name: "Desktop 1".into(),
                is_fullscreen_space: false,
                window_count: 1,
            }],
            active_workspace: 0,
            windows: vec![WindowSnapshot {
                id: 7,
                app_id: "org.ringo.FilesRs".into(),
                title: "Home".into(),
                wm_class: "org.ringo.FilesRs".into(),
                wm_class_instance: "files-rs".into(),
                pid: Some(1234),
                workspace: 0,
                monitor: "DP-2".into(),
                rect: RectI32::new(2000, 100, 1120, 720),
                focused: true,
                minimized: false,
                fullscreen: false,
                tiled: TiledState::None,
                is_x11: false,
                is_steam_game: false,
                is_vm: false,
                gtk_application_id: None,
                gtk_app_menu_object_path: None,
                gtk_menubar_object_path: None,
                gtk_window_object_path: None,
                gtk_unique_bus_name: None,
            }],
            focused_window: Some(7),
            overview_active: false,
            app_grid_active: false,
            locked: false,
            wallpaper_luma: 0.42,
            appearance: AppearanceMode::Light,
            memory: MemoryStats::default(),
        };

        let mut buf = Vec::new();
        write_json_line(&mut buf, &ev).unwrap();
        let line = read_capped_line(&mut Cursor::new(&buf), IPC_MAX_LINE_BYTES)
            .unwrap()
            .unwrap();
        let decoded: CompositorEvent = serde_json::from_str(&line).unwrap();
        assert_eq!(decoded, ev);

        let cmd = CompositorCommand::SetDockIconRects {
            monitor: "DP-2".into(),
            rects: HashMap::from([("org.ringo.FilesRs.desktop".into(), RectI32::new(2500, 1010, 52, 52))]),
        };
        buf.clear();
        write_json_line(&mut buf, &cmd).unwrap();
        let cmd_line = read_capped_line(&mut Cursor::new(&buf), IPC_MAX_LINE_BYTES)
            .unwrap()
            .unwrap();
        let cmd_dec: CompositorCommand = serde_json::from_str(&cmd_line).unwrap();
        assert_eq!(cmd_dec, cmd);

        let tm_cmd = CompositorCommand::SetTilingWindowMode(true);
        buf.clear();
        write_json_line(&mut buf, &tm_cmd).unwrap();
        let tm_line = read_capped_line(&mut Cursor::new(&buf), IPC_MAX_LINE_BYTES)
            .unwrap()
            .unwrap();
        let tm_dec: CompositorCommand = serde_json::from_str(&tm_line).unwrap();
        assert_eq!(tm_dec, tm_cmd);

        for extra_cmd in [
            CompositorCommand::SwitchWorkspaceRow(1),
            CompositorCommand::StepWorkspaceRow(-1),
            CompositorCommand::CreateWorkspaceRow,
            CompositorCommand::CreateWorkspaceInRow(2),
            CompositorCommand::RemoveWorkspace(2),
            CompositorCommand::RemoveWorkspaceRow(1),
            CompositorCommand::SetOverviewMode(OverviewMode::AllWorkspaces),
        ] {
            buf.clear();
            write_json_line(&mut buf, &extra_cmd).unwrap();
            let line = read_capped_line(&mut Cursor::new(&buf), IPC_MAX_LINE_BYTES)
                .unwrap()
                .unwrap();
            let dec: CompositorCommand = serde_json::from_str(&line).unwrap();
            assert_eq!(dec, extra_cmd);
        }

        let legacy_std: OverviewMode = serde_json::from_str("\"standard\"").unwrap();
        assert_eq!(legacy_std, OverviewMode::AllWorkspaces);
        assert_eq!(
            serde_json::from_str::<OverviewMode>("\"closed\"").unwrap(),
            OverviewMode::Closed
        );
        assert_eq!(
            serde_json::from_str::<OverviewMode>("\"all_workspaces\"").unwrap(),
            OverviewMode::AllWorkspaces
        );

        let legacy_launch: CompositorCommand = serde_json::from_str(
            r#"{"type":"launch_app","payload":{"desktop_id":"org.ringo.FilesRs.desktop"}}"#,
        )
        .unwrap();
        assert_eq!(
            legacy_launch,
            CompositorCommand::LaunchApp {
                desktop_id: "org.ringo.FilesRs.desktop".into(),
                discrete_gpu: false,
                origin_rect: None,
                origin_monitor: None,
                match_hints: Vec::new(),
            }
        );

        for launcher_cmd in [
            CompositorCommand::LaunchApp {
                desktop_id: "org.ringo.FilesRs.desktop".into(),
                discrete_gpu: true,
                origin_rect: Some(RectI32::new(2040, 180, 54, 54)),
                origin_monitor: Some("DP-2".into()),
                match_hints: vec!["org.ringo.FilesRs".into(), "files-rs".into()],
            },
            CompositorCommand::SetLauncherIconRects {
                monitor: "DP-2".into(),
                rects: HashMap::from([(
                    "org.ringo.FilesRs.desktop".into(),
                    RectI32::new(2040, 180, 54, 54),
                )]),
            },
            CompositorCommand::QuitAppFromLauncher {
                desktop_id: "org.ringo.FilesRs.desktop".into(),
                match_hints: vec!["org.ringo.FilesRs".into()],
                origin_rect: RectI32::new(2040, 180, 54, 54),
                origin_monitor: "DP-2".into(),
            },
        ] {
            buf.clear();
            write_json_line(&mut buf, &launcher_cmd).unwrap();
            let line = read_capped_line(&mut Cursor::new(&buf), IPC_MAX_LINE_BYTES)
                .unwrap()
                .unwrap();
            let dec: CompositorCommand = serde_json::from_str(&line).unwrap();
            assert_eq!(dec, launcher_cmd);
        }
    }

    #[test]
    fn capped_line_rejects_oversized_payload() {
        let data = vec![b'a'; 128];
        let err = read_capped_line(&mut Cursor::new(data), 64).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
