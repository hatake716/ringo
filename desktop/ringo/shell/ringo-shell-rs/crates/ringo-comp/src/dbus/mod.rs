//! Background Tokio + `zbus` D-Bus compatibility layer for the Ringo desktop ecosystem:
//! - `org.gnome.Shell` (`/org/gnome/Shell`)
//! - `org.gnome.Shell.Introspect` (`/org/gnome/Shell/Introspect`)
//! - `org.gnome.Shell.Extensions.LiquidGlass` (`/org/gnome/Shell/Extensions/LiquidGlass`)
//! - `org.gnome.Shell.Notifications` (`/org/freedesktop/Notifications`)
//! - `org.gnome.Shell.ScreenShield` (`/org/gnome/ScreenSaver`)
//! - `org.gnome.Shell.Screenshot` (`/org/gnome/Shell/Screenshot`)
//! - `org.gnome.Mutter.DisplayConfig` (`/org/gnome/Mutter/DisplayConfig`)
//! - `org.gnome.Mutter.IdleMonitor` (`/org/gnome/Mutter/IdleMonitor/Core`)
//! - `org.gnome.SessionManager.EndSessionDialog` (`/org/gnome/SessionManager/EndSessionDialog`)
//! - `org.freedesktop.impl.portal.Background` (`/org/freedesktop/portal/desktop`, bus `org.freedesktop.impl.portal.desktop.ringo`)
//! - System bus `org.freedesktop.PolicyKit1.AuthenticationAgent`

use ringo_ipc::{
    CompositorEvent, EndSessionAction, EndSessionRequest, MonitorSnapshot, NotificationItem,
    OsdEvent, OsdKind, ScreenshotMode, WindowSnapshot,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use smithay::reexports::calloop::channel::Sender as CompEventTx;
use std::sync::{Arc, RwLock};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

use crate::state::DbusToCompEvent;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputModeInfo {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
    pub is_current: bool,
    pub is_preferred: bool,
}

#[derive(Debug, Clone)]
pub struct ApplyLogicalMonitorRequest {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
    pub monitors: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct ApplyMonitorsRequest {
    pub serial: u32,
    pub method: u32,
    pub logical_monitors: Vec<ApplyLogicalMonitorRequest>,
}

#[derive(Clone)]
pub struct SharedShellState {
    pub monitors: Vec<MonitorSnapshot>,
    pub monitor_transforms: HashMap<String, u32>,
    pub monitor_modes: HashMap<String, Vec<OutputModeInfo>>,
    pub windows: Vec<WindowSnapshot>,
    pub overview_active: bool,
    pub locked: bool,
    pub lock_started: Option<std::time::Instant>,
    pub last_activity: std::time::Instant,
    pub serial: u32,
    pub display_config_serial: u32,
    pub global_brightness: f64,
    pub output_brightness: HashMap<String, f64>,
}

impl Default for SharedShellState {
    fn default() -> Self {
        let br = crate::state::load_brightness_state();
        Self {
            monitors: Vec::new(),
            monitor_transforms: HashMap::new(),
            monitor_modes: HashMap::new(),
            windows: Vec::new(),
            overview_active: false,
            locked: false,
            lock_started: None,
            last_activity: std::time::Instant::now(),
            serial: 0,
            display_config_serial: 1,
            global_brightness: br.global,
            output_brightness: br.outputs,
        }
    }
}

/// Outbound D-Bus signals emitted by the compositor through the session bus thread.
#[derive(Debug, Clone)]
pub enum DbusSignal {
    NotificationClosed { id: u32, reason: u32 },
    NotificationActionInvoked { id: u32, action_key: String },
    ScreenSaverActiveChanged(bool),
    UserActivity,
    UpdateMonitorTransforms(HashMap<String, u32>),
    UpdateMonitorModes(HashMap<String, Vec<OutputModeInfo>>),
    MonitorsChanged,
    UpdateBrightness { global: f64, outputs: HashMap<String, f64> },
    BrightnessChanged { output: String, value: f64 },
}

static NEXT_NOTIF_ID: AtomicU32 = AtomicU32::new(1);

pub struct DbusHandle {
    pub shared: Arc<RwLock<SharedShellState>>,
    pub rx: smithay::reexports::calloop::channel::Channel<DbusToCompEvent>,
    pub event_tx: tokio::sync::mpsc::UnboundedSender<CompositorEvent>,
    pub signal_tx: tokio::sync::mpsc::UnboundedSender<DbusSignal>,
}

impl DbusHandle {
    pub fn start(inhibit_power_key: bool) -> Self {
        let shared = Arc::new(RwLock::new(SharedShellState::default()));
        let (to_comp_tx, to_comp_rx) =
            smithay::reexports::calloop::channel::channel::<DbusToCompEvent>();
        let (from_comp_tx, from_comp_rx) = tokio::sync::mpsc::unbounded_channel::<CompositorEvent>();
        let (signal_tx, signal_rx) = tokio::sync::mpsc::unbounded_channel::<DbusSignal>();
        let shared_thread = Arc::clone(&shared);

        std::thread::Builder::new()
            .name("ringo-dbus".to_string())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    tracing::error!("failed to build tokio runtime for D-Bus");
                    return;
                };
                rt.block_on(async move {
                    run_dbus_loop(
                        shared_thread,
                        to_comp_tx,
                        from_comp_rx,
                        signal_rx,
                        inhibit_power_key,
                    )
                    .await;
                });
            })
            .ok();

        Self {
            shared,
            rx: to_comp_rx,
            event_tx: from_comp_tx,
            signal_tx,
        }
    }
}

async fn next_dbus_message(stream: &mut zbus::MessageStream) -> Option<zbus::Result<zbus::Message>> {
    use zbus::export::futures_core::Stream;
    std::future::poll_fn(|cx| std::pin::Pin::new(&mut *stream).poll_next(cx)).await
}

async fn acquire_logind_power_key_inhibitor(
    sys_conn: &zbus::Connection,
) -> zbus::Result<zbus::zvariant::OwnedFd> {
    let proxy = zbus::Proxy::new(
        sys_conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    proxy
        .call(
            "Inhibit",
            &(
                "handle-power-key",
                "Ringo Shell",
                "Ringo Shell handles power button action according to user settings",
                "block",
            ),
        )
        .await
}

fn spawn_logind_sleep_watcher(
    sys_conn: zbus::Connection,
    tx: CompEventTx<DbusToCompEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Ok(dbus_proxy) = zbus::fdo::DBusProxy::new(&sys_conn).await {
            if let Ok(b) = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender("org.freedesktop.login1")
                .and_then(|b| b.interface("org.freedesktop.login1.Manager"))
                .and_then(|b| b.member("PrepareForSleep"))
            {
                let _ = dbus_proxy.add_match_rule(b.build()).await;
            }
        }
        let mut stream = zbus::MessageStream::from(&sys_conn);
        while let Some(Ok(msg)) = next_dbus_message(&mut stream).await {
            let hdr = msg.header();
            if hdr.interface().map(|i| i.as_str()) == Some("org.freedesktop.login1.Manager")
                && hdr.member().map(|m| m.as_str()) == Some("PrepareForSleep")
            {
                if let Ok(starting) = msg.body().deserialize::<bool>() {
                    let _ = tx.send(DbusToCompEvent::PrepareForSleep(starting));
                }
            }
        }
    })
}

async fn try_setup_logind_power_management(
    sys_conn: &mut Option<zbus::Connection>,
    power_key_inhibit: &mut Option<zbus::zvariant::OwnedFd>,
    sleep_watcher: &mut Option<tokio::task::JoinHandle<()>>,
    next_logind_attempt: &mut std::time::Instant,
    tx: &CompEventTx<DbusToCompEvent>,
) {
    if sys_conn.is_none() {
        match zbus::Connection::system().await {
            Ok(c) => *sys_conn = Some(c),
            Err(err) => {
                tracing::warn!("failed to connect to system D-Bus for logind inhibit: {err}");
                *next_logind_attempt = std::time::Instant::now() + std::time::Duration::from_secs(5);
                return;
            }
        }
    }
    let Some(sc) = sys_conn.as_ref() else {
        return;
    };
    if sleep_watcher.is_none() {
        *sleep_watcher = Some(spawn_logind_sleep_watcher(sc.clone(), tx.clone()));
    }
    match acquire_logind_power_key_inhibitor(sc).await {
        Ok(fd) => {
            tracing::info!("acquired systemd-logind handle-power-key block inhibitor");
            *power_key_inhibit = Some(fd);
        }
        Err(err) => {
            tracing::warn!("failed to acquire logind handle-power-key inhibitor: {err}");
            *next_logind_attempt = std::time::Instant::now() + std::time::Duration::from_secs(5);
        }
    }
}

async fn run_dbus_loop(
    shared: Arc<RwLock<SharedShellState>>,
    tx: CompEventTx<DbusToCompEvent>,
    rx: tokio::sync::mpsc::UnboundedReceiver<CompositorEvent>,
    signal_rx: tokio::sync::mpsc::UnboundedReceiver<DbusSignal>,
    inhibit_power_key: bool,
) {
    let conn = match zbus::connection::Builder::session() {
        Ok(b) => match b
            .serve_at("/org/gnome/Shell", GnomeShellIface { shared: Arc::clone(&shared), tx: tx.clone() })
            .ok()
            .and_then(|b| b.serve_at("/org/gnome/Shell/Introspect", IntrospectIface { shared: Arc::clone(&shared) }).ok())
            .and_then(|b| b.serve_at("/org/gnome/Shell/Extensions", ShellExtensionsIface::new()).ok())
            .and_then(|b| b.serve_at("/org/gnome/Shell/Extensions/LiquidGlass", LiquidGlassIface { shared: Arc::clone(&shared) }).ok())
            .and_then(|b| b.serve_at("/org/freedesktop/Notifications", NotificationsIface { tx: tx.clone() }).ok())
            .and_then(|b| b.serve_at("/org/gnome/ScreenSaver", ScreenShieldIface { shared: Arc::clone(&shared), tx: tx.clone() }).ok())
            .and_then(|b| b.serve_at("/org/gnome/Shell/Screenshot", ScreenshotIface { tx: tx.clone() }).ok())
            .and_then(|b| b.serve_at("/org/gnome/Mutter/DisplayConfig", DisplayConfigIface { shared: Arc::clone(&shared), tx: tx.clone() }).ok())
            .and_then(|b| b.serve_at("/org/gnome/Mutter/IdleMonitor", zbus::fdo::ObjectManager).ok())
            .and_then(|b| b.serve_at("/org/gnome/Mutter/IdleMonitor/Core", IdleMonitorIface { shared: Arc::clone(&shared) }).ok())
            .and_then(|b| b.serve_at("/org/gnome/SessionManager/EndSessionDialog", EndSessionDialogIface { tx: tx.clone() }).ok())
            .and_then(|b| b.serve_at("/org/ringo/Shell/Brightness", BrightnessIface { shared: Arc::clone(&shared), tx: tx.clone() }).ok())
            .and_then(|b| b.serve_at("/org/freedesktop/portal/desktop", BackgroundPortalIface { shared: Arc::clone(&shared), tx: tx.clone() }).ok())
        {
            Some(b) => b.build().await,
            None => return,
        },
        Err(err) => {
            tracing::warn!("session D-Bus unavailable ({err}), running headless without bus");
            return;
        }
    };

    let Ok(conn) = conn else {
        tracing::warn!("failed to connect to session D-Bus");
        return;
    };

    // Request each well-known bus name individually so one busy relay/daemon never prevents
    // serving the remaining interfaces, and ensure canonical org.freedesktop.Notifications +
    // org.gnome.ScreenSaver are claimed.
    let bus_names = [
        "org.ringo.Shell",
        "org.gnome.Shell",
        "org.gnome.Shell.Extensions",
        "org.gnome.Shell.Notifications",
        "org.freedesktop.Notifications",
        "org.gnome.Shell.ScreenShield",
        "org.gnome.ScreenSaver",
        "org.gnome.Shell.Introspect",
        "org.gnome.Shell.Screenshot",
        "org.gnome.Mutter.DisplayConfig",
        "org.gnome.Mutter.IdleMonitor",
        "org.freedesktop.impl.portal.desktop.ringo",
    ];
    let mut claimed = 0usize;
    for name in bus_names {
        match conn.request_name(name).await {
            Ok(_) => claimed += 1,
            Err(err) => tracing::warn!("could not claim D-Bus name {name}: {err}"),
        }
    }
    tracing::info!(
        "ringo-shell D-Bus compatibility interfaces registered ({claimed}/{} names claimed)",
        bus_names.len()
    );

    // Drain state snapshots and outbound D-Bus signals from compositor thread.
    let mut last_portal_app_states: HashMap<String, u32> = HashMap::new();
    let mut sys_conn: Option<zbus::Connection> = None;
    let mut power_key_inhibit: Option<zbus::zvariant::OwnedFd> = None;
    let mut sleep_watcher: Option<tokio::task::JoinHandle<()>> = None;
    let mut next_logind_attempt = std::time::Instant::now();
    if inhibit_power_key {
        try_setup_logind_power_management(
            &mut sys_conn,
            &mut power_key_inhibit,
            &mut sleep_watcher,
            &mut next_logind_attempt,
            &tx,
        )
        .await;
    }
    let mut rx = rx;
    let mut signal_rx = signal_rx;
    let mut pending_evs: Vec<CompositorEvent> = Vec::new();
    let mut pending_sigs: Vec<DbusSignal> = Vec::new();
    loop {
        let need_logind_retry = inhibit_power_key && power_key_inhibit.is_none();
        if pending_evs.is_empty() && pending_sigs.is_empty() {
            tokio::select! {
                ev_opt = rx.recv() => {
                    match ev_opt {
                        Some(ev) => pending_evs.push(ev),
                        None => return,
                    }
                    while let Ok(ev) = rx.try_recv() {
                        pending_evs.push(ev);
                    }
                }
                sig_opt = signal_rx.recv() => {
                    if let Some(sig) = sig_opt {
                        pending_sigs.push(sig);
                    }
                    while let Ok(sig) = signal_rx.try_recv() {
                        pending_sigs.push(sig);
                    }
                }
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(next_logind_attempt)), if need_logind_retry => {
                    try_setup_logind_power_management(
                        &mut sys_conn,
                        &mut power_key_inhibit,
                        &mut sleep_watcher,
                        &mut next_logind_attempt,
                        &tx,
                    )
                    .await;
                    continue;
                }
            }
        }
        // Coalesce consecutive Snapshot events to the latest one in the batch.
        let mut latest_snap: Option<CompositorEvent> = None;
        for ev in pending_evs.drain(..) {
            match ev {
                CompositorEvent::Snapshot { .. } => latest_snap = Some(ev),
                CompositorEvent::Shutdown => {
                    if let Some(handle) = sleep_watcher.take() {
                        handle.abort();
                    }
                    drop(power_key_inhibit);
                    return;
                }
                _ => {}
            }
        }
        if let Some(CompositorEvent::Snapshot {
            monitors,
            windows,
            overview_active,
            locked,
            ..
        }) = latest_snap
        {
            let next_app_states = compute_background_app_states(&windows);
            let app_states_changed = next_app_states != last_portal_app_states;
            if app_states_changed {
                last_portal_app_states = next_app_states;
            }
            let mut lock_changed = None;
            if let Ok(mut s) = shared.write() {
                s.monitors = monitors;
                s.windows = windows;
                s.overview_active = overview_active;
                let was_locked = s.locked;
                s.locked = locked;
                if locked && !was_locked {
                    s.lock_started = Some(std::time::Instant::now());
                    lock_changed = Some(true);
                } else if !locked && was_locked {
                    s.lock_started = None;
                    lock_changed = Some(false);
                }
                s.serial = s.serial.wrapping_add(1);
            }
            if app_states_changed {
                if let Ok(iface) = conn
                    .object_server()
                    .interface::<_, BackgroundPortalIface>("/org/freedesktop/portal/desktop")
                    .await
                {
                    let _ = BackgroundPortalIface::running_applications_changed(
                        iface.signal_emitter(),
                    )
                    .await;
                }
            }
            if let Some(active) = lock_changed {
                if let Ok(iface) = conn
                    .object_server()
                    .interface::<_, ScreenShieldIface>("/org/gnome/ScreenSaver")
                    .await
                {
                    let _ = ScreenShieldIface::active_changed(iface.signal_emitter(), active).await;
                }
            }
        }
        for sig in pending_sigs.drain(..) {
            match sig {
                DbusSignal::NotificationClosed { id, reason } => {
                    if let Ok(iface) = conn
                        .object_server()
                        .interface::<_, NotificationsIface>("/org/freedesktop/Notifications")
                        .await
                    {
                        let _ = NotificationsIface::notification_closed(
                            iface.signal_emitter(),
                            id,
                            reason,
                        )
                        .await;
                    }
                }
                DbusSignal::NotificationActionInvoked { id, action_key } => {
                    if let Ok(iface) = conn
                        .object_server()
                        .interface::<_, NotificationsIface>("/org/freedesktop/Notifications")
                        .await
                    {
                        let _ = NotificationsIface::action_invoked(
                            iface.signal_emitter(),
                            id,
                            &action_key,
                        )
                        .await;
                    }
                }
                DbusSignal::ScreenSaverActiveChanged(active) => {
                    if let Ok(iface) = conn
                        .object_server()
                        .interface::<_, ScreenShieldIface>("/org/gnome/ScreenSaver")
                        .await
                    {
                        let _ = ScreenShieldIface::active_changed(iface.signal_emitter(), active).await;
                    }
                }
                DbusSignal::UserActivity => {
                    if let Ok(mut s) = shared.write() {
                        s.last_activity = std::time::Instant::now();
                    }
                }
                DbusSignal::UpdateMonitorTransforms(map) => {
                    if let Ok(mut s) = shared.write() {
                        s.monitor_transforms = map;
                    }
                }
                DbusSignal::UpdateMonitorModes(map) => {
                    if let Ok(mut s) = shared.write() {
                        s.monitor_modes = map;
                    }
                }
                DbusSignal::MonitorsChanged => {
                    if let Ok(mut s) = shared.write() {
                        s.display_config_serial = s.display_config_serial.wrapping_add(1).max(1);
                    }
                    if let Ok(iface) = conn
                        .object_server()
                        .interface::<_, DisplayConfigIface>("/org/gnome/Mutter/DisplayConfig")
                        .await
                    {
                        let _ = DisplayConfigIface::monitors_changed(iface.signal_emitter()).await;
                    }
                }
                DbusSignal::UpdateBrightness { global, outputs } => {
                    if let Ok(mut s) = shared.write() {
                        s.global_brightness = global;
                        s.output_brightness = outputs;
                    }
                }
                DbusSignal::BrightnessChanged { output, value } => {
                    if let Ok(iface) = conn
                        .object_server()
                        .interface::<_, BrightnessIface>("/org/ringo/Shell/Brightness")
                        .await
                    {
                        let _ = BrightnessIface::brightness_changed(
                            iface.signal_emitter(),
                            &output,
                            value,
                        )
                        .await;
                    }
                }
            }
        }
    }
}

// --- org.gnome.Shell ---
struct GnomeShellIface {
    shared: Arc<RwLock<SharedShellState>>,
    tx: CompEventTx<DbusToCompEvent>,
}

#[zbus::interface(name = "org.gnome.Shell")]
impl GnomeShellIface {
    #[zbus(property)]
    fn shell_version(&self) -> String {
        "Ringo 1.0 (Rust/Smithay)".to_string()
    }

    #[zbus(property)]
    fn overview_active(&self) -> bool {
        self.shared.read().map(|s| s.overview_active).unwrap_or(false)
    }

    #[zbus(property)]
    fn set_overview_active(&self, active: bool) {
        let cur = self.shared.read().map(|s| s.overview_active).unwrap_or(false);
        if cur != active {
            let _ = self.tx.send(DbusToCompEvent::ToggleOverview);
        }
    }

    fn show_osd(&self, params: HashMap<String, OwnedValue>) {
        let icon = params
            .get("icon")
            .and_then(|v| String::try_from(v.clone()).ok());
        let label = params
            .get("label")
            .and_then(|v| String::try_from(v.clone()).ok());
        let level = params.get("level").and_then(|v| f64::try_from(v.clone()).ok());
        let _ = self.tx.send(DbusToCompEvent::Osd(OsdEvent {
            kind: OsdKind::Custom,
            level,
            max_level: Some(1.0),
            muted: false,
            icon_name: icon,
            label,
        }));
    }

    fn focus_app(&self, id: String) {
        let _ = self.tx.send(DbusToCompEvent::FocusApp(id));
    }

    fn focus_search(&self) {
        crate::session::spawn_detached("nix-spotlight", &[]);
    }

    fn show_applications(&self) {
        let _ = self.tx.send(DbusToCompEvent::ToggleAppGrid);
    }

    fn activate_window(&self, id: u64) {
        let _ = self.tx.send(DbusToCompEvent::ActivateWindow(id));
    }

    fn grab_accelerator(&self, _accelerator: String, _mode_flags: u32, _grab_flags: u32) -> u32 {
        0
    }

    fn grab_accelerators(&self, accelerators: Vec<(String, u32, u32)>) -> Vec<u32> {
        (1..=accelerators.len() as u32).collect()
    }

    fn ungrab_accelerator(&self, _action: u32) -> bool {
        true
    }

    fn ungrab_accelerators(&self, _actions: Vec<u32>) -> bool {
        true
    }
}

// --- org.gnome.Shell.Introspect ---
struct IntrospectIface {
    shared: Arc<RwLock<SharedShellState>>,
}

#[zbus::interface(name = "org.gnome.Shell.Introspect")]
impl IntrospectIface {
    #[zbus(property)]
    fn animations_enabled(&self) -> bool {
        true
    }

    fn get_running_applications(&self) -> HashMap<String, HashMap<String, OwnedValue>> {
        let mut out: HashMap<String, HashMap<String, OwnedValue>> = HashMap::new();
        if let Ok(s) = self.shared.read() {
            for w in &s.windows {
                if !w.app_id.is_empty() {
                    out.entry(w.app_id.clone()).or_default();
                }
            }
        }
        out
    }

    fn get_windows(&self) -> HashMap<u64, HashMap<String, OwnedValue>> {
        let mut out = HashMap::new();
        if let Ok(s) = self.shared.read() {
            for w in &s.windows {
                let mut m: HashMap<String, OwnedValue> = HashMap::new();
                m.insert("title".into(), OwnedValue::from(zbus::zvariant::Str::from(w.title.clone())));
                m.insert("app-id".into(), OwnedValue::from(zbus::zvariant::Str::from(w.app_id.clone())));
                m.insert("wm-class".into(), OwnedValue::from(zbus::zvariant::Str::from(w.wm_class.clone())));
                m.insert("hidden".into(), OwnedValue::from(w.minimized));
                m.insert("has-focus".into(), OwnedValue::from(w.focused));
                m.insert("width".into(), OwnedValue::from(w.rect.width as u32));
                m.insert("height".into(), OwnedValue::from(w.rect.height as u32));
                out.insert(w.id, m);
            }
        }
        out
    }
}

// --- org.gnome.Shell.Extensions ---
struct ShellExtensionsIface {
    user_extensions_enabled: AtomicBool,
}

impl ShellExtensionsIface {
    fn new() -> Self {
        Self {
            user_extensions_enabled: AtomicBool::new(true),
        }
    }
}

fn extension_search_dirs() -> Vec<(std::path::PathBuf, f64)> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push((
            std::path::PathBuf::from(home).join(".local/share/gnome-shell/extensions"),
            2.0,
        ));
    }
    dirs.push((
        std::path::PathBuf::from("/run/current-system/sw/share/gnome-shell/extensions"),
        1.0,
    ));
    dirs
}

fn has_supported_prefs_uuid(uuid: &str) -> bool {
    matches!(
        uuid,
        "notch@ringo.local"
            | "desktop@ringo.local"
            | "dock@ringo.local"
            | "tiling@ringo.local"
            | "liquid-glass@ringo.local"
            | "blur@ringo.local"
            | "menu-bar@ringo.local"
    )
}

fn read_extension_info(
    dir: &std::path::Path,
    ext_type: f64,
) -> Option<(String, HashMap<String, OwnedValue>)> {
    let meta_path = dir.join("metadata.json");
    let raw = std::fs::read_to_string(&meta_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let uuid = val.get("uuid")?.as_str()?.to_string();
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&uuid)
        .to_string();
    let desc = val
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let shell_versions: Vec<String> = val
        .get("shell-version")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| vec!["51".to_string()]);
    let has_prefs = dir.join("prefs.js").is_file() || has_supported_prefs_uuid(&uuid);

    let mut info: HashMap<String, OwnedValue> = HashMap::new();
    info.insert(
        "uuid".into(),
        OwnedValue::from(zbus::zvariant::Str::from(uuid.clone())),
    );
    info.insert(
        "name".into(),
        OwnedValue::from(zbus::zvariant::Str::from(name)),
    );
    info.insert(
        "description".into(),
        OwnedValue::from(zbus::zvariant::Str::from(desc)),
    );
    info.insert(
        "path".into(),
        OwnedValue::from(zbus::zvariant::Str::from(dir.to_string_lossy().into_owned())),
    );
    info.insert("type".into(), OwnedValue::from(ext_type));
    info.insert("state".into(), OwnedValue::from(1.0_f64)); // ACTIVE
    info.insert(
        "error".into(),
        OwnedValue::from(zbus::zvariant::Str::from("")),
    );
    info.insert("hasPrefs".into(), OwnedValue::from(has_prefs));
    info.insert("enabled".into(), OwnedValue::from(true));
    if let Ok(sv) = OwnedValue::try_from(zbus::zvariant::Value::from(shell_versions)) {
        info.insert("shell-version".into(), sv);
    }
    if let Some(ver) = val.get("version").and_then(|v| v.as_f64()) {
        info.insert("version".into(), OwnedValue::from(ver));
    }
    if let Some(vn) = val.get("version-name").and_then(|v| v.as_str()) {
        info.insert(
            "version-name".into(),
            OwnedValue::from(zbus::zvariant::Str::from(vn.to_string())),
        );
    }
    if let Some(url) = val.get("url").and_then(|v| v.as_str()) {
        info.insert(
            "url".into(),
            OwnedValue::from(zbus::zvariant::Str::from(url.to_string())),
        );
    }
    if let Some(schema) = val.get("settings-schema").and_then(|v| v.as_str()) {
        info.insert(
            "settings-schema".into(),
            OwnedValue::from(zbus::zvariant::Str::from(schema.to_string())),
        );
    }
    if let Some(domain) = val.get("gettext-domain").and_then(|v| v.as_str()) {
        info.insert(
            "gettext-domain".into(),
            OwnedValue::from(zbus::zvariant::Str::from(domain.to_string())),
        );
    }
    Some((uuid, info))
}

fn scan_installed_extensions() -> HashMap<String, HashMap<String, OwnedValue>> {
    let mut out = HashMap::new();
    for (root, ext_type) in extension_search_dirs() {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some((uuid, info)) = read_extension_info(&path, ext_type) {
                out.entry(uuid).or_insert(info);
            }
        }
    }
    out
}

fn prefs_command_for_uuid(uuid: &str) -> Option<&'static str> {
    match uuid {
        "desktop@ringo.local" | "dock@ringo.local" | "tiling@ringo.local" => {
            Some("nixos-system-settings --panel desktop")
        }
        "liquid-glass@ringo.local" | "blur@ringo.local" => {
            Some("nixos-system-settings --panel appearance")
        }
        "notch@ringo.local" | "menu-bar@ringo.local" => {
            Some("nixos-system-settings --panel menubar")
        }
        _ => None,
    }
}

fn open_prefs_for_uuid(uuid: &str) {
    if let Some(cmd) = prefs_command_for_uuid(uuid) {
        crate::session::spawn_detached(cmd, &[]);
    } else {
        tracing::info!("OpenExtensionPrefs requested for unsupported extension UUID: {uuid}");
    }
}

#[zbus::interface(name = "org.gnome.Shell.Extensions")]
impl ShellExtensionsIface {
    #[zbus(property)]
    fn shell_version(&self) -> String {
        "51.0".to_string()
    }

    #[zbus(property)]
    fn user_extensions_enabled(&self) -> bool {
        self.user_extensions_enabled.load(Ordering::Relaxed)
    }

    #[zbus(property)]
    fn set_user_extensions_enabled(&self, enabled: bool) {
        self.user_extensions_enabled.store(enabled, Ordering::Relaxed);
    }

    fn list_extensions(&self) -> HashMap<String, HashMap<String, OwnedValue>> {
        scan_installed_extensions()
    }

    fn get_extension_info(&self, uuid: String) -> HashMap<String, OwnedValue> {
        scan_installed_extensions()
            .remove(&uuid)
            .unwrap_or_default()
    }

    fn get_extension_errors(&self, _uuid: String) -> Vec<String> {
        Vec::new()
    }

    fn enable_extension(&self, _uuid: String) -> bool {
        true
    }

    fn disable_extension(&self, _uuid: String) -> bool {
        true
    }

    fn launch_extension_prefs(&self, uuid: String) {
        open_prefs_for_uuid(&uuid);
    }

    fn open_extension_prefs(
        &self,
        uuid: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) {
        open_prefs_for_uuid(&uuid);
    }
}

// --- org.gnome.Shell.Extensions.LiquidGlass ---
struct LiquidGlassIface {
    shared: Arc<RwLock<SharedShellState>>,
}

#[zbus::interface(name = "org.gnome.Shell.Extensions.LiquidGlass")]
impl LiquidGlassIface {
    fn list_windows(&self) -> String {
        let list: Vec<serde_json::Value> = self
            .shared
            .read()
            .map(|s| {
                s.windows
                    .iter()
                    .map(|w| {
                        serde_json::json!({
                            "id": w.id,
                            "wm_class": w.wm_class,
                            "title": w.title,
                            "desktop_id": w.app_id,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())
    }
}

// --- org.gnome.Shell.Notifications (/org/freedesktop/Notifications) ---
struct NotificationsIface {
    tx: CompEventTx<DbusToCompEvent>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl NotificationsIface {
    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "actions".into(),
            "body".into(),
            "body-markup".into(),
            "persistence".into(),
            "sound".into(),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            NEXT_NOTIF_ID.fetch_add(1, Ordering::Relaxed)
        };
        let mut pairs = Vec::new();
        let mut iter = actions.into_iter();
        while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
            pairs.push((k, v));
        }
        let urgency = hints
            .get("urgency")
            .and_then(|v| u8::try_from(v.clone()).ok())
            .unwrap_or(1);
        let resident = hints
            .get("resident")
            .and_then(|v| bool::try_from(v.clone()).ok())
            .unwrap_or(false);
        let transient = hints
            .get("transient")
            .and_then(|v| bool::try_from(v.clone()).ok())
            .unwrap_or(false);
        let desktop_entry = hints
            .get("desktop-entry")
            .and_then(|v| String::try_from(v.clone()).ok());
        let item = NotificationItem {
            id,
            app_name,
            app_icon,
            summary,
            body,
            actions: pairs,
            urgency,
            expire_timeout_ms: expire_timeout,
            timestamp_unix: chrono::Utc::now().timestamp(),
            resident,
            transient,
            desktop_entry,
        };
        let _ = self.tx.send(DbusToCompEvent::NotificationAdded(item));
        id
    }

    fn close_notification(&self, id: u32) {
        let _ = self.tx.send(DbusToCompEvent::NotificationClosed(id));
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "ringo-shell".into(),
            "Ringo".into(),
            "1.0".into(),
            "1.2".into(),
        )
    }

    #[zbus(signal)]
    async fn notification_closed(
        ctx: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        ctx: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

// --- org.gnome.Shell.ScreenShield (/org/gnome/ScreenSaver) ---
struct ScreenShieldIface {
    shared: Arc<RwLock<SharedShellState>>,
    tx: CompEventTx<DbusToCompEvent>,
}

#[zbus::interface(name = "org.gnome.ScreenSaver")]
impl ScreenShieldIface {
    fn lock(&self) {
        let _ = self.tx.send(DbusToCompEvent::LockScreen);
    }

    fn get_active(&self) -> bool {
        self.shared.read().map(|s| s.locked).unwrap_or(false)
    }

    fn set_active(&self, value: bool) {
        let _ = self.tx.send(DbusToCompEvent::SetScreenLockActive(value));
    }

    fn get_active_time(&self) -> u32 {
        self.shared
            .read()
            .ok()
            .and_then(|s| s.lock_started.map(|t| t.elapsed().as_secs() as u32))
            .unwrap_or(0)
    }

    #[zbus(signal)]
    async fn active_changed(ctx: &SignalEmitter<'_>, active: bool) -> zbus::Result<()>;
}

// --- org.gnome.Shell.Screenshot ---
struct ScreenshotIface {
    tx: CompEventTx<DbusToCompEvent>,
}

#[zbus::interface(name = "org.gnome.Shell.Screenshot")]
impl ScreenshotIface {
    fn screenshot(&self, _include_cursor: bool, _flash: bool, filename: String) -> (bool, String) {
        let _ = self.tx.send(DbusToCompEvent::ScreenshotRequest {
            path: filename.clone(),
            mode: ScreenshotMode::Full,
        });
        (true, filename)
    }

    fn screenshot_area(
        &self,
        _x: i32,
        _y: i32,
        _width: i32,
        _height: i32,
        _flash: bool,
        filename: String,
    ) -> (bool, String) {
        let _ = self.tx.send(DbusToCompEvent::ScreenshotRequest {
            path: filename.clone(),
            mode: ScreenshotMode::Area,
        });
        (true, filename)
    }

    fn screenshot_window(
        &self,
        _include_frame: bool,
        _include_cursor: bool,
        _flash: bool,
        filename: String,
    ) -> (bool, String) {
        let _ = self.tx.send(DbusToCompEvent::ScreenshotRequest {
            path: filename.clone(),
            mode: ScreenshotMode::Window,
        });
        (true, filename)
    }

    fn pick_color(&self) -> HashMap<String, OwnedValue> {
        HashMap::new()
    }

    fn flash_area(&self, _x: i32, _y: i32, _width: i32, _height: i32) {}
}

// --- org.gnome.Mutter.DisplayConfig ---
struct DisplayConfigIface {
    shared: Arc<RwLock<SharedShellState>>,
    tx: CompEventTx<DbusToCompEvent>,
}

#[zbus::interface(name = "org.gnome.Mutter.DisplayConfig")]
impl DisplayConfigIface {
    #[zbus(property)]
    fn night_light_supported(&self) -> bool {
        true
    }

    fn get_current_state(
        &self,
    ) -> (
        u32,
        Vec<(
            (String, String, String, String),
            Vec<(String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>)>,
            HashMap<String, OwnedValue>,
        )>,
        Vec<(i32, i32, f64, u32, bool, Vec<(String, String, String, String)>, HashMap<String, OwnedValue>)>,
        HashMap<String, OwnedValue>,
    ) {
        let (serial, monitors, transforms, modes_map) = self
            .shared
            .read()
            .map(|s| {
                (
                    s.display_config_serial,
                    s.monitors.clone(),
                    s.monitor_transforms.clone(),
                    s.monitor_modes.clone(),
                )
            })
            .unwrap_or_else(|_| (1, Vec::new(), HashMap::new(), HashMap::new()));

        let mut phys = Vec::new();
        let mut logical = Vec::new();
        for m in monitors {
            let transform = transforms.get(&m.name).copied().unwrap_or(0);
            let mut supported_scales = vec![1.0, 1.25, 1.5, 2.0];
            if m.scale.is_finite()
                && m.scale > 0.0
                && !supported_scales.iter().any(|&sc| (sc - m.scale).abs() < 1e-3)
            {
                supported_scales.push(m.scale);
                supported_scales.sort_by(|a, b| a.total_cmp(b));
            }
            let cur_scale = if m.scale.is_finite() && m.scale > 0.0 {
                m.scale
            } else {
                1.0
            };

            let modes_vec = if let Some(list) = modes_map.get(&m.name).filter(|l| !l.is_empty()) {
                list.iter()
                    .map(|mode| {
                        let hz = mode.refresh_mhz as f64 / 1000.0;
                        let mode_id = format!("{}x{}@{hz:.3}", mode.width, mode.height);
                        let mut mode_props = HashMap::new();
                        if mode.is_current {
                            mode_props.insert("is-current".into(), OwnedValue::from(true));
                        }
                        if mode.is_preferred {
                            mode_props.insert("is-preferred".into(), OwnedValue::from(true));
                        }
                        (
                            mode_id,
                            mode.width,
                            mode.height,
                            hz,
                            cur_scale,
                            supported_scales.clone(),
                            mode_props,
                        )
                    })
                    .collect()
            } else {
                let hz = m.refresh_mhz as f64 / 1000.0;
                let swapped = matches!(transform, 1 | 3 | 5 | 7);
                let (lw, lh) = if swapped {
                    (m.height, m.width)
                } else {
                    (m.width, m.height)
                };
                let pw = ((lw as f64) * cur_scale).round().max(1.0) as i32;
                let ph = ((lh as f64) * cur_scale).round().max(1.0) as i32;
                let mode_id = format!("{pw}x{ph}@{hz:.3}");
                let mut mode_props = HashMap::new();
                mode_props.insert("is-current".into(), OwnedValue::from(true));
                mode_props.insert("is-preferred".into(), OwnedValue::from(true));
                vec![(
                    mode_id,
                    pw,
                    ph,
                    hz,
                    cur_scale,
                    supported_scales.clone(),
                    mode_props,
                )]
            };

            let mut mon_props = HashMap::new();
            if !m.model.trim().is_empty() && m.model != "Unknown" {
                mon_props.insert(
                    "display-name".into(),
                    OwnedValue::from(zbus::zvariant::Str::from(m.model.clone())),
                );
            }
            phys.push((
                (m.name.clone(), m.make.clone(), m.model.clone(), m.serial.clone()),
                modes_vec,
                mon_props,
            ));
            logical.push((
                m.x,
                m.y,
                cur_scale,
                transform,
                m.primary,
                vec![(m.name, m.make, m.model, m.serial)],
                HashMap::new(),
            ));
        }
        (serial, phys, logical, HashMap::new())
    }

    async fn apply_monitors_config(
        &self,
        serial: u32,
        method: u32,
        logical_monitors: Vec<(
            i32,
            i32,
            f64,
            u32,
            bool,
            Vec<(String, String, HashMap<String, OwnedValue>)>,
        )>,
        _properties: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        if let Ok(s) = self.shared.read() {
            if serial != 0 && serial != s.display_config_serial {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "Config serial {serial} does not match current serial {}",
                    s.display_config_serial
                )));
            }
        }
        let req = ApplyMonitorsRequest {
            serial,
            method,
            logical_monitors: logical_monitors
                .into_iter()
                .map(|(x, y, scale, transform, primary, mons)| ApplyLogicalMonitorRequest {
                    x,
                    y,
                    scale,
                    transform,
                    primary,
                    monitors: mons.into_iter().map(|(c, m, _)| (c, m)).collect(),
                })
                .collect(),
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        let reply = Arc::new(std::sync::Mutex::new(Some(reply_tx)));
        self.tx
            .send(DbusToCompEvent::ApplyMonitorsConfig { req, reply })
            .map_err(|_| zbus::fdo::Error::Failed("Compositor event channel closed".into()))?;
        match tokio::time::timeout(std::time::Duration::from_secs(3), reply_rx).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(msg))) => Err(zbus::fdo::Error::InvalidArgs(msg)),
            Ok(Err(_)) => Err(zbus::fdo::Error::Failed("Compositor dropped reply".into())),
            Err(_) => Err(zbus::fdo::Error::Failed("Timed out applying monitor config".into())),
        }
    }

    #[zbus(signal)]
    async fn monitors_changed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

// --- org.gnome.Mutter.IdleMonitor ---
struct IdleMonitorIface {
    shared: Arc<RwLock<SharedShellState>>,
}

#[zbus::interface(name = "org.gnome.Mutter.IdleMonitor")]
impl IdleMonitorIface {
    fn get_idletime(&self) -> u64 {
        self.shared
            .read()
            .map(|s| s.last_activity.elapsed().as_millis() as u64)
            .unwrap_or(0)
    }
}

// --- org.gnome.SessionManager.EndSessionDialog ---
struct EndSessionDialogIface {
    tx: CompEventTx<DbusToCompEvent>,
}

#[zbus::interface(name = "org.gnome.SessionManager.EndSessionDialog")]
impl EndSessionDialogIface {
    fn open(
        &self,
        dialog_type: u32,
        _timestamp: u32,
        seconds_to_stay_open: u32,
        _inhibitors: Vec<zbus::zvariant::OwnedObjectPath>,
    ) {
        let action = match dialog_type {
            1 => EndSessionAction::Shutdown,
            2 => EndSessionAction::Reboot,
            3 => EndSessionAction::Hibernate,
            _ => EndSessionAction::Logout,
        };
        let _ = self.tx.send(DbusToCompEvent::EndSessionPrompt(EndSessionRequest {
            action,
            timeout_secs: seconds_to_stay_open,
            inhibitors: Vec::new(),
        }));
    }

    fn close(&self) {
        let _ = self.tx.send(DbusToCompEvent::EndSessionDismissed);
    }
}

// --- org.ringo.Shell.Brightness ---
struct BrightnessIface {
    shared: Arc<RwLock<SharedShellState>>,
    tx: CompEventTx<DbusToCompEvent>,
}

#[zbus::interface(name = "org.ringo.Shell.Brightness")]
impl BrightnessIface {
    fn get_brightness(&self) -> f64 {
        self.shared
            .read()
            .map(|s| crate::state::clamp_brightness(s.global_brightness))
            .unwrap_or(1.0)
    }

    fn set_brightness(&self, value: f64) {
        let clamped = crate::state::clamp_brightness(value);
        if let Ok(mut s) = self.shared.write() {
            s.global_brightness = clamped;
            s.output_brightness.clear();
        }
        let _ = self.tx.send(DbusToCompEvent::SetBrightness {
            output: None,
            value: clamped,
        });
    }

    fn get_output_brightness(&self) -> HashMap<String, f64> {
        let Ok(s) = self.shared.read() else {
            return HashMap::new();
        };
        if s.monitors.is_empty() {
            return s.output_brightness.clone();
        }
        s.monitors
            .iter()
            .map(|m| {
                let v = crate::state::effective_brightness(
                    s.global_brightness,
                    &s.output_brightness,
                    &m.name,
                );
                (m.name.clone(), v)
            })
            .collect()
    }

    fn set_output_brightness(&self, output: String, value: f64) {
        let clamped = crate::state::clamp_brightness(value);
        if let Ok(mut s) = self.shared.write() {
            if !output.trim().is_empty() {
                s.output_brightness.insert(output.clone(), clamped);
            }
        }
        let _ = self.tx.send(DbusToCompEvent::SetBrightness {
            output: Some(output),
            value: clamped,
        });
    }

    fn reset_brightness(&self) {
        if let Ok(mut s) = self.shared.write() {
            s.global_brightness = 1.0;
            s.output_brightness.clear();
        }
        let _ = self.tx.send(DbusToCompEvent::ResetBrightness);
    }

    #[zbus(signal)]
    async fn brightness_changed(
        emitter: &SignalEmitter<'_>,
        output: &str,
        value: f64,
    ) -> zbus::Result<()>;
}

// --- org.freedesktop.impl.portal.Background (/org/freedesktop/portal/desktop) ---
struct BackgroundPortalIface {
    shared: Arc<RwLock<SharedShellState>>,
    tx: CompEventTx<DbusToCompEvent>,
}

/// Computes `xdg-desktop-portal` Background `GetAppState` map:
/// `2` = focused & visible window, `1` = open window.
fn compute_background_app_states(windows: &[WindowSnapshot]) -> HashMap<String, u32> {
    let mut out: HashMap<String, u32> = HashMap::new();
    for w in windows {
        let state = if w.focused && !w.minimized { 2u32 } else { 1u32 };
        let app_id = ringo_common::notifications::normalize_app_id(&w.app_id);
        if !app_id.is_empty() {
            out.entry(app_id.clone())
                .and_modify(|v| *v = (*v).max(state))
                .or_insert(state);
        }
        let wm_class = ringo_common::notifications::normalize_app_id(&w.wm_class);
        if !wm_class.is_empty() && wm_class != app_id {
            out.entry(wm_class)
                .and_modify(|v| *v = (*v).max(state))
                .or_insert(state);
        }
    }
    out
}

fn is_valid_portal_app_id(app_id: &str) -> bool {
    !app_id.is_empty()
        && !app_id.contains('/')
        && !app_id.contains('\\')
        && !app_id.contains('\0')
        && !app_id.contains("..")
}

fn escape_desktop_exec_arg(arg: &str) -> String {
    let needs_quote = arg.is_empty()
        || arg.chars().any(|c| {
            matches!(
                c,
                ' ' | '\t' | '\n' | '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';'
                    | '$' | '*' | '?' | '#' | '(' | ')' | '`'
            )
        });
    if !needs_quote {
        return arg.replace('%', "%%");
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn render_autostart_desktop(app_id: &str, commandline: &[String], flags: u32) -> String {
    let exec = commandline
        .iter()
        .map(|a| escape_desktop_exec_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let mut body = format!(
        "[Desktop Entry]\nType=Application\nName={app_id}\nExec={exec}\nX-Flatpak={app_id}\nX-GNOME-Autostart-enabled=true\n"
    );
    if (flags & 1) != 0 {
        body.push_str("DBusActivatable=true\n");
    }
    body
}

fn user_autostart_dir() -> Option<std::path::PathBuf> {
    if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(cfg).join("autostart"));
    }
    std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config/autostart"))
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Background")]
impl BackgroundPortalIface {
    fn get_app_state(&self) -> HashMap<String, OwnedValue> {
        let states = self
            .shared
            .read()
            .map(|s| compute_background_app_states(&s.windows))
            .unwrap_or_default();
        states
            .into_iter()
            .map(|(k, v)| (k, OwnedValue::from(v)))
            .collect()
    }

    fn notify_background(
        &self,
        _handle: zbus::zvariant::OwnedObjectPath,
        app_id: String,
        name: String,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let display = if name.trim().is_empty() {
            app_id.clone()
        } else {
            name
        };
        let id = NEXT_NOTIF_ID.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(DbusToCompEvent::NotificationAdded(NotificationItem {
            id,
            app_name: "システム".into(),
            app_icon: "preferences-system-symbolic".into(),
            summary: format!("{display} がバックグラウンドで実行中です"),
            body: "システム設定 → アプリケーション からバックグラウンド実行の許可を切り替えられます"
                .into(),
            actions: Vec::new(),
            urgency: 1,
            expire_timeout_ms: 5000,
            timestamp_unix: chrono::Utc::now().timestamp(),
            resident: false,
            transient: true,
            desktop_entry: Some("org.nixos.SystemSettings".into()),
        }));
        // response = 0 (OK), result = 1 (ALLOW): record permission in PermissionStore
        // without unexpectedly terminating the running app.
        let mut results = HashMap::new();
        results.insert("result".to_string(), OwnedValue::from(1u32));
        (0, results)
    }

    fn enable_autostart(
        &self,
        app_id: String,
        enable: bool,
        commandline: Vec<String>,
        flags: u32,
    ) -> bool {
        if !is_valid_portal_app_id(&app_id) {
            return false;
        }
        let Some(dir) = user_autostart_dir() else {
            return false;
        };
        let path = dir.join(format!("{app_id}.desktop"));
        if !enable {
            let _ = std::fs::remove_file(&path);
            return false;
        }
        if commandline.is_empty() {
            return false;
        }
        if std::fs::create_dir_all(&dir).is_err() {
            return false;
        }
        let content = render_autostart_desktop(&app_id, &commandline, flags);
        std::fs::write(&path, content).is_ok()
    }

    #[zbus(signal)]
    async fn running_applications_changed(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[cfg(test)]
mod background_portal_tests {
    use super::*;
    use ringo_ipc::RectI32;

    fn sample_window(app_id: &str, wm_class: &str, focused: bool, minimized: bool) -> WindowSnapshot {
        WindowSnapshot {
            id: 1,
            title: String::new(),
            app_id: app_id.into(),
            wm_class: wm_class.into(),
            wm_class_instance: String::new(),
            pid: None,
            rect: RectI32::new(0, 0, 800, 600),
            workspace: 0,
            monitor: "DP-1".into(),
            focused,
            minimized,
            fullscreen: false,
            tiled: ringo_ipc::TiledState::None,
            is_x11: false,
            is_steam_game: false,
            is_vm: false,
            gtk_application_id: None,
            gtk_app_menu_object_path: None,
            gtk_menubar_object_path: None,
            gtk_window_object_path: None,
            gtk_unique_bus_name: None,
        }
    }

    #[test]
    fn compute_app_states_prefers_active_and_strips_desktop_suffix() {
        let windows = vec![
            sample_window("com.google.Chrome.desktop", "google-chrome", false, false),
            sample_window("com.google.Chrome", "google-chrome", true, false),
            sample_window("com.discordapp.Discord", "discord", true, true),
        ];
        let states = compute_background_app_states(&windows);
        assert_eq!(states.get("com.google.Chrome"), Some(&2));
        assert_eq!(states.get("google-chrome"), Some(&2));
        assert_eq!(states.get("com.discordapp.Discord"), Some(&1));
        assert_eq!(states.get("discord"), Some(&1));
    }

    #[test]
    fn autostart_rendering_and_validation() {
        assert!(is_valid_portal_app_id("com.dropbox.Client"));
        assert!(!is_valid_portal_app_id(""));
        assert!(!is_valid_portal_app_id("../evil"));
        assert!(!is_valid_portal_app_id("a/b"));

        let content = render_autostart_desktop(
            "com.dropbox.Client",
            &[
                "flatpak".into(),
                "run".into(),
                "--command=/app/bin/dropbox launcher".into(),
                "com.dropbox.Client".into(),
            ],
            1,
        );
        assert!(content.contains("Name=com.dropbox.Client\n"));
        assert!(content.contains("Exec=flatpak run \"--command=/app/bin/dropbox launcher\" com.dropbox.Client\n"));
        assert!(content.contains("X-Flatpak=com.dropbox.Client\n"));
        assert!(content.contains("DBusActivatable=true\n"));
    }

    #[test]
    fn prefs_command_for_uuid_routes_notch_and_menubar_to_system_settings() {
        assert_eq!(
            prefs_command_for_uuid("notch@ringo.local"),
            Some("nixos-system-settings --panel menubar")
        );
        assert_eq!(
            prefs_command_for_uuid("menu-bar@ringo.local"),
            Some("nixos-system-settings --panel menubar")
        );
        assert_eq!(prefs_command_for_uuid("unknown@ringo.local"), None);
    }
}
