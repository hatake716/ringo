//! Shared pure-Rust system telemetry, MPRIS2 media control, NetworkManager/BlueZ/UPower
//! D-Bus integration, PipeWire audio, backlight control, Do Not Disturb, and IANA TZif
//! world-clock solver for `ringo-shell-ui`.
//!
//! Replaces unavailable external CLIs (`playerctl`, `brightnessctl`) and avoids spawning
//! duplicate D-Bus connections or blocking the GTK4 main loop.

use chrono::{DateTime, FixedOffset, Timelike, Utc};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::SystemTime;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[derive(Default)]
struct DconfBoolCache {
    stamp: Option<(Option<SystemTime>, u64)>,
    show_banners: bool,
    night_light: bool,
}

static DCONF_BOOL_CACHE: LazyLock<Mutex<DconfBoolCache>> =
    LazyLock::new(|| Mutex::new(DconfBoolCache::default()));

/// Spawns a short-lived CLI process and reaps it off the GTK main thread to avoid zombies.
pub fn spawn_and_reap(mut cmd: Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    if let Some(rt) = runtime() {
        rt.spawn_blocking(move || {
            let _ = child.wait();
        });
    } else {
        let _ = std::thread::Builder::new()
            .name("ringo-ui-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

fn program_exists(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let is_exec = |p: &Path| {
        fs::metadata(p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    };
    if program.contains('/') {
        return is_exec(Path::new(program));
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_exec(&dir.join(program)))
}

static APP_SCOPE_SEQ: AtomicU64 = AtomicU64::new(1);

fn sanitize_scope_unit_name(program: &str, pid: u32, seq: u64) -> String {
    let base = program.rsplit('/').next().unwrap_or(program);
    let trimmed = base.strip_suffix(".desktop").unwrap_or(base);
    let mut clean = String::with_capacity(trimmed.len().min(36));
    let mut last_dash = false;
    for ch in trimmed.chars() {
        let ok = ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-';
        if ok {
            clean.push(ch);
            last_dash = ch == '-';
        } else if !last_dash && !clean.is_empty() {
            clean.push('-');
            last_dash = true;
        }
        if clean.len() >= 36 {
            break;
        }
    }
    let clean = clean.trim_matches(|c| c == '-' || c == '.');
    let label = if clean.is_empty() { "app" } else { clean };
    format!("app-ringo-{label}-{pid}-{seq}.scope")
}

/// Launches a detached GUI application inside its own `app.slice` systemd user scope
/// so per-app memory accounting and OOM killing never target `org.ringo.Shell@user.service`.
/// Returns `false` if `program` is not found/executable so callers can fall back cleanly.
pub fn spawn_detached_app_in_dir(program: &str, args: &[&str], dir: Option<&Path>) -> bool {
    if !program_exists(program) {
        return false;
    }
    let seq = APP_SCOPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let unit = sanitize_scope_unit_name(program, std::process::id(), seq);
    let mut cmd = Command::new("sh");
    cmd.args([
        "-c",
        "unit=\"$1\"; shift; ( if command -v systemd-run >/dev/null 2>&1 && [ -S \"${XDG_RUNTIME_DIR:-/nonexistent}/bus\" ]; then exec systemd-run --user --scope --slice=app.slice --unit=\"$unit\" -- \"$@\"; else exec \"$@\"; fi ) </dev/null >/dev/null 2>&1 &",
        "ringo-launch",
        &unit,
        program,
    ])
    .args(args)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    if let Some(rt) = runtime() {
        rt.spawn_blocking(move || {
            let _ = child.wait();
        });
    } else {
        let _ = std::thread::Builder::new()
            .name("ringo-ui-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
    }
    true
}

pub fn spawn_detached_app(program: &str, args: &[&str]) -> bool {
    spawn_detached_app_in_dir(program, args, None)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub bus_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: String,
    pub playing: bool,
}

impl MediaInfo {
    pub fn has_track(&self) -> bool {
        !self.bus_name.is_empty() && !self.title.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCmd {
    PlayPause,
    Next,
    Previous,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WifiState {
    pub available: bool,
    pub enabled: bool,
    pub connected: bool,
    pub ssid: String,
    pub signal: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BluetoothState {
    pub available: bool,
    pub powered: bool,
    pub adapter_path: String,
    pub connected_devices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatteryDevice {
    pub name: String,
    pub percentage: f64,
    pub charging: bool,
    pub icon_name: String,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioEndpoint {
    pub volume: f64,
    pub muted: bool,
}

impl Default for AudioEndpoint {
    fn default() -> Self {
        Self {
            volume: 0.75,
            muted: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemTelemetry {
    pub media: MediaInfo,
    pub wifi: WifiState,
    pub bluetooth: BluetoothState,
    pub batteries: Vec<BatteryDevice>,
    pub audio_out: AudioEndpoint,
    pub audio_in: AudioEndpoint,
    pub mic_in_use: bool,
    pub camera_in_use: bool,
    pub brightness: Option<f64>,
    pub night_light: bool,
    pub dnd: bool,
    pub cpu_percent: f64,
    pub mem_used_gb: f64,
    pub mem_total_gb: f64,
    pub mem_percent: f64,
    pub gpu_percent: Option<f64>,
    pub gpu_temp_c: Option<f64>,
}

static SHARED_RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static SESSION_CONN: OnceLock<zbus::Connection> = OnceLock::new();
static SYSTEM_CONN: OnceLock<zbus::Connection> = OnceLock::new();
static TELEMETRY: LazyLock<Mutex<SystemTelemetry>> =
    LazyLock::new(|| Mutex::new(SystemTelemetry::default()));
static TELEMETRY_REV: AtomicU64 = AtomicU64::new(0);
static POLLER_STARTED: AtomicBool = AtomicBool::new(false);
static DND_STATE: AtomicBool = AtomicBool::new(false);
static SCREEN_LOCKED: AtomicBool = AtomicBool::new(false);
static PRESSURE_LEVEL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);
static REFRESH_NOTIFY: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
static TZIF_CACHE: LazyLock<Mutex<ringo_ipc::BoundedLruCache<String, std::sync::Arc<[u8]>>>> =
    LazyLock::new(|| Mutex::new(ringo_ipc::BoundedLruCache::new(32, 4 * 1024 * 1024)));

pub fn set_screen_locked(locked: bool) {
    SCREEN_LOCKED.store(locked, Ordering::Relaxed);
}

pub fn is_screen_locked() -> bool {
    SCREEN_LOCKED.load(Ordering::Relaxed)
}

pub fn set_pressure_level(level: ringo_ipc::PressureLevel) {
    PRESSURE_LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn current_pressure_level_u8() -> u8 {
    PRESSURE_LEVEL.load(Ordering::Relaxed)
}

pub fn current_pressure_level() -> ringo_ipc::PressureLevel {
    ringo_ipc::PressureLevel::from_u8(PRESSURE_LEVEL.load(Ordering::Relaxed))
}

pub fn runtime() -> Option<&'static tokio::runtime::Runtime> {
    if let Some(rt) = SHARED_RT.get() {
        return Some(rt);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("ringo-ui-dbus")
        .enable_all()
        .build()
        .ok()?;
    let _ = SHARED_RT.set(rt);
    SHARED_RT.get()
}

pub async fn session_connection() -> Option<zbus::Connection> {
    if let Some(c) = SESSION_CONN.get() {
        return Some(c.clone());
    }
    let c = zbus::Connection::session().await.ok()?;
    let _ = SESSION_CONN.set(c.clone());
    Some(c)
}

/// Polls the next D-Bus message from a `zbus::MessageStream` without requiring `futures-util`.
pub async fn next_dbus_message(
    stream: &mut zbus::MessageStream,
) -> Option<zbus::Result<zbus::Message>> {
    use zbus::export::futures_core::Stream;
    std::future::poll_fn(|cx| std::pin::Pin::new(&mut *stream).poll_next(cx)).await
}

pub async fn system_connection() -> Option<zbus::Connection> {
    if let Some(c) = SYSTEM_CONN.get() {
        return Some(c.clone());
    }
    let c = zbus::Connection::system().await.ok()?;
    let _ = SYSTEM_CONN.set(c.clone());
    Some(c)
}

/// Ensures the background 3-second system telemetry loop is running (idempotent).
pub fn start_poller() {
    if POLLER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // Seed DND state from dconf/gsettings on startup.
    let initial_dnd = !read_show_banners_cached().0;
    DND_STATE.store(initial_dnd, Ordering::Relaxed);

    if let Some(rt) = runtime() {
        rt.spawn(async move {
            let mut prev_cpu: Option<(u64, u64)> = read_proc_stat();
            let mut cached_camera = false;
            let mut cached_audio_in = AudioEndpoint::default();
            let mut last_cam_probe: Option<std::time::Instant> = None;
            loop {
                let forced = REFRESH_PENDING.swap(false, Ordering::AcqRel);
                let locked = is_screen_locked();
                let pressure = current_pressure_level();
                if !locked || forced {
                    let cam_interval = match pressure {
                        ringo_ipc::PressureLevel::Normal => std::time::Duration::from_secs(15),
                        ringo_ipc::PressureLevel::Elevated => std::time::Duration::from_secs(45),
                        ringo_ipc::PressureLevel::Critical => std::time::Duration::from_secs(3600),
                    };
                    let probe_cam = !locked
                        && pressure != ringo_ipc::PressureLevel::Critical
                        && last_cam_probe
                            .is_none_or(|t| t.elapsed() >= cam_interval);
                    if probe_cam {
                        last_cam_probe = Some(std::time::Instant::now());
                    }
                    let snap = collect_telemetry(
                        &mut prev_cpu,
                        probe_cam,
                        forced || probe_cam,
                        &mut cached_camera,
                        &mut cached_audio_in,
                    )
                    .await;
                    if let Ok(mut guard) = TELEMETRY.lock() {
                        if *guard != snap {
                            *guard = snap;
                            TELEMETRY_REV.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                let sleep_secs = 3u64 * (pressure.poll_multiplier() as u64);
                let sleep_dur = std::time::Duration::from_secs(if locked { sleep_secs.max(15) } else { sleep_secs });
                tokio::select! {
                    _ = tokio::time::sleep(sleep_dur) => {}
                    _ = REFRESH_NOTIFY.notified() => {
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                    }
                }
            }
        });
    }
}

pub fn telemetry_revision() -> u64 {
    TELEMETRY_REV.load(Ordering::Relaxed)
}

pub fn snapshot() -> SystemTelemetry {
    TELEMETRY
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn refresh_soon() {
    if !REFRESH_PENDING.swap(true, Ordering::AcqRel) {
        REFRESH_NOTIFY.notify_one();
    }
}

pub fn is_dnd() -> bool {
    DND_STATE.load(Ordering::Relaxed)
}

pub fn set_dnd(enabled: bool) {
    DND_STATE.store(enabled, Ordering::Relaxed);
    if let Ok(mut guard) = TELEMETRY.lock() {
        guard.dnd = enabled;
        TELEMETRY_REV.fetch_add(1, Ordering::Relaxed);
    }
    let show_banners = if enabled { "false" } else { "true" };
    let mut cmd = Command::new("dconf");
    cmd.args(["write", "/org/gnome/desktop/notifications/show-banners", show_banners]);
    spawn_and_reap(cmd);
}

pub fn toggle_dnd() -> bool {
    let next = !is_dnd();
    set_dnd(next);
    next
}

pub fn toggle_night_light() {
    let cur = snapshot().night_light;
    let next = !cur;
    if let Ok(mut guard) = TELEMETRY.lock() {
        guard.night_light = next;
        TELEMETRY_REV.fetch_add(1, Ordering::Relaxed);
    }
    let mut cmd = Command::new("dconf");
    cmd.args([
        "write",
        "/org/gnome/settings-daemon/plugins/color/night-light-enabled",
        if next { "true" } else { "false" },
    ]);
    spawn_and_reap(cmd);
}

pub fn media_control(cmd: MediaCmd) {
    let bus_hint = snapshot().media.bus_name;
    if let Some(rt) = runtime() {
        rt.spawn(async move {
            let Some(conn) = session_connection().await else {
                return;
            };
            let target = if !bus_hint.is_empty() {
                Some(bus_hint)
            } else {
                find_active_mpris_bus(&conn).await
            };
            let Some(bus) = target else {
                return;
            };
            let (iface, method) = match cmd {
                MediaCmd::PlayPause => ("org.mpris.MediaPlayer2.Player", "PlayPause"),
                MediaCmd::Next => ("org.mpris.MediaPlayer2.Player", "Next"),
                MediaCmd::Previous => ("org.mpris.MediaPlayer2.Player", "Previous"),
            };
            if let Ok(proxy) =
                zbus::Proxy::new(&conn, bus.as_str(), "/org/mpris/MediaPlayer2", iface).await
            {
                let _ = proxy.call_noreply(method, &()).await;
            }
            refresh_soon();
        });
    }
}

pub fn toggle_wifi() {
    let cur_enabled = snapshot().wifi.enabled;
    let next = !cur_enabled;
    if let Some(rt) = runtime() {
        rt.spawn(async move {
            if next {
                let _ = Command::new("rfkill").args(["unblock", "wifi"]).status();
            }
            if let Some(conn) = system_connection().await {
                if let Ok(proxy) = zbus::Proxy::new(
                    &conn,
                    "org.freedesktop.NetworkManager",
                    "/org/freedesktop/NetworkManager",
                    "org.freedesktop.DBus.Properties",
                )
                .await
                {
                    let res: Result<(), _> = proxy
                        .call(
                            "Set",
                            &(
                                "org.freedesktop.NetworkManager",
                                "WirelessEnabled",
                                Value::from(next),
                            ),
                        )
                        .await;
                    if res.is_err() {
                        let mut cmd = Command::new("nmcli");
                        cmd.args(["radio", "wifi", if next { "on" } else { "off" }]);
                        spawn_and_reap(cmd);
                    }
                }
            }
            refresh_soon();
        });
    }
}

pub fn toggle_bluetooth() {
    let bt = snapshot().bluetooth;
    let next = !bt.powered;
    let adapter = if bt.adapter_path.is_empty() {
        "/org/bluez/hci0".to_string()
    } else {
        bt.adapter_path
    };
    if let Some(rt) = runtime() {
        rt.spawn(async move {
            if let Some(conn) = system_connection().await {
                if let Ok(proxy) = zbus::Proxy::new(
                    &conn,
                    "org.bluez",
                    adapter.as_str(),
                    "org.freedesktop.DBus.Properties",
                )
                .await
                {
                    let res: Result<(), _> = proxy
                        .call("Set", &("org.bluez.Adapter1", "Powered", Value::from(next)))
                        .await;
                    if res.is_err() {
                        let mut cmd = Command::new("bluetoothctl");
                        cmd.args(["power", if next { "on" } else { "off" }]);
                        spawn_and_reap(cmd);
                    }
                }
            }
            refresh_soon();
        });
    }
}

pub fn set_sink_volume(vol: f64) {
    let clamped = vol.clamp(0.0, 1.5);
    let mut cmd = Command::new("wpctl");
    cmd.args(["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{clamped:.2}")]);
    spawn_and_reap(cmd);
    if let Ok(mut guard) = TELEMETRY.lock() {
        guard.audio_out.volume = clamped;
        TELEMETRY_REV.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn step_sink_volume(delta_pct: i32) {
    let arg = if delta_pct >= 0 {
        format!("{}%+", delta_pct)
    } else {
        format!("{}%-", -delta_pct)
    };
    let mut cmd = Command::new("wpctl");
    cmd.args(["set-volume", "-l", "1.5", "@DEFAULT_AUDIO_SINK@", &arg]);
    spawn_and_reap(cmd);
    refresh_soon();
}

pub fn toggle_sink_mute() {
    let mut cmd = Command::new("wpctl");
    cmd.args(["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]);
    spawn_and_reap(cmd);
    refresh_soon();
}

pub fn set_source_volume(vol: f64) {
    let clamped = vol.clamp(0.0, 1.5);
    let mut cmd = Command::new("wpctl");
    cmd.args(["set-volume", "@DEFAULT_AUDIO_SOURCE@", &format!("{clamped:.2}")]);
    spawn_and_reap(cmd);
    if let Ok(mut guard) = TELEMETRY.lock() {
        guard.audio_in.volume = clamped;
        TELEMETRY_REV.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn apply_osd_audio_hint(kind: ringo_ipc::OsdKind, level: Option<f64>, muted: bool) {
    if let Ok(mut guard) = TELEMETRY.lock() {
        match kind {
            ringo_ipc::OsdKind::Volume => {
                if let Some(vol) = level {
                    guard.audio_out.volume = vol.clamp(0.0, 1.5);
                }
                guard.audio_out.muted = muted;
                TELEMETRY_REV.fetch_add(1, Ordering::Relaxed);
            }
            ringo_ipc::OsdKind::Microphone => {
                if let Some(vol) = level {
                    guard.audio_in.volume = vol.clamp(0.0, 1.5);
                }
                guard.audio_in.muted = muted;
                TELEMETRY_REV.fetch_add(1, Ordering::Relaxed);
            }
            _ => return,
        }
    }
    refresh_soon();
}

pub fn toggle_source_mute() {
    let mut cmd = Command::new("wpctl");
    cmd.args(["set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"]);
    spawn_and_reap(cmd);
    refresh_soon();
}

pub fn set_brightness(fraction: f64) {
    let frac = fraction.clamp(0.05, 1.0);
    if let Some(rt) = runtime() {
        rt.spawn(async move {
            // 1. Try sysfs + logind SetBrightness (works without root on NixOS/systemd).
            if let Some((dev_name, max_v)) = first_sysfs_backlight_info() {
                let target = ((max_v as f64) * frac).round().clamp(1.0, max_v as f64) as u32;
                let direct_path = PathBuf::from("/sys/class/backlight")
                    .join(&dev_name)
                    .join("brightness");
                if fs::write(&direct_path, target.to_string()).is_err() {
                    if let Some(conn) = system_connection().await {
                        if let Ok(proxy) = zbus::Proxy::new(
                            &conn,
                            "org.freedesktop.login1",
                            "/org/freedesktop/login1/session/auto",
                            "org.freedesktop.login1.Session",
                        )
                        .await
                        {
                            let _: Result<(), _> = proxy
                                .call("SetBrightness", &("backlight", dev_name.as_str(), target))
                                .await;
                        }
                    }
                }
                refresh_soon();
                return;
            }
            // 2. Try gnome-settings-daemon Power.Screen D-Bus property.
            let mut handled = false;
            if let Some(conn) = session_connection().await {
                if let Ok(proxy) = zbus::Proxy::new(
                    &conn,
                    "org.gnome.SettingsDaemon.Power",
                    "/org/gnome/SettingsDaemon/Power",
                    "org.freedesktop.DBus.Properties",
                )
                .await
                {
                    let pct = (frac * 100.0).round().clamp(5.0, 100.0) as i32;
                    handled = proxy
                        .call::<_, _, ()>(
                            "Set",
                            &(
                                "org.gnome.SettingsDaemon.Power.Screen",
                                "Brightness",
                                Value::from(pct),
                            ),
                        )
                        .await
                        .is_ok();
                }
                // 3. Fall back to Ringo compositor software dimming (`org.ringo.Shell.Brightness`).
                if !handled {
                    let ringo_val = frac.clamp(0.10, 1.0);
                    if let Ok(proxy) = zbus::Proxy::new(
                        &conn,
                        "org.ringo.Shell",
                        "/org/ringo/Shell/Brightness",
                        "org.ringo.Shell.Brightness",
                    )
                    .await
                    {
                        let _: Result<(), _> = proxy.call("SetBrightness", &(ringo_val,)).await;
                    }
                }
            }
            refresh_soon();
        });
    }
}

async fn collect_telemetry(
    prev_cpu: &mut Option<(u64, u64)>,
    probe_camera: bool,
    probe_audio_fallback: bool,
    cached_camera: &mut bool,
    cached_audio_in: &mut AudioEndpoint,
) -> SystemTelemetry {
    let session = session_connection().await;
    let system = system_connection().await;

    let media = if let Some(ref c) = session {
        probe_mpris(c).await
    } else {
        MediaInfo::default()
    };

    let (wifi, bluetooth, batteries) = if let Some(ref c) = system {
        tokio::join!(probe_wifi(c), probe_bluetooth(c), probe_upower(c))
    } else {
        (WifiState::default(), BluetoothState::default(), Vec::new())
    };

    let brightness = probe_brightness(session.as_ref()).await;
    let cur_cam = *cached_camera;
    let cur_in = cached_audio_in.clone();
    let (mic_in_use, audio_out, audio_in, next_cam) = tokio::task::spawn_blocking(move || {
        let (mic, parsed_sink, parsed_source) = probe_audio_and_mic();
        let aout = parsed_sink.unwrap_or_else(|| read_wpctl_volume("@DEFAULT_AUDIO_SINK@"));
        let ain = if let Some(src) = parsed_source {
            src
        } else if probe_audio_fallback {
            read_wpctl_volume("@DEFAULT_AUDIO_SOURCE@")
        } else {
            cur_in
        };
        let cam = if probe_camera {
            detect_camera_in_use()
        } else {
            cur_cam
        };
        (mic, aout, ain, cam)
    })
    .await
    .unwrap_or((false, AudioEndpoint::default(), cached_audio_in.clone(), *cached_camera));
    *cached_audio_in = audio_in.clone();
    *cached_camera = next_cam;
    let camera_in_use = *cached_camera;
    let (show_banners, night_light) = read_show_banners_cached();
    let dnd = !show_banners;
    DND_STATE.store(dnd, Ordering::Relaxed);

    let cpu_percent = compute_cpu_percent(prev_cpu);
    let (mem_used_gb, mem_total_gb, mem_percent) = read_meminfo();
    let (gpu_percent, gpu_temp_c) = read_amdgpu_metrics();

    SystemTelemetry {
        media,
        wifi,
        bluetooth,
        batteries,
        audio_out,
        audio_in,
        mic_in_use,
        camera_in_use,
        brightness,
        night_light,
        dnd,
        cpu_percent,
        mem_used_gb,
        mem_total_gb,
        mem_percent,
        gpu_percent,
        gpu_temp_c,
    }
}

fn parse_wpctl_vol_tag(line: &str) -> Option<AudioEndpoint> {
    let start = line.find("[vol:")?;
    let rest = &line[start + 5..];
    let end = rest.find(']')?;
    let inner = &rest[..end];
    let volume = inner
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()?
        .clamp(0.0, 1.5);
    let muted = inner.contains("MUTED");
    Some(AudioEndpoint { volume, muted })
}

fn parse_wpctl_status(text: &str) -> (bool, Option<AudioEndpoint>, Option<AudioEndpoint>) {
    let mut in_audio = false;
    let mut section = "";
    let mut mic_in_use = false;
    let mut sink: Option<AudioEndpoint> = None;
    let mut source: Option<AudioEndpoint> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if line.starts_with("Audio") {
            in_audio = true;
            section = "";
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') && !line.starts_with('│')
            && !line.starts_with('├') && !line.starts_with('└') && !trimmed.is_empty()
        {
            in_audio = false;
            section = "";
            continue;
        }
        if !in_audio {
            continue;
        }
        let body = trimmed.trim_start_matches(|c: char| matches!(c, '│' | '├' | '└' | '─' | ' ' | '\t'));
        if matches!(body, "Devices:" | "Sinks:" | "Sources:" | "Filters:" | "Streams:") {
            section = body;
            continue;
        }
        let is_default = body.starts_with('*');
        match section {
            "Sinks:" if is_default && sink.is_none() => {
                sink = parse_wpctl_vol_tag(body);
            }
            "Sources:" | "Filters:" if is_default && source.is_none() => {
                if let Some(ep) = parse_wpctl_vol_tag(body) {
                    source = Some(ep);
                }
            }
            "Streams:" => {
                if body.contains("[active]") && body.contains("input_") {
                    mic_in_use = true;
                }
            }
            _ => {}
        }
    }
    (mic_in_use, sink, source)
}

/// Extracts active mic capture state and default sink/source volume from a single `wpctl status` call.
fn probe_audio_and_mic() -> (bool, Option<AudioEndpoint>, Option<AudioEndpoint>) {
    let Ok(out) = Command::new("wpctl").arg("status").output() else {
        return (false, None, None);
    };
    if !out.status.success() {
        return (false, None, None);
    }
    let Ok(text) = String::from_utf8(out.stdout) else {
        return (false, None, None);
    };
    parse_wpctl_status(&text)
}

/// Detects whether any process owned by the current user holds an open `/dev/video*` descriptor.
fn detect_camera_in_use() -> bool {
    use std::os::unix::fs::MetadataExt;
    let has_v4l = fs::read_dir("/sys/class/video4linux")
        .ok()
        .and_then(|mut rd| rd.next())
        .is_some();
    if !has_v4l {
        return false;
    }
    let my_uid = unsafe { libc::geteuid() };
    let my_pid = std::process::id().to_string();
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) || pid_str == my_pid {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.uid() != my_uid {
            continue;
        }
        let Ok(fds) = fs::read_dir(path.join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                if let Some(s) = target.to_str() {
                    if s.starts_with("/dev/video") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

async fn find_active_mpris_bus(conn: &zbus::Connection) -> Option<String> {
    let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let names = dbus.list_names().await.ok()?;
    let players: Vec<String> = names
        .into_iter()
        .map(|n| n.to_string())
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .collect();
    if players.is_empty() {
        return None;
    }
    let mut fallback = None;
    for bus in players {
        if let Ok(props) = zbus::Proxy::new(
            conn,
            bus.as_str(),
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
        )
        .await
        {
            if let Ok(val) = props
                .call::<_, _, OwnedValue>(
                    "Get",
                    &("org.mpris.MediaPlayer2.Player", "PlaybackStatus"),
                )
                .await
            {
                if <&str>::try_from(&val).ok() == Some("Playing") {
                    return Some(bus);
                }
            }
        }
        if fallback.is_none() {
            fallback = Some(bus);
        }
    }
    fallback
}

async fn probe_mpris(conn: &zbus::Connection) -> MediaInfo {
    let Some(bus) = find_active_mpris_bus(conn).await else {
        return MediaInfo::default();
    };
    let Ok(props) = zbus::Proxy::new(
        conn,
        bus.as_str(),
        "/org/mpris/MediaPlayer2",
        "org.freedesktop.DBus.Properties",
    )
    .await
    else {
        return MediaInfo::default();
    };

    let status = props
        .call::<_, _, OwnedValue>("Get", &("org.mpris.MediaPlayer2.Player", "PlaybackStatus"))
        .await
        .ok()
        .and_then(|v| <&str>::try_from(&v).ok().map(ToString::to_string))
        .unwrap_or_default();
    let playing = status == "Playing";

    let meta_val = props
        .call::<_, _, OwnedValue>("Get", &("org.mpris.MediaPlayer2.Player", "Metadata"))
        .await
        .ok();
    let mut info = MediaInfo {
        bus_name: bus,
        playing,
        ..Default::default()
    };

    if let Some(mv) = meta_val {
        if let Ok(map) = HashMap::<String, OwnedValue>::try_from(mv) {
            if let Some(t) = map.get("xesam:title").and_then(|v| <&str>::try_from(v).ok()) {
                info.title = t.trim().to_string();
            }
            if let Some(a) = map.get("xesam:album").and_then(|v| <&str>::try_from(v).ok()) {
                info.album = a.trim().to_string();
            }
            if let Some(u) = map.get("mpris:artUrl").and_then(|v| <&str>::try_from(v).ok()) {
                info.art_url = u.trim().to_string();
            }
            if let Some(art_val) = map.get("xesam:artist") {
                if let Ok(arr) = Vec::<String>::try_from(art_val.clone()) {
                    info.artist = arr.join(", ");
                } else if let Ok(s) = <&str>::try_from(art_val) {
                    info.artist = s.to_string();
                }
            }
        }
    }
    info
}

async fn probe_wifi(conn: &zbus::Connection) -> WifiState {
    let mut state = WifiState::default();
    let Ok(nm_props) = zbus::Proxy::new(
        conn,
        "org.freedesktop.NetworkManager",
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.DBus.Properties",
    )
    .await
    else {
        return state;
    };

    let hw_enabled = nm_props
        .call::<_, _, OwnedValue>(
            "Get",
            &("org.freedesktop.NetworkManager", "WirelessHardwareEnabled"),
        )
        .await
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(true);
    let sw_enabled = nm_props
        .call::<_, _, OwnedValue>("Get", &("org.freedesktop.NetworkManager", "WirelessEnabled"))
        .await
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(false);
    state.enabled = hw_enabled && sw_enabled;

    let Ok(nm) = zbus::Proxy::new(
        conn,
        "org.freedesktop.NetworkManager",
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
    )
    .await
    else {
        return state;
    };

    let Ok(devices): Result<Vec<OwnedObjectPath>, _> = nm.call("GetDevices", &()).await else {
        return state;
    };

    for dev in devices {
        let Ok(dev_props) = zbus::Proxy::new(
            conn,
            "org.freedesktop.NetworkManager",
            dev.as_str(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        else {
            continue;
        };
        let dtype = dev_props
            .call::<_, _, OwnedValue>("Get", &("org.freedesktop.NetworkManager.Device", "DeviceType"))
            .await
            .ok()
            .and_then(|v| u32::try_from(&v).ok())
            .unwrap_or(0);
        // 2 == NM_DEVICE_TYPE_WIFI, 1 == NM_DEVICE_TYPE_ETHERNET
        if dtype == 2 {
            state.available = true;
            if let Ok(ap_val) = dev_props
                .call::<_, _, OwnedValue>(
                    "Get",
                    &(
                        "org.freedesktop.NetworkManager.Device.Wireless",
                        "ActiveAccessPoint",
                    ),
                )
                .await
            {
                if let Ok(ap_path) = OwnedObjectPath::try_from(ap_val) {
                    if ap_path.as_str() != "/" {
                        if let Ok(ap_props) = zbus::Proxy::new(
                            conn,
                            "org.freedesktop.NetworkManager",
                            ap_path.as_str(),
                            "org.freedesktop.DBus.Properties",
                        )
                        .await
                        {
                            if let Ok(ssid_val) = ap_props
                                .call::<_, _, OwnedValue>(
                                    "Get",
                                    &("org.freedesktop.NetworkManager.AccessPoint", "Ssid"),
                                )
                                .await
                            {
                                if let Ok(bytes) = Vec::<u8>::try_from(ssid_val) {
                                    state.ssid = String::from_utf8_lossy(&bytes).into_owned();
                                    state.connected = !state.ssid.is_empty();
                                }
                            }
                            if let Ok(str_val) = ap_props
                                .call::<_, _, OwnedValue>(
                                    "Get",
                                    &("org.freedesktop.NetworkManager.AccessPoint", "Strength"),
                                )
                                .await
                            {
                                state.signal = u8::try_from(&str_val).unwrap_or(0);
                            }
                        }
                    }
                }
            }
            break;
        }
    }

    // Also detect wired Ethernet connectivity when no Wi-Fi SSID is connected.
    if !state.connected {
        if let Ok(act_val) = nm_props
            .call::<_, _, OwnedValue>("Get", &("org.freedesktop.NetworkManager", "State"))
            .await
        {
            // 70 == NM_STATE_CONNECTED_GLOBAL
            let nm_state = u32::try_from(&act_val).unwrap_or(0);
            if nm_state >= 60 {
                state.connected = true;
                if state.ssid.is_empty() {
                    state.ssid = "有線LAN".to_string();
                }
            }
        }
    }
    state
}

type BluezManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

async fn probe_bluetooth(conn: &zbus::Connection) -> BluetoothState {
    let mut state = BluetoothState::default();
    let Ok(om) = zbus::Proxy::new(
        conn,
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
    )
    .await
    else {
        return state;
    };
    let Ok(objects): Result<BluezManagedObjects, _> = om.call("GetManagedObjects", &()).await else {
        return state;
    };
    for (path, ifaces) in &objects {
        if let Some(adapter) = ifaces.get("org.bluez.Adapter1") {
            state.available = true;
            if state.adapter_path.is_empty() {
                state.adapter_path = path.as_str().to_string();
            }
            if let Some(p) = adapter.get("Powered").and_then(|v| bool::try_from(v).ok()) {
                if p {
                    state.powered = true;
                    state.adapter_path = path.as_str().to_string();
                }
            }
        }
        if let Some(dev) = ifaces.get("org.bluez.Device1") {
            let connected = dev
                .get("Connected")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false);
            if connected {
                let name = dev
                    .get("Alias")
                    .or_else(|| dev.get("Name"))
                    .and_then(|v| <&str>::try_from(v).ok())
                    .unwrap_or("Bluetooth デバイス")
                    .to_string();
                state.connected_devices.push(name);
            }
        }
    }
    state.connected_devices.sort();
    state
}

async fn probe_upower(conn: &zbus::Connection) -> Vec<BatteryDevice> {
    let mut out = Vec::new();
    let Ok(up) = zbus::Proxy::new(
        conn,
        "org.freedesktop.UPower",
        "/org/freedesktop/UPower",
        "org.freedesktop.UPower",
    )
    .await
    else {
        return out;
    };
    let Ok(devs): Result<Vec<OwnedObjectPath>, _> = up.call("EnumerateDevices", &()).await else {
        return out;
    };
    for dev in devs {
        let Ok(props) = zbus::Proxy::new(
            conn,
            "org.freedesktop.UPower",
            dev.as_str(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        else {
            continue;
        };
        let Ok(all): Result<HashMap<String, OwnedValue>, _> =
            props.call("GetAll", &("org.freedesktop.UPower.Device",)).await
        else {
            continue;
        };
        let is_present = all
            .get("IsPresent")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(true);
        let dev_type = all
            .get("Type")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        // Skip AC line power (Type == 1) and absent batteries.
        if dev_type <= 1 || !is_present {
            continue;
        }
        let percentage = all
            .get("Percentage")
            .and_then(|v| f64::try_from(v).ok())
            .unwrap_or(0.0);
        let state = all
            .get("State")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let charging = matches!(state, 1 | 4 | 5);
        let model = all
            .get("Model")
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("")
            .trim()
            .to_string();
        let name = if !model.is_empty() {
            model
        } else {
            match dev_type {
                2 => "本体バッテリー".to_string(),
                3 => "UPS".to_string(),
                5 => "マウス".to_string(),
                6 => "キーボード".to_string(),
                17 => "ヘッドホン".to_string(),
                _ => "デバイス".to_string(),
            }
        };
        let icon_name = all
            .get("IconName")
            .and_then(|v| <&str>::try_from(v).ok())
            .filter(|s| !s.is_empty())
            .unwrap_or(if charging {
                "battery-good-charging-symbolic"
            } else {
                "battery-good-symbolic"
            })
            .to_string();
        let is_primary = dev_type == 2;
        out.push(BatteryDevice {
            name,
            percentage,
            charging,
            icon_name,
            is_primary,
        });
    }
    out.sort_by_key(|d| !d.is_primary);
    out
}

fn first_sysfs_backlight_info() -> Option<(String, u32)> {
    let rd = fs::read_dir("/sys/class/backlight").ok()?;
    for entry in rd.flatten() {
        let p = entry.path();
        let max_v = fs::read_to_string(p.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&v| v > 0)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        return Some((name, max_v));
    }
    None
}

async fn probe_brightness(session: Option<&zbus::Connection>) -> Option<f64> {
    if let Some((dev_name, max_v)) = first_sysfs_backlight_info() {
        let cur = fs::read_to_string(
            PathBuf::from("/sys/class/backlight")
                .join(&dev_name)
                .join("brightness"),
        )
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())?;
        return Some((cur as f64 / max_v as f64).clamp(0.0, 1.0));
    }
    if let Some(conn) = session {
        if let Ok(props) = zbus::Proxy::new(
            conn,
            "org.gnome.SettingsDaemon.Power",
            "/org/gnome/SettingsDaemon/Power",
            "org.freedesktop.DBus.Properties",
        )
        .await
        {
            if let Ok(val) = props
                .call::<_, _, OwnedValue>(
                    "Get",
                    &("org.gnome.SettingsDaemon.Power.Screen", "Brightness"),
                )
                .await
            {
                if let Ok(pct) = i32::try_from(&val) {
                    if pct >= 0 {
                        return Some((pct as f64 / 100.0).clamp(0.0, 1.0));
                    }
                }
            }
        }
        if let Ok(proxy) = zbus::Proxy::new(
            conn,
            "org.ringo.Shell",
            "/org/ringo/Shell/Brightness",
            "org.ringo.Shell.Brightness",
        )
        .await
        {
            if let Ok(val) = proxy.call::<_, _, f64>("GetBrightness", &()).await {
                if val.is_finite() {
                    return Some(val.clamp(0.10, 1.0));
                }
            }
        }
    }
    None
}

fn read_wpctl_volume(target: &str) -> AudioEndpoint {
    let Ok(out) = Command::new("wpctl").args(["get-volume", target]).output() else {
        return AudioEndpoint::default();
    };
    if !out.status.success() {
        return AudioEndpoint::default();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let muted = text.contains("[MUTED]");
    let volume = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.75)
        .clamp(0.0, 1.5);
    AudioEndpoint { volume, muted }
}

fn read_dconf_bool(key: &str, default_val: bool) -> bool {
    Command::new("dconf")
        .args(["read", key])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| match s.trim() {
            "true" => true,
            "false" => false,
            _ => default_val,
        })
        .unwrap_or(default_val)
}

fn dconf_user_stamp() -> Option<(Option<SystemTime>, u64)> {
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let meta = fs::metadata(cfg.join("dconf/user")).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn read_show_banners_cached() -> (bool, bool) {
    let stamp = dconf_user_stamp();
    if let Ok(guard) = DCONF_BOOL_CACHE.lock() {
        if guard.stamp.is_some() && guard.stamp == stamp {
            return (guard.show_banners, guard.night_light);
        }
    }
    let show_banners = read_show_banners();
    let night_light = read_night_light();
    if let Ok(mut guard) = DCONF_BOOL_CACHE.lock() {
        guard.stamp = stamp;
        guard.show_banners = show_banners;
        guard.night_light = night_light;
    }
    (show_banners, night_light)
}

fn read_show_banners() -> bool {
    read_dconf_bool("/org/gnome/desktop/notifications/show-banners", true)
}

fn read_night_light() -> bool {
    read_dconf_bool("/org/gnome/settings-daemon/plugins/color/night-light-enabled", false)
}

fn read_proc_stat() -> Option<(u64, u64)> {
    let raw = fs::read_to_string("/proc/stat").ok()?;
    let line = raw.lines().next()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "cpu" {
        return None;
    }
    let vals: Vec<u64> = parts.filter_map(|p| p.parse::<u64>().ok()).collect();
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    let total: u64 = vals.iter().sum();
    Some((total, idle))
}

fn compute_cpu_percent(prev: &mut Option<(u64, u64)>) -> f64 {
    let Some(cur) = read_proc_stat() else {
        return 0.0;
    };
    let pct = if let Some((pt, pi)) = *prev {
        let dt = cur.0.saturating_sub(pt);
        let di = cur.1.saturating_sub(pi);
        if dt > 0 {
            ((dt.saturating_sub(di)) as f64 / dt as f64 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    } else {
        0.0
    };
    *prev = Some(cur);
    pct
}

fn read_meminfo() -> (f64, f64, f64) {
    let Ok(raw) = fs::read_to_string("/proc/meminfo") else {
        return (0.0, 0.0, 0.0);
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    if total_kb == 0 {
        return (0.0, 0.0, 0.0);
    }
    let used_kb = total_kb.saturating_sub(avail_kb);
    let total_gb = total_kb as f64 / (1024.0 * 1024.0);
    let used_gb = used_kb as f64 / (1024.0 * 1024.0);
    let pct = (used_kb as f64 / total_kb as f64 * 100.0).clamp(0.0, 100.0);
    (used_gb, total_gb, pct)
}

fn read_amdgpu_metrics() -> (Option<f64>, Option<f64>) {
    let mut best_busy: Option<f64> = None;
    let mut best_temp: Option<f64> = None;
    if let Ok(rd) = fs::read_dir("/sys/class/drm") {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }
            let dev = entry.path().join("device");
            if let Ok(s) = fs::read_to_string(dev.join("gpu_busy_percent")) {
                if let Ok(v) = s.trim().parse::<f64>() {
                    best_busy = Some(best_busy.map_or(v, |prev| prev.max(v)));
                }
            }
            if let Ok(hw) = fs::read_dir(dev.join("hwmon")) {
                for h in hw.flatten() {
                    if let Ok(s) = fs::read_to_string(h.path().join("temp1_input")) {
                        if let Ok(mc) = s.trim().parse::<f64>() {
                            let c = mc / 1000.0;
                            if c > 0.0 && c < 130.0 {
                                best_temp = Some(best_temp.map_or(c, |prev| prev.max(c)));
                            }
                        }
                    }
                }
            }
        }
    }
    (best_busy, best_temp)
}

/// Resolves the localized Japanese city name and live UTC offset (with true IANA DST rules
/// read from `/etc/zoneinfo` / `TZDIR` TZif binary files) for any IANA timezone name.
pub fn resolve_iana_zone(zone: &str, now_utc: DateTime<Utc>) -> (i32, String) {
    let ja_city = match zone {
        "Asia/Tokyo" => Some("東京"),
        "Asia/Seoul" => Some("ソウル"),
        "Asia/Shanghai" => Some("上海"),
        "Asia/Hong_Kong" => Some("香港"),
        "Asia/Taipei" => Some("台北"),
        "Asia/Singapore" => Some("シンガポール"),
        "Asia/Bangkok" => Some("バンコク"),
        "Asia/Dubai" => Some("ドバイ"),
        "Asia/Kolkata" => Some("ムンバイ"),
        "Europe/London" => Some("ロンドン"),
        "Europe/Paris" => Some("パリ"),
        "Europe/Berlin" => Some("ベルリン"),
        "Europe/Rome" => Some("ローマ"),
        "Europe/Madrid" => Some("マドリード"),
        "Europe/Zurich" => Some("チューリッヒ"),
        "America/New_York" => Some("ニューヨーク"),
        "America/Chicago" => Some("シカゴ"),
        "America/Denver" => Some("デンバー"),
        "America/Los_Angeles" => Some("ロサンゼルス"),
        "America/Toronto" => Some("トロント"),
        "America/Sao_Paulo" => Some("サンパウロ"),
        "Pacific/Honolulu" => Some("ホノルル"),
        "Pacific/Auckland" => Some("オークランド"),
        "Australia/Sydney" => Some("シドニー"),
        "UTC" | "Etc/UTC" => Some("UTC"),
        _ => None,
    };
    let label = ja_city
        .map(ToString::to_string)
        .unwrap_or_else(|| zone.rsplit('/').next().unwrap_or(zone).replace('_', " "));

    let offset_secs = tzif_utc_offset_at(zone, now_utc.timestamp()).unwrap_or_else(|| {
        let hours = match zone {
            "Asia/Tokyo" | "Asia/Seoul" => 9,
            "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Taipei" | "Asia/Singapore" => 8,
            "Asia/Bangkok" => 7,
            "Asia/Dubai" => 4,
            "Europe/London" | "UTC" | "Etc/UTC" => 0,
            "Europe/Paris" | "Europe/Berlin" | "Europe/Rome" | "Europe/Madrid" | "Europe/Zurich" => 1,
            "America/New_York" | "America/Toronto" => -5,
            "America/Chicago" => -6,
            "America/Denver" => -7,
            "America/Los_Angeles" => -8,
            "America/Sao_Paulo" => -3,
            "Pacific/Honolulu" => -10,
            "Pacific/Auckland" => 12,
            "Australia/Sydney" => 10,
            _ => 9,
        };
        hours * 3600
    });
    (offset_secs, label)
}

pub fn format_time_in_zone(zone: &str, now_utc: DateTime<Utc>) -> String {
    let (off_secs, _) = resolve_iana_zone(zone, now_utc);
    if let Some(off) = FixedOffset::east_opt(off_secs) {
        let dt = now_utc.with_timezone(&off);
        format!("{:02}:{:02}", dt.hour(), dt.minute())
    } else {
        "--:--".to_string()
    }
}

/// Thread-safe pure-Rust TZif (RFC 8536 v1/v2/v3) offset lookup for `unix_ts`.
fn tzif_utc_offset_at(zone: &str, unix_ts: i64) -> Option<i32> {
    if zone.is_empty() || zone.contains("..") || zone.starts_with('/') {
        return None;
    }
    if let Some(cached) = TZIF_CACHE
        .lock()
        .ok()
        .and_then(|mut c| c.get(&zone.to_string()).cloned())
    {
        return parse_tzif_offset(&cached, unix_ts);
    }
    let mut dirs = Vec::new();
    if let Ok(tzdir) = std::env::var("TZDIR") {
        if !tzdir.is_empty() {
            dirs.push(PathBuf::from(tzdir));
        }
    }
    dirs.push(PathBuf::from("/etc/zoneinfo"));
    dirs.push(PathBuf::from("/run/current-system/sw/share/zoneinfo"));
    dirs.push(PathBuf::from("/usr/share/zoneinfo"));

    let raw = dirs
        .into_iter()
        .map(|d| d.join(zone))
        .find_map(|p| fs::read(p).ok())?;
    let arc: std::sync::Arc<[u8]> = std::sync::Arc::from(raw);
    let len = arc.len();
    if let Ok(mut cache) = TZIF_CACHE.lock() {
        cache.insert(zone.to_string(), std::sync::Arc::clone(&arc), len);
    }
    parse_tzif_offset(&arc, unix_ts)
}

fn parse_tzif_offset(bytes: &[u8], unix_ts: i64) -> Option<i32> {
    if bytes.len() < 44 || &bytes[0..4] != b"TZif" {
        return None;
    }
    let version = bytes[4];
    let read_u32 = |off: usize| -> Option<usize> {
        let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(arr) as usize)
    };
    let read_i32 = |off: usize| -> Option<i32> {
        let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
        Some(i32::from_be_bytes(arr))
    };
    let read_i64 = |off: usize| -> Option<i64> {
        let arr: [u8; 8] = bytes.get(off..off + 8)?.try_into().ok()?;
        Some(i64::from_be_bytes(arr))
    };

    // Parse v1 header first to compute offset of v2/v3 64-bit block if present.
    let v1_isutcnt = read_u32(20)?;
    let v1_isstdcnt = read_u32(24)?;
    let v1_leapcnt = read_u32(28)?;
    let v1_timecnt = read_u32(32)?;
    let v1_typecnt = read_u32(36)?;
    let v1_charcnt = read_u32(40)?;

    let use_v2 = version == b'2' || version == b'3';
    let (hdr_off, is_64) = if use_v2 {
        let v1_data_len = v1_timecnt * 4
            + v1_timecnt
            + v1_typecnt * 6
            + v1_charcnt
            + v1_leapcnt * 8
            + v1_isstdcnt
            + v1_isutcnt;
        let off = 44 + v1_data_len;
        if bytes.get(off..off + 4) == Some(b"TZif") {
            (off, true)
        } else {
            (0, false)
        }
    } else {
        (0, false)
    };

    let timecnt = read_u32(hdr_off + 32)?;
    let typecnt = read_u32(hdr_off + 36)?;
    if typecnt == 0 {
        return None;
    }
    let data_off = hdr_off + 44;
    let t_size = if is_64 { 8 } else { 4 };
    let times_end = data_off + timecnt * t_size;
    let idx_end = times_end + timecnt;
    let types_off = idx_end;

    // Binary search last transition <= unix_ts.
    let mut chosen_type: usize = 0;
    if timecnt > 0 {
        let mut lo = 0usize;
        let mut hi = timecnt;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let t = if is_64 {
                read_i64(data_off + mid * 8)?
            } else {
                read_i32(data_off + mid * 4)? as i64
            };
            if t <= unix_ts {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 {
            chosen_type = *bytes.get(times_end + lo - 1)? as usize;
        }
    }
    if chosen_type >= typecnt {
        chosen_type = 0;
    }
    read_i32(types_off + chosen_type * 6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn resolves_japanese_city_labels_and_dst_aware_offsets() {
        // Winter timestamp: 2026-01-15 12:00:00 UTC
        let winter = Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap();
        let (tokyo_off, tokyo_lbl) = resolve_iana_zone("Asia/Tokyo", winter);
        assert_eq!(tokyo_off, 9 * 3600);
        assert_eq!(tokyo_lbl, "東京");

        let (hk_off, hk_lbl) = resolve_iana_zone("Asia/Hong_Kong", winter);
        assert_eq!(hk_off, 8 * 3600);
        assert_eq!(hk_lbl, "香港");

        let (lon_off, lon_lbl) = resolve_iana_zone("Europe/London", winter);
        assert_eq!(lon_off, 0);
        assert_eq!(lon_lbl, "ロンドン");

        let (ny_off, ny_lbl) = resolve_iana_zone("America/New_York", winter);
        assert_eq!(ny_off, -5 * 3600);
        assert_eq!(ny_lbl, "ニューヨーク");

        // Summer timestamp: 2026-07-15 12:00:00 UTC (if zoneinfo is installed, London=+1h, NY=-4h)
        if tzif_utc_offset_at("Europe/London", winter.timestamp()).is_some() {
            let summer = Utc.with_ymd_and_hms(2026, 7, 15, 12, 0, 0).unwrap();
            assert_eq!(resolve_iana_zone("Europe/London", summer).0, 3600);
            assert_eq!(resolve_iana_zone("America/New_York", summer).0, -4 * 3600);
        }
    }

    #[test]
    fn parses_wpctl_status_sink_source_and_mic() {
        let sample = "\
PipeWire 'pipewire-0' [1.6.12]
Audio
 ├─ Devices:
 │      54. AT-SP105                            [alsa]
 │
 ├─ Sinks:
 │      53. Navi 31 HDMI/DP Audio [vol: 0.40]
 │  *   65. AT-SP105 アナログステレオ   [vol: 0.35]
 │
 ├─ Sources:
 │      66. AT-SP105 モノ                     [vol: 0.50 MUTED]
 │
 ├─ Filters:
 │    - echo-cancel-2893-31
 │  *   39. echo_cancel_source                  [Audio/Source]
 │
 └─ Streams:
        80. capture  [active] input_FL

Video
 ├─ Devices:
";
        let (mic, sink, source) = parse_wpctl_status(sample);
        assert!(mic);
        assert_eq!(
            sink,
            Some(AudioEndpoint {
                volume: 0.35,
                muted: false
            })
        );
        assert_eq!(source, None);

        let muted_sample = "\
Audio
 ├─ Sinks:
 │  *   65. Speakers   [vol: 0.50 MUTED]
 ├─ Sources:
 │  *   66. Mic        [vol: 0.80]
 └─ Streams:
";
        let (mic2, sink2, src2) = parse_wpctl_status(muted_sample);
        assert!(!mic2);
        assert_eq!(
            sink2,
            Some(AudioEndpoint {
                volume: 0.50,
                muted: true
            })
        );
        assert_eq!(
            src2,
            Some(AudioEndpoint {
                volume: 0.80,
                muted: false
            })
        );
    }

    #[test]
    fn sanitizes_app_scope_unit_names() {
        assert_eq!(
            sanitize_scope_unit_name("/run/current-system/sw/bin/files-rs", 12, 3),
            "app-ringo-files-rs-12-3.scope"
        );
        assert_eq!(
            sanitize_scope_unit_name("my app!.desktop", 7, 8),
            "app-ringo-my-app-7-8.scope"
        );
        assert_eq!(
            sanitize_scope_unit_name("...", 1, 2),
            "app-ringo-app-1-2.scope"
        );
    }
}
