//! Bare-metal DRM/KMS/libseat/libinput multi-GPU backend with real `DrmCompositor`
//! modeset, VBlank page-flip loop, primary GPU `DmabufGlobal`, and VFIO-safe GPU hot-unplug.
//!
//! Target hardware: dual Radeon RX 7800 XT (`pci-0000:06:00.0` primary display GPU +
//! `pci-0000:0b:00.0` dynamically unbound/rebound for Win11 VM VFIO passthrough).

use ringo_ipc::{
    match_monitors_config, parse_monitors_xml, AppearanceMode, ConnectedMonitorInfo,
    FramePacingController, MonitorConfig, MonitorTransform,
};
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::Fourcc;
use smithay::backend::drm::compositor::{DrmCompositor, FrameFlags};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata as EventMetadata, DrmEventTime as DrmTime,
    DrmNode, NodeType, VrrSupport,
};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{Color32F, ImportDma};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent};
use smithay::desktop::utils::OutputPresentationFeedback;
use smithay::output::{Mode as WlMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::drm::control::{connector, crtc, property, Device as ControlDevice};
use smithay::reexports::input::Libinput;
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Clock, DeviceFd, Logical, Monotonic, Point, Rectangle, Transform};
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder};
use smithay::wayland::drm_syncobj::{supports_syncobj_eventfd, DrmSyncobjState};
use smithay::wayland::presentation::Refresh;
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::input::process_input_event;
use crate::protocols::screencopy::{fulfill_drm_screencopies, fulfill_drm_screenshots};
use crate::render::{compose_output_elements, GpuWallpaperCache, RingoShaders, SceneBufferCache};
use crate::state::RingoState;

const DRM_MODE_LINK_STATUS_GOOD: u64 = 0;
const DRM_MODE_LINK_STATUS_BAD: u64 = 1;
const MAX_CONNECTOR_RETRIES: u8 = 20;

type RingoDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;

struct OutputRenderState {
    #[allow(dead_code)]
    connector: connector::Handle,
    output: Output,
    output_name: String,
    compositor: RingoDrmCompositor,
    available_drm_modes: Vec<smithay::reexports::drm::control::Mode>,
    dmabuf_feedback: Option<DmabufFeedback>,
    vrr_supported: bool,
    vrr_active: bool,
    waiting_vblank: bool,
    vblank_since: Option<Instant>,
    pending_redraw: bool,
    needs_modeset_commit: bool,
    next_retry_at: Option<Instant>,
    last_frame_cb_at: Instant,
    deferred_frame_cb_at: Option<Instant>,
    in_flight_frame_callbacks: Vec<WlCallback>,
    deferred_frame_callbacks: Vec<WlCallback>,
    pacing: FramePacingController,
    next_submit_at: Option<Instant>,
    last_submit_at: Option<Instant>,
    scene_cache: SceneBufferCache,
}

/// Computes the minimum frame-callback pacing interval used when an output renders an empty
/// damage set or retries after a skipped frame, matching the output's real refresh rate
/// (e.g. ~6.94 ms at 144 Hz) while avoiding 0ms busy loops.
pub(crate) fn output_frame_pacing_duration(out: &Output) -> Duration {
    let refresh_mhz = out.current_mode().map(|m| m.refresh).unwrap_or(60_000).max(1_000) as u64;
    let period = Duration::from_nanos(1_000_000_000_000 / refresh_mhz);
    period.clamp(Duration::from_millis(2), Duration::from_millis(100))
}

/// Returns `None` if enough pacing time has elapsed to emit callbacks now, or `Some(due)`
/// indicating when deferred callbacks should next be flushed.
pub(crate) fn schedule_or_fire_frame_callback(
    last_sent: Instant,
    now: Instant,
    pacing: Duration,
) -> Option<Instant> {
    let due = last_sent + pacing;
    if now >= due {
        None
    } else {
        Some(due)
    }
}

fn pace_or_defer_frame_callbacks(
    ors: &mut OutputRenderState,
    state: &RingoState,
    new_callbacks: Vec<WlCallback>,
) {
    ors.deferred_frame_callbacks.extend(new_callbacks);
    let now = Instant::now();
    let pacing = output_frame_pacing_duration(&ors.output);
    match schedule_or_fire_frame_callback(ors.last_frame_cb_at, now, pacing) {
        None => {
            ors.last_frame_cb_at = now;
            ors.deferred_frame_cb_at = None;
            let cbs = std::mem::take(&mut ors.deferred_frame_callbacks);
            state.finish_frame_callbacks(cbs);
            state.send_throttled_frame_callbacks_for_output(&ors.output);
        }
        Some(due) => {
            ors.deferred_frame_cb_at = Some(match ors.deferred_frame_cb_at {
                Some(prev) => prev.min(due),
                None => due,
            });
        }
    }
}

struct GpuDeviceState {
    node: DrmNode,
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    renderer: GlesRenderer,
    shaders: RingoShaders,
    wallpaper_tex: GpuWallpaperCache,
    scanner: DrmScanner,
    crtcs: HashMap<crtc::Handle, OutputRenderState>,
    output_names: HashMap<connector::Handle, (crtc::Handle, String)>,
    connected_edids: HashMap<connector::Handle, ConnectedMonitorInfo>,
    pending_connectors: HashMap<connector::Handle, (Option<crtc::Handle>, u8, Instant)>,
    is_primary: bool,
}

fn map_transform(t: MonitorTransform) -> Transform {
    match t {
        MonitorTransform::Normal => Transform::Normal,
        MonitorTransform::Rotate90 => Transform::_90,
        MonitorTransform::Rotate180 => Transform::_180,
        MonitorTransform::Rotate270 => Transform::_270,
        MonitorTransform::Flipped => Transform::Flipped,
        MonitorTransform::Flipped90 => Transform::Flipped90,
        MonitorTransform::Flipped180 => Transform::Flipped180,
        MonitorTransform::Flipped270 => Transform::Flipped270,
    }
}

fn load_saved_monitor_configs() -> Vec<MonitorConfig> {
    let Some(path) = ringo_ipc::monitors_xml_path() else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| parse_monitors_xml(&raw).ok())
        .unwrap_or_default()
}

/// Reads basic EDID identity (vendor PNP ID, monitor name, serial) from a DRM connector's EDID blob.
fn read_connector_edid(drm: &DrmDevice, conn: connector::Handle) -> (String, String, String) {
    let mut make = "Unknown".to_string();
    let mut model = "Unknown".to_string();
    let mut serial = String::new();

    let Ok(props) = drm.get_properties(conn) else {
        return (make, model, serial);
    };
    let (ids, vals) = props.as_props_and_values();
    for (&prop_id, &val) in ids.iter().zip(vals.iter()) {
        let Ok(info) = drm.get_property(prop_id) else {
            continue;
        };
        if info.name().to_str() != Ok("EDID") {
            continue;
        }
        let Ok(blob) = drm.get_property_blob(val) else {
            continue;
        };
        if blob.len() < 128 {
            continue;
        }
        let mfg = u16::from_be_bytes([blob[8], blob[9]]);
        let c1 = (((mfg >> 10) & 0x1f) as u8).saturating_add(b'@') as char;
        let c2 = (((mfg >> 5) & 0x1f) as u8).saturating_add(b'@') as char;
        let c3 = ((mfg & 0x1f) as u8).saturating_add(b'@') as char;
        if c1.is_ascii_uppercase() && c2.is_ascii_uppercase() && c3.is_ascii_uppercase() {
            make = format!("{c1}{c2}{c3}");
        }
        let serial_num = u32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);
        if serial_num != 0 {
            serial = format!("0x{serial_num:08x}");
        }
        for offset in [54usize, 72, 90, 108] {
            let d = &blob[offset..offset + 18];
            if d[0] == 0 && d[1] == 0 && d[2] == 0 {
                let text = String::from_utf8_lossy(&d[5..18]).trim().to_string();
                match d[3] {
                    0xFC if !text.is_empty() => model = text,
                    0xFF if !text.is_empty() => serial = text,
                    _ => {}
                }
            }
        }
        break;
    }
    (make, model, serial)
}

/// Returns true if udev explicitly tagged this DRM card to be ignored by the compositor
/// (e.g. `TAG+="mutter-device-ignore"` on secondary VFIO passthrough GPU `0000:0b:00.0`).
fn gpu_is_udev_ignored(path: &Path) -> bool {
    let Some(card) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let sys_path = format!("/sys/class/drm/{card}");
    let Ok(dev) = udev::Device::from_syspath(Path::new(&sys_path)) else {
        return false;
    };
    dev.property_value("TAGS")
        .and_then(|v| v.to_str())
        .is_some_and(|tags| {
            tags.split(':')
                .any(|t| t == "mutter-device-ignore" || t == "ringo-device-ignore")
        })
}

/// Returns true if any non-Writeback DRM connector on this card reports `connected`.
fn gpu_has_connected_display(path: &Path) -> bool {
    let Some(card) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let prefix = format!("{card}-");
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(&prefix) || name_str.contains("Writeback") {
            continue;
        }
        let status_path = entry.path().join("status");
        if let Ok(status) = std::fs::read_to_string(status_path) {
            if status.trim() == "connected" {
                return true;
            }
        }
    }
    false
}

pub fn run_udev(
    event_loop: &mut EventLoop<'static, RingoState>,
    _display: DisplayHandle,
    state: &mut RingoState,
) -> Result<(), String> {
    let (mut session, notifier) = LibSeatSession::new()
        .map_err(|e| format!("failed to open libseat session: {e}"))?;
    let seat_name = session.seat();
    tracing::info!("opened libseat session on seat '{seat_name}'");

    let primary_path = primary_gpu(&seat_name)
        .ok()
        .flatten()
        .or_else(|| all_gpus(&seat_name).ok().and_then(|v| v.into_iter().next()));
    let saved_configs = load_saved_monitor_configs();

    // Initialize libinput backend.
    let mut libinput_ctx = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(
        session.clone().into(),
    );
    libinput_ctx
        .udev_assign_seat(&seat_name)
        .map_err(|_| "failed to assign seat to libinput".to_string())?;
    let libinput_backend = LibinputInputBackend::new(libinput_ctx.clone());
    event_loop
        .handle()
        .insert_source(libinput_backend, |event, _, state| {
            match &event {
                smithay::backend::input::InputEvent::DeviceAdded { device } => {
                    state.register_libinput_device(device.clone());
                }
                smithay::backend::input::InputEvent::DeviceRemoved { device } => {
                    state.unregister_libinput_device(device);
                }
                _ => {}
            }
            process_input_event(state, event);
        })
        .map_err(|e| format!("failed to register libinput source: {e}"))?;

    // Channel bridging DrmNotifier VBlank events + hardware timestamps back to our main loop.
    let (drm_tx, drm_rx) = mpsc::channel::<(DrmNode, DrmEvent, Option<EventMetadata>)>();
    let mut gpus: HashMap<DrmNode, GpuDeviceState> = HashMap::new();
    let mut initial_gpus = all_gpus(&seat_name).unwrap_or_default();
    // Always open primary (`boot_vga=1`) GPU first so display outputs & DMA-BUF come up on it.
    initial_gpus.sort_by_key(|p| {
        if primary_path.as_ref().is_some_and(|prim| prim == p) {
            0
        } else {
            1
        }
    });
    let handle = event_loop.handle();

    for path in &initial_gpus {
        let is_primary = primary_path.as_ref().is_some_and(|p| p == path);
        if !is_primary && (gpu_is_udev_ignored(path) || !gpu_has_connected_display(path)) {
            tracing::info!(
                "skipping secondary GPU {} (VFIO-safe: ignored or no connected displays)",
                path.display()
            );
            continue;
        }
        match open_gpu(&mut session, path, is_primary, state, &saved_configs, &handle, &drm_tx) {
            Ok((node, gpu)) => {
                gpus.insert(node, gpu);
                tracing::info!("initialized GPU {} (primary={is_primary})", path.display());
            }
            Err(err) => {
                tracing::warn!("skipping GPU {}: {err}", path.display());
            }
        }
    }

    // Fallback: if nothing opened (e.g. headless/unusual primary flag), try every GPU.
    if gpus.is_empty() {
        for path in &initial_gpus {
            let is_primary = primary_path.as_ref().is_some_and(|p| p == path);
            match open_gpu(&mut session, path, is_primary, state, &saved_configs, &handle, &drm_tx) {
                Ok((node, gpu)) => {
                    gpus.insert(node, gpu);
                    tracing::info!("initialized fallback GPU {} (primary={is_primary})", path.display());
                }
                Err(err) => {
                    tracing::warn!("skipping fallback GPU {}: {err}", path.display());
                }
            }
        }
    }

    if gpus.is_empty() {
        return Err("no usable DRM GPU devices found".to_string());
    }

    // Watch udev for connector hotplug & secondary GPU VFIO unbind/rebind.
    let udev_backend = UdevBackend::new(&seat_name)
        .map_err(|e| format!("failed to initialize udev backend: {e}"))?;
    let (session_tx, session_rx) = mpsc::channel::<SessionEvent>();
    let mut libinput_for_session = libinput_ctx;
    handle
        .insert_source(notifier, move |event, _, state| match event {
            SessionEvent::PauseSession => {
                libinput_for_session.suspend();
                let _ = session_tx.send(SessionEvent::PauseSession);
                tracing::info!("session paused (VT switched away)");
            }
            SessionEvent::ActivateSession => {
                if let Err(err) = libinput_for_session.resume() {
                    tracing::warn!("libinput resume failed: {err:?}");
                }
                state.reapply_libinput_settings();
                let _ = session_tx.send(SessionEvent::ActivateSession);
                state.needs_redraw = true;
                tracing::info!("session resumed");
            }
        })
        .map_err(|e| format!("failed to register libseat notifier: {e}"))?;

    let (udev_tx, udev_rx) = mpsc::channel::<UdevEvent>();
    handle
        .insert_source(udev_backend, move |event, _, _| {
            let _ = udev_tx.send(event);
        })
        .map_err(|e| format!("failed to register udev source: {e}"))?;

    // Kick off initial KMS modeset frame on all connected outputs.
    for gpu in gpus.values_mut() {
        render_gpu_outputs(gpu, state, true);
    }

    // Wait briefly (up to 1500ms) for rootless XWayland to report its DISPLAY before exporting
    // the session environment and notifying systemd READY=1, so XDG autostart apps (fcitx5)
    // inherit both WAYLAND_DISPLAY and DISPLAY immediately.
    let xwl_deadline = std::time::Instant::now() + Duration::from_millis(1500);
    while state.xdisplay.is_none() && std::time::Instant::now() < xwl_deadline {
        let _ = state.display_handle.flush_clients();
        if event_loop.dispatch(Duration::from_millis(20), state).is_err() {
            break;
        }
    }
    let x11_disp = state.xdisplay.map(|d| format!(":{d}"));
    crate::session::export_session_environment(&state.socket_name, x11_disp.as_deref());
    state.session_env_exported = true;
    crate::session::sd_notify("READY=1");
    if let Some(sup) = &mut state.ui_supervisor {
        sup.spawn_if_needed();
    }

    loop {
        if state.should_quit {
            break;
        }
        if let Some(vt) = state.vt_switch_request.take() {
            if let Err(err) = session.change_vt(vt) {
                tracing::warn!("VT switch to {vt} failed: {err}");
            }
        }

        // Handle VT pause / resume cleanly on all active DRM devices so switching back from
        // another VT re-acquires DRM master and restores CRTC modes without stalling.
        let mut session_resumed = false;
        while let Ok(se) = session_rx.try_recv() {
            match se {
                SessionEvent::PauseSession => {
                    for gpu in gpus.values_mut() {
                        gpu.drm.pause();
                    }
                }
                SessionEvent::ActivateSession => {
                    for gpu in gpus.values_mut() {
                        if let Err(err) = gpu.drm.activate(false) {
                            tracing::warn!("drm.activate failed on {}: {err}", gpu.node);
                        }
                        for ors in gpu.crtcs.values_mut() {
                            let _ = ors.compositor.reset_state();
                            ors.compositor.reset_buffers();
                            ors.waiting_vblank = false;
                            ors.vblank_since = None;
                            ors.next_retry_at = None;
                            ors.next_submit_at = None;
                            ors.last_submit_at = None;
                            ors.pending_redraw = true;
                            ors.needs_modeset_commit = true;
                            ors.deferred_frame_cb_at = None;
                            state.finish_frame_callbacks(std::mem::take(&mut ors.in_flight_frame_callbacks));
                            state.finish_frame_callbacks(std::mem::take(&mut ors.deferred_frame_callbacks));
                        }
                    }
                    session_resumed = true;
                }
            }
        }
        if session_resumed {
            for gpu in gpus.values_mut() {
                render_gpu_outputs(gpu, state, true);
            }
        }

        // Drain VBlank events so waiting CRTCs complete wp_presentation & queue the next frame.
        let mut any_vblank = false;
        while let Ok((node, evt, metadata)) = drm_rx.try_recv() {
            if let Some(gpu) = gpus.get_mut(&node) {
                match evt {
                    DrmEvent::VBlank(crtc_h) => {
                        any_vblank = true;
                        if let Some(ors) = gpu.crtcs.get_mut(&crtc_h) {
                            let submitted_fb = ors
                                .compositor
                                .frame_submitted()
                                .ok()
                                .flatten()
                                .flatten();
                            ors.waiting_vblank = false;
                            ors.vblank_since = None;
                            ors.next_retry_at = None;
                            ors.next_submit_at = None;
                            let vb_refresh_mhz = ors
                                .output
                                .current_mode()
                                .map(|m| m.refresh.max(1_000) as u64)
                                .unwrap_or(60_000);
                            let wall_now = Instant::now();
                            let vblank_now = if let Some(DrmTime::Monotonic(hw_dur)) =
                                metadata.as_ref().map(|m| m.time)
                            {
                                let clock_now = Duration::from(Clock::<Monotonic>::new().now());
                                let skew = clock_now
                                    .checked_sub(hw_dur)
                                    .filter(|&d| d < Duration::from_millis(50))
                                    .unwrap_or(Duration::ZERO);
                                wall_now.checked_sub(skew).unwrap_or(wall_now)
                            } else {
                                wall_now
                            };
                            ors.pacing.record_vblank_completion(
                                vblank_now,
                                1_000_000_000_000 / vb_refresh_mhz,
                                ors.last_submit_at.take(),
                            );

                            if let Some(mut pres_fb) = submitted_fb {
                                let refresh_mhz = ors
                                    .output
                                    .current_mode()
                                    .map(|m| m.refresh.max(1) as u64)
                                    .unwrap_or(60_000);
                                let refresh = Refresh::fixed(Duration::from_nanos(
                                    1_000_000_000_000 / refresh_mhz,
                                ));
                                let seq = metadata.map(|m| m.sequence as u64).unwrap_or(0);
                                let mut flags = wp_presentation_feedback::Kind::Vsync
                                    | wp_presentation_feedback::Kind::HwCompletion;
                                let ts = match metadata.map(|m| m.time) {
                                    Some(DrmTime::Monotonic(dur)) => {
                                        flags |= wp_presentation_feedback::Kind::HwClock;
                                        dur
                                    }
                                    _ => {
                                        let now: smithay::utils::Time<Monotonic> =
                                            Clock::<Monotonic>::new().now();
                                        Duration::from(now)
                                    }
                                };
                                pres_fb.presented::<_, Monotonic>(ts, refresh, seq, flags);
                            }

                            let mut cbs = std::mem::take(&mut ors.in_flight_frame_callbacks);
                            cbs.extend(std::mem::take(&mut ors.deferred_frame_callbacks));
                            state.finish_frame_callbacks(cbs);
                            state.send_throttled_frame_callbacks_for_output(&ors.output);
                            ors.last_frame_cb_at = Instant::now();
                            ors.deferred_frame_cb_at = None;
                        }
                    }
                    DrmEvent::Error(err) => {
                        tracing::warn!("DRM event error on {node}: {err}");
                        for ors in gpu.crtcs.values_mut() {
                            if ors.waiting_vblank {
                                let _ = ors.compositor.reset_state();
                                ors.compositor.reset_buffers();
                                ors.waiting_vblank = false;
                                ors.vblank_since = None;
                                ors.next_retry_at = None;
                                ors.last_submit_at = None;
                                ors.pending_redraw = true;
                                ors.needs_modeset_commit = true;
                                ors.deferred_frame_cb_at = None;
                                state.finish_frame_callbacks(std::mem::take(&mut ors.in_flight_frame_callbacks));
                                state.finish_frame_callbacks(std::mem::take(&mut ors.deferred_frame_callbacks));
                            }
                        }
                        state.needs_redraw = true;
                    }
                }
            }
        }
        if any_vblank {
            let _ = state.display_handle.flush_clients();
        }

        // Flush any deferred frame callbacks whose empty-frame pacing interval has elapsed.
        let cb_now = Instant::now();
        let mut fired_deferred = false;
        for gpu in gpus.values_mut() {
            for ors in gpu.crtcs.values_mut() {
                if ors.deferred_frame_cb_at.is_some_and(|due| cb_now >= due) {
                    ors.deferred_frame_cb_at = None;
                    ors.last_frame_cb_at = cb_now;
                    let cbs = std::mem::take(&mut ors.deferred_frame_callbacks);
                    state.finish_frame_callbacks(cbs);
                    state.send_throttled_frame_callbacks_for_output(&ors.output);
                    fired_deferred = true;
                }
            }
        }
        if fired_deferred {
            let _ = state.display_handle.flush_clients();
        }

        // Process udev hotplug & secondary GPU VFIO removal/addition without crashing.
        while let Ok(evt) = udev_rx.try_recv() {
            match evt {
                UdevEvent::Added { device_id, path } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        if !gpus.contains_key(&node) && node.ty() == NodeType::Primary {
                            if gpu_is_udev_ignored(&path) || !gpu_has_connected_display(&path) {
                                tracing::info!(
                                    "ignoring hot-added GPU {} (VFIO-safe: ignored or no connected displays)",
                                    path.display()
                                );
                                continue;
                            }
                            tracing::info!("GPU hot-added: {} ({node})", path.display());
                            let latest_configs = load_saved_monitor_configs();
                            if let Ok((n, mut gpu)) = open_gpu(
                                &mut session,
                                &path,
                                false,
                                state,
                                &latest_configs,
                                &handle,
                                &drm_tx,
                            ) {
                                render_gpu_outputs(&mut gpu, state, true);
                                gpus.insert(n, gpu);
                            }
                        }
                    }
                }
                UdevEvent::Changed { device_id } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        if let Some(gpu) = gpus.get_mut(&node) {
                            for ors in gpu.crtcs.values_mut() {
                                if ors.next_retry_at.is_some() {
                                    let _ = ors.compositor.reset_state();
                                    ors.compositor.reset_buffers();
                                    ors.next_retry_at = None;
                                    ors.pending_redraw = true;
                                    ors.needs_modeset_commit = true;
                                }
                            }
                            let latest_configs = load_saved_monitor_configs();
                            scan_connectors(gpu, state, &latest_configs, true);
                            render_gpu_outputs(gpu, state, false);
                        }
                    }
                }
                UdevEvent::Removed { device_id } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        if let Some(gpu) = gpus.remove(&node) {
                            for (_, name) in gpu.output_names.values() {
                                state.remove_output_by_name(name);
                            }
                            tracing::info!(
                                "GPU {} cleanly detached (VFIO-safe, primary={})",
                                node,
                                gpu.is_primary
                            );
                        }
                    }
                }
            }
        }

        let retry_now = Instant::now();
        if gpus
            .values()
            .any(|g| g.pending_connectors.values().any(|(_, _, at)| retry_now >= *at))
        {
            let latest_configs = load_saved_monitor_configs();
            for gpu in gpus.values_mut() {
                if gpu.pending_connectors.values().any(|(_, _, at)| retry_now >= *at) {
                    scan_connectors(gpu, state, &latest_configs, false);
                }
            }
        }

        state.tick();
        state.poll_ipc_clients();
        for (out_name, target_mode) in std::mem::take(&mut state.pending_drm_mode_changes) {
            let target_hz = target_mode.refresh;
            let mut applied = false;
            for gpu in gpus.values_mut() {
                for ors in gpu.crtcs.values_mut() {
                    if ors.output_name == out_name {
                        if let Some(drm_mode) = ors
                            .available_drm_modes
                            .iter()
                            .filter(|m| WlMode::from(**m).size == target_mode.size)
                            .min_by_key(|m| WlMode::from(**m).refresh.abs_diff(target_hz))
                            .copied()
                        {
                            match ors.compositor.use_mode(drm_mode) {
                                Ok(()) => {
                                    ors.pending_redraw = true;
                                    ors.needs_modeset_commit = true;
                                    ors.next_submit_at = None;
                                    ors.pacing.set_refresh_ns(
                                        1_000_000_000_000 / (target_hz.max(1_000) as u64),
                                    );
                                    applied = true;
                                    tracing::info!(
                                        "applied DRM mode {}x{}@{:.3} on {out_name}",
                                        target_mode.size.w,
                                        target_mode.size.h,
                                        target_hz as f64 / 1000.0
                                    );
                                }
                                Err(err) => {
                                    tracing::warn!("DrmCompositor::use_mode failed on {out_name}: {err}");
                                }
                            }
                        } else {
                            tracing::warn!(
                                "no matching DRM mode {}x{}@{:.3} found on {out_name}",
                                target_mode.size.w,
                                target_mode.size.h,
                                target_hz as f64 / 1000.0
                            );
                        }
                    }
                }
            }
            if !applied {
                state.needs_redraw = true;
            }
        }

        let anim_dirty = state.animations.dirty_outputs();
        let dirty_all = state.needs_redraw
            || matches!(anim_dirty, crate::render::animations::AnimDirtyOutputs::All);
        let dirty_outputs = if dirty_all {
            state.needs_redraw = false;
            state.dirty_outputs.clear();
            std::collections::HashSet::new()
        } else {
            let mut merged = std::mem::take(&mut state.dirty_outputs);
            if let crate::render::animations::AnimDirtyOutputs::Specific(outs) = anim_dirty {
                merged.extend(outs);
            }
            merged
        };
        if dirty_all || !dirty_outputs.is_empty() {
            for gpu in gpus.values_mut() {
                for ors in gpu.crtcs.values_mut() {
                    if dirty_all || dirty_outputs.contains(&ors.output_name) {
                        ors.pending_redraw = true;
                    }
                }
            }
        }
        // Flush pending input/pointer/axis events to Wayland clients immediately before GPU compositing.
        let _ = state.display_handle.flush_clients();
        for gpu in gpus.values_mut() {
            render_gpu_outputs(gpu, state, false);
        }
        let max_overrun = gpus
            .values()
            .flat_map(|g| g.crtcs.values())
            .map(|o| o.pacing.overrun_ratio())
            .fold(0.0_f32, f32::max);
        state.update_pressure_level(max_overrun);

        let _ = state.display_handle.flush_clients();
        let now = Instant::now();
        let mut earliest_deadline = state.next_housekeeping_deadline(now);
        let mut consider_deadline = |d: Instant| {
            earliest_deadline = Some(match earliest_deadline {
                Some(prev) => prev.min(d),
                None => d,
            });
        };
        for gpu in gpus.values() {
            for &(_, _, at) in gpu.pending_connectors.values() {
                consider_deadline(at);
            }
            for o in gpu.crtcs.values() {
                if let Some(d) = o.next_submit_at {
                    consider_deadline(d);
                }
                if let Some(d) = o.deferred_frame_cb_at {
                    consider_deadline(d);
                }
                if let Some(d) = o.next_retry_at {
                    consider_deadline(d);
                }
                if o.waiting_vblank {
                    if let Some(since) = o.vblank_since {
                        consider_deadline(since + Duration::from_secs(2));
                    }
                }
            }
        }
        let dispatch_timeout = match earliest_deadline {
            Some(due) if due <= now => Duration::ZERO,
            Some(due) => due.saturating_duration_since(now).max(Duration::from_micros(250)).min(Duration::from_secs(5)),
            None => Duration::from_secs(5),
        };
        event_loop
            .dispatch(dispatch_timeout, state)
            .map_err(|e| format!("udev event loop error: {e}"))?;
    }

    state.flush_pending_brightness_save();
    Ok(())
}

fn render_gpu_outputs(gpu: &mut GpuDeviceState, state: &mut RingoState, force: bool) {
    let bg = if state.glass_config.appearance == AppearanceMode::Dark {
        Color32F::new(0.08, 0.09, 0.12, 1.0)
    } else {
        Color32F::new(0.92, 0.93, 0.95, 1.0)
    };

    for ors in gpu.crtcs.values_mut() {
        if ors.waiting_vblank
            && ors
                .vblank_since
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
        {
            tracing::warn!(
                "VBlank watchdog expired on {}, resetting DRM compositor state",
                ors.output_name
            );
            let _ = ors.compositor.reset_state();
            ors.compositor.reset_buffers();
            ors.waiting_vblank = false;
            ors.vblank_since = None;
            ors.next_retry_at = None;
            ors.last_submit_at = None;
            ors.pending_redraw = true;
            ors.needs_modeset_commit = true;
            ors.deferred_frame_cb_at = None;
            state.finish_frame_callbacks(std::mem::take(&mut ors.in_flight_frame_callbacks));
            state.finish_frame_callbacks(std::mem::take(&mut ors.deferred_frame_callbacks));
        }

        let force_this = force || ors.needs_modeset_commit;
        if ors.waiting_vblank {
            if force_this {
                ors.pending_redraw = true;
            }
            continue;
        }
        if ors.next_retry_at.is_some_and(|t| Instant::now() < t) {
            continue;
        }
        if !force_this && !ors.pending_redraw {
            ors.next_submit_at = None;
            continue;
        }

        // Enable seamless VRR (no modeset) while this output displays an effective fullscreen window.
        let has_effective_fs = state.output_has_effective_fullscreen(&ors.output_name);
        if ors.vrr_supported {
            let want_vrr = has_effective_fs;
            if want_vrr != ors.vrr_active && ors.compositor.use_vrr(want_vrr).is_ok() {
                ors.vrr_active = want_vrr;
                tracing::debug!("VRR set to {want_vrr} on {}", ors.output_name);
            }
        }

        let has_active_game_or_vm = state.output_has_active_game_or_vm(&ors.output_name);
        let bypass_pacing =
            should_bypass_frame_pacing(has_effective_fs, ors.vrr_active, has_active_game_or_vm);
        if !force_this && !bypass_pacing {
            if let Some(deadline) = ors.pacing.submit_deadline(Instant::now()) {
                ors.next_submit_at = Some(deadline);
                continue;
            }
        }
        ors.next_submit_at = None;
        ors.pending_redraw = false;

        let render_start = Instant::now();
        let elements = compose_output_elements(
            state,
            &mut gpu.renderer,
            &gpu.shaders,
            &ors.output,
            &mut ors.scene_cache,
            &mut gpu.wallpaper_tex,
        );
        match ors.compositor.render_frame(&mut gpu.renderer, &elements, bg, FrameFlags::DEFAULT) {
            Ok(res) => {
                ors.pacing.record_render_duration(render_start.elapsed());
                // Fulfill any pending GPU screencopy & screenshot requests for this output before queueing.
                if !state.pending_screencopies.is_empty() {
                    fulfill_drm_screencopies(
                        &mut state.pending_screencopies,
                        &ors.output,
                        &mut gpu.renderer,
                        &res,
                        &elements,
                    );
                }
                if !state.pending_screenshots.is_empty() {
                    fulfill_drm_screenshots(state, &ors.output, &mut gpu.renderer, &res);
                }
                let pres_fb = state.post_render_output(
                    &ors.output,
                    &res.states,
                    ors.dmabuf_feedback.as_ref(),
                );
                let mut frame_cbs = std::mem::take(&mut ors.deferred_frame_callbacks);
                frame_cbs.extend(state.take_rendered_frame_callbacks_for_output(&ors.output));
                if !res.is_empty || force_this {
                    match ors.compositor.queue_frame(Some(pres_fb)) {
                        Ok(()) => {
                            let now_sub = Instant::now();
                            ors.waiting_vblank = true;
                            ors.vblank_since = Some(now_sub);
                            ors.last_submit_at = Some(now_sub);
                            ors.needs_modeset_commit = false;
                            ors.next_retry_at = None;
                            ors.in_flight_frame_callbacks.extend(frame_cbs);
                        }
                        Err(err) => {
                            tracing::warn!("queue_frame skipped on {}: {err}", ors.output_name);
                            ors.pending_redraw = true;
                            ors.needs_modeset_commit = true;
                            ors.next_retry_at = Some(Instant::now() + Duration::from_millis(120));
                            pace_or_defer_frame_callbacks(ors, state, frame_cbs);
                        }
                    }
                } else {
                    drop(pres_fb);
                    ors.needs_modeset_commit = false;
                    pace_or_defer_frame_callbacks(ors, state, frame_cbs);
                }
            }
            Err(err) => {
                tracing::warn!("render_frame failed on {}: {err}", ors.output_name);
                ors.pending_redraw = true;
                ors.next_retry_at = Some(Instant::now() + Duration::from_millis(120));
                let frame_cbs = state.take_rendered_frame_callbacks_for_output(&ors.output);
                pace_or_defer_frame_callbacks(ors, state, frame_cbs);
            }
        }
    }
}

fn open_gpu(
    session: &mut LibSeatSession,
    path: &Path,
    is_primary: bool,
    state: &mut RingoState,
    saved_configs: &[MonitorConfig],
    handle: &smithay::reexports::calloop::LoopHandle<'static, RingoState>,
    drm_tx: &mpsc::Sender<(DrmNode, DrmEvent, Option<EventMetadata>)>,
) -> Result<(DrmNode, GpuDeviceState), String> {
    let fd = session
        .open(path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)
        .map_err(|e| format!("session.open failed: {e}"))?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (drm, notifier) = DrmDevice::new(drm_fd.clone(), false)
        .map_err(|e| format!("DrmDevice::new failed: {e}"))?;
    let gbm = GbmDevice::new(drm_fd).map_err(|e| format!("GbmDevice::new failed: {e}"))?;
    let egl_display = unsafe { EGLDisplay::new(gbm.clone()) }
        .map_err(|e| format!("EGLDisplay::new failed: {e}"))?;
    // Prefer a high-priority EGL context so compositor GPU work preempts games/LLM workloads.
    let egl_context = EGLContext::new_with_priority(&egl_display, ContextPriority::High)
        .or_else(|err| {
            tracing::info!("high-priority EGL context unavailable ({err}), falling back to default");
            EGLContext::new(&egl_display)
        })
        .map_err(|e| format!("EGLContext::new failed: {e}"))?;
    let mut renderer = unsafe { GlesRenderer::new(egl_context) }
        .map_err(|e| format!("GlesRenderer::new failed: {e}"))?;
    let shaders = RingoShaders::compile(&mut renderer)
        .map_err(|e| format!("RingoShaders::compile failed: {e}"))?;
    let node = DrmNode::from_file(drm.device_fd())
        .map_err(|e| format!("DrmNode::from_file failed: {e}"))?;

    // Register DmabufGlobal v4 + wp_linux_drm_syncobj_manager_v1 (explicit sync) on primary GPU.
    if is_primary && state.dmabuf_global.is_none() {
        let formats = renderer.dmabuf_formats();
        state.primary_dmabuf_formats = Some(formats.clone());
        let render_node = node
            .node_with_type(NodeType::Render)
            .and_then(Result::ok)
            .unwrap_or(node);
        let global = match DmabufFeedbackBuilder::new(render_node.dev_id(), formats.clone()).build() {
            Ok(feedback) => {
                tracing::info!("registered primary DMA-BUF v4 global on {node} (render={render_node})");
                let g = state
                    .dmabuf_state
                    .create_global_with_default_feedback::<RingoState>(&state.display_handle, &feedback);
                state.default_dmabuf_feedback = Some(feedback);
                g
            }
            Err(err) => {
                tracing::warn!("DmabufFeedbackBuilder failed ({err}), falling back to v3 global on {node}");
                state
                    .dmabuf_state
                    .create_global::<RingoState>(&state.display_handle, formats)
            }
        };
        state.dmabuf_global = Some(global);
    }
    if is_primary && state.syncobj_state.is_none() && supports_syncobj_eventfd(drm.device_fd()) {
        state.syncobj_state = Some(DrmSyncobjState::new::<RingoState>(
            &state.display_handle,
            drm.device_fd().clone(),
        ));
        tracing::info!("enabled wp_linux_drm_syncobj_manager_v1 explicit sync on {node}");
    }

    let tx = drm_tx.clone();
    let _ = handle.insert_source(notifier, move |event, metadata, _| {
        let _ = tx.send((node, event, metadata.take()));
    });

    let mut gpu = GpuDeviceState {
        node,
        drm,
        gbm,
        renderer,
        shaders,
        wallpaper_tex: GpuWallpaperCache::new(),
        scanner: DrmScanner::new(),
        crtcs: HashMap::new(),
        output_names: HashMap::new(),
        connected_edids: HashMap::new(),
        pending_connectors: HashMap::new(),
        is_primary,
    };
    scan_connectors(&mut gpu, state, saved_configs, false);
    Ok((node, gpu))
}

fn read_connector_link_status(drm: &DrmDevice, conn: connector::Handle) -> Option<(property::Handle, u64)> {
    let props = drm.get_properties(conn).ok()?;
    let (ids, vals) = props.as_props_and_values();
    for (&prop_id, &val) in ids.iter().zip(vals.iter()) {
        let Ok(info) = drm.get_property(prop_id) else {
            continue;
        };
        if info.name().to_str() == Ok("link-status") {
            return Some((prop_id, val));
        }
    }
    None
}

fn pick_available_crtc(
    gpu: &GpuDeviceState,
    claimed_crtcs: &HashSet<crtc::Handle>,
    conn: &connector::Info,
) -> Option<crtc::Handle> {
    let res = gpu.drm.resource_handles().ok()?;
    if let Some(enc_h) = conn.current_encoder() {
        if let Ok(enc) = gpu.drm.get_encoder(enc_h) {
            if let Some(cur_crtc) = enc.crtc() {
                if !claimed_crtcs.contains(&cur_crtc) {
                    return Some(cur_crtc);
                }
            }
            for crtc_h in res.filter_crtcs(enc.possible_crtcs()) {
                if !claimed_crtcs.contains(&crtc_h) {
                    return Some(crtc_h);
                }
            }
        }
    }
    for &enc_h in conn.encoders() {
        let Ok(enc) = gpu.drm.get_encoder(enc_h) else {
            continue;
        };
        for crtc_h in res.filter_crtcs(enc.possible_crtcs()) {
            if !claimed_crtcs.contains(&crtc_h) {
                return Some(crtc_h);
            }
        }
    }
    None
}

fn find_saved_monitor_entry<'a>(
    cfg: &'a MonitorConfig,
    name: &str,
    make: &str,
    model: &str,
    serial: &str,
) -> Option<(
    &'a ringo_ipc::LogicalMonitorConfig,
    Option<&'a ringo_ipc::MonitorModeSpec>,
)> {
    let norm = ringo_ipc::normalize_connector_name(name);
    for lm in &cfg.logical_monitors {
        if let Some((_, ms)) = lm.monitors.iter().find(|(s, _)| {
            ringo_ipc::normalize_connector_name(&s.connector) == norm
                && (s.vendor.is_empty() || s.vendor == make)
                && (s.product.is_empty() || s.product == model)
                && (s.serial.is_empty() || s.serial == serial)
        }) {
            return Some((lm, Some(ms)));
        }
    }
    for lm in &cfg.logical_monitors {
        if let Some((_, ms)) = lm.monitors.iter().find(|(s, _)| {
            (!s.vendor.is_empty()
                && s.vendor == make
                && s.product == model
                && (s.serial.is_empty() || s.serial == serial))
                || ringo_ipc::normalize_connector_name(&s.connector) == norm
        }) {
            return Some((lm, Some(ms)));
        }
    }
    None
}

fn select_best_drm_mode(
    modes: &[smithay::reexports::drm::control::Mode],
    desired: Option<&ringo_ipc::MonitorModeSpec>,
    fallback: smithay::reexports::drm::control::Mode,
) -> smithay::reexports::drm::control::Mode {
    let Some(ms) = desired else {
        return fallback;
    };
    let target_mhz = (ms.rate * 1000.0).round() as i32;
    modes
        .iter()
        .filter(|m| m.size().0 as i32 == ms.width && m.size().1 as i32 == ms.height)
        .min_by_key(|m| {
            let mhz = WlMode::from(**m).refresh;
            if target_mhz > 0 {
                mhz.abs_diff(target_mhz)
            } else {
                u32::MAX - (mhz.max(0) as u32)
            }
        })
        .copied()
        .unwrap_or(fallback)
}

fn scale_from_f64(scale: f64) -> Option<OutputScale> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let rounded = scale.round();
    if (scale - rounded).abs() < 1e-3 && rounded >= 1.0 {
        Some(OutputScale::Integer(rounded as i32))
    } else {
        Some(OutputScale::Fractional(scale))
    }
}

fn scan_connectors(
    gpu: &mut GpuDeviceState,
    state: &mut RingoState,
    saved_configs: &[MonitorConfig],
    reprobe_pending: bool,
) {
    let events = match gpu.scanner.scan_connectors(&gpu.drm) {
        Ok(e) => e,
        Err(err) => {
            tracing::warn!("DRM connector scan failed: {err}");
            return;
        }
    };

    let mut claimed_crtcs: HashSet<crtc::Handle> = gpu.crtcs.keys().copied().collect();
    let mut disconnected_any = false;
    let mut added_conns = Vec::new();
    for event in events {
        match event {
            DrmScanEvent::Connected { connector, crtc } => {
                let conn_h = connector.handle();
                gpu.pending_connectors.remove(&conn_h);
                if let Some((old_crtc, old_name)) = gpu.output_names.remove(&conn_h) {
                    gpu.crtcs.remove(&old_crtc);
                    claimed_crtcs.remove(&old_crtc);
                    state.remove_output_by_name(&old_name);
                    disconnected_any = true;
                }
                let crtc_opt = crtc
                    .filter(|c| !claimed_crtcs.contains(c))
                    .or_else(|| pick_available_crtc(gpu, &claimed_crtcs, &connector));
                if crtc_opt.is_none() || connector.modes().is_empty() {
                    tracing::info!(
                        "connector {}-{} not ready (crtc={crtc_opt:?}, modes={}), scheduling reprobe",
                        connector.interface().as_str(),
                        connector.interface_id(),
                        connector.modes().len()
                    );
                    gpu.pending_connectors.insert(
                        conn_h,
                        (crtc_opt, 0, Instant::now() + Duration::from_millis(250)),
                    );
                    continue;
                }
                let crtc_h = crtc_opt.unwrap();
                let name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
                let (make, model, serial) = read_connector_edid(&gpu.drm, conn_h);
                gpu.connected_edids.insert(
                    conn_h,
                    ConnectedMonitorInfo {
                        connector: name.clone(),
                        vendor: make.clone(),
                        product: model.clone(),
                        serial: serial.clone(),
                    },
                );
                claimed_crtcs.insert(crtc_h);
                added_conns.push((connector, crtc_h, name, make, model, serial, 0u8));
            }
            DrmScanEvent::Disconnected { connector, crtc: _ } => {
                let conn_h = connector.handle();
                gpu.pending_connectors.remove(&conn_h);
                gpu.connected_edids.remove(&conn_h);
                if let Some((crtc_h, name)) = gpu.output_names.remove(&conn_h) {
                    gpu.crtcs.remove(&crtc_h);
                    claimed_crtcs.remove(&crtc_h);
                    state.remove_output_by_name(&name);
                    disconnected_any = true;
                }
            }
        }
    }

    // Re-probe connectors that previously lacked EDID modes or a free CRTC.
    let now = Instant::now();
    let due_pending: Vec<(connector::Handle, Option<crtc::Handle>, u8)> = gpu
        .pending_connectors
        .iter()
        .filter(|(_, (_, _, at))| reprobe_pending || now >= *at)
        .map(|(&h, &(crtc_opt, attempts, _))| (h, crtc_opt, attempts))
        .collect();
    for (conn_h, prev_crtc, attempts) in due_pending {
        gpu.pending_connectors.remove(&conn_h);
        if gpu.output_names.contains_key(&conn_h) {
            continue;
        }
        match gpu.drm.get_connector(conn_h, true) {
            Ok(conn) if conn.state() == connector::State::Connected => {
                let crtc_opt = prev_crtc
                    .filter(|c| !claimed_crtcs.contains(c))
                    .or_else(|| pick_available_crtc(gpu, &claimed_crtcs, &conn));
                if let (Some(crtc_h), false) = (crtc_opt, conn.modes().is_empty()) {
                    let name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());
                    let (make, model, serial) = read_connector_edid(&gpu.drm, conn_h);
                    gpu.connected_edids.insert(
                        conn_h,
                        ConnectedMonitorInfo {
                            connector: name.clone(),
                            vendor: make.clone(),
                            product: model.clone(),
                            serial: serial.clone(),
                        },
                    );
                    claimed_crtcs.insert(crtc_h);
                    added_conns.push((conn, crtc_h, name, make, model, serial, attempts));
                } else if attempts + 1 < MAX_CONNECTOR_RETRIES {
                    gpu.pending_connectors.insert(
                        conn_h,
                        (crtc_opt, attempts + 1, Instant::now() + Duration::from_millis(250)),
                    );
                } else {
                    tracing::warn!(
                        "giving up on connector {}-{} after {} retries",
                        conn.interface().as_str(),
                        conn.interface_id(),
                        MAX_CONNECTOR_RETRIES
                    );
                }
            }
            Ok(_) => {}
            Err(_) if attempts + 1 < MAX_CONNECTOR_RETRIES => {
                gpu.pending_connectors.insert(
                    conn_h,
                    (prev_crtc, attempts + 1, Instant::now() + Duration::from_millis(250)),
                );
            }
            Err(_) => {}
        }
    }

    // Recover DisplayPort/HDMI connectors flagged link-status=BAD without a Disconnect event.
    let active_conns: Vec<(connector::Handle, crtc::Handle, String)> = gpu
        .output_names
        .iter()
        .map(|(&ch, &(crtc_h, ref n))| (ch, crtc_h, n.clone()))
        .collect();
    for (conn_h, crtc_h, name) in active_conns {
        if let Some((prop_id, status)) = read_connector_link_status(&gpu.drm, conn_h) {
            if status == DRM_MODE_LINK_STATUS_BAD {
                tracing::warn!("link-status=BAD on {name}, resetting link and forcing modeset");
                if let Err(err) = gpu.drm.set_property(conn_h, prop_id, DRM_MODE_LINK_STATUS_GOOD) {
                    tracing::warn!("failed to reset link-status on {name}: {err}");
                }
                if let Some(ors) = gpu.crtcs.get_mut(&crtc_h) {
                    let _ = ors.compositor.reset_state();
                    ors.compositor.reset_buffers();
                    ors.waiting_vblank = false;
                    ors.vblank_since = None;
                    ors.next_retry_at = None;
                    ors.last_submit_at = None;
                    ors.pending_redraw = true;
                    ors.needs_modeset_commit = true;
                }
                state.needs_redraw = true;
            }
        }
    }

    if !disconnected_any && added_conns.is_empty() {
        return;
    }

    // Capture existing output geometries BEFORE applying new layouts so windows stay in sync.
    let old_geos: HashMap<String, Rectangle<i32, Logical>> = state
        .outputs
        .iter()
        .filter_map(|o| state.space.output_geometry(o).map(|g| (o.name(), g)))
        .collect();

    // Match against ALL currently connected monitors across all active GPUs (up to 4+ monitors),
    // and start fallback_x past existing outputs so hotplugged screens never overlap at (0, 0).
    let mut connected_infos: Vec<ConnectedMonitorInfo> =
        gpu.connected_edids.values().cloned().collect();
    for out in &state.outputs {
        let out_name = out.name();
        if !connected_infos.iter().any(|c| c.connector == out_name) {
            let props = out.physical_properties();
            connected_infos.push(ConnectedMonitorInfo {
                connector: out_name.clone(),
                vendor: props.make,
                product: props.model,
                serial: state.output_serials.get(&out_name).cloned().unwrap_or_default(),
            });
        }
    }
    let matched = match_monitors_config(saved_configs, &connected_infos);
    let mut fallback_x: i32 = state
        .outputs
        .iter()
        .filter_map(|o| state.space.output_geometry(o).map(|g| g.loc.x + g.size.w))
        .max()
        .unwrap_or(0);

    for (conn, crtc_h, name, make, model, serial, attempts) in added_conns {
        let Some(first_mode) = conn.modes().first().copied() else {
            continue;
        };
        let saved_entry = matched
            .and_then(|cfg| find_saved_monitor_entry(cfg, &name, &make, &model, &serial));

        let (loc, transform, scale_opt, primary, drm_mode) = if let Some((lm, desired_mode)) = saved_entry {
            let best_mode = select_best_drm_mode(conn.modes(), desired_mode, first_mode);
            (
                Point::<i32, Logical>::from((lm.x, lm.y)),
                map_transform(lm.transform),
                scale_from_f64(lm.scale),
                lm.primary,
                best_mode,
            )
        } else {
            let wl_m = WlMode::from(first_mode);
            let pt = Point::<i32, Logical>::from((fallback_x, 0));
            fallback_x += wl_m.size.w;
            (pt, Transform::Normal, None, gpu.is_primary && state.outputs.is_empty(), first_mode)
        };

        let wl_mode = WlMode::from(drm_mode);
        let size_mm = conn.size().unwrap_or((600, 340));
        let output = Output::new(
            name.clone(),
            PhysicalProperties {
                size: (size_mm.0 as i32, size_mm.1 as i32).into(),
                subpixel: Subpixel::HorizontalRgb,
                make,
                model,
            },
        );
        for m in conn.modes() {
            output.add_mode(WlMode::from(*m));
        }
        output.change_current_state(Some(wl_mode), Some(transform), scale_opt, Some(loc));
        output.set_preferred(WlMode::from(first_mode));

        // Create real KMS DrmSurface + GbmAllocator + DrmCompositor using render-target formats.
        let surface = match gpu.drm.create_surface(crtc_h, drm_mode, &[conn.handle()]) {
            Ok(s) => s,
            Err(err) => {
                tracing::error!("create_surface failed for {name}: {err}");
                if attempts + 1 < MAX_CONNECTOR_RETRIES {
                    gpu.pending_connectors.insert(
                        conn.handle(),
                        (Some(crtc_h), attempts + 1, Instant::now() + Duration::from_millis(250)),
                    );
                }
                continue;
            }
        };
        let allocator = GbmAllocator::new(
            gpu.gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let exporter = GbmFramebufferExporter::new(gpu.gbm.clone(), Some(gpu.node));
        let render_formats = gpu.renderer.egl_context().dmabuf_render_formats().clone();
        let tex_formats = gpu.renderer.dmabuf_formats();
        let cursor_size = gpu.drm.cursor_size();
        let compositor = match DrmCompositor::new(
            &output,
            surface,
            None,
            allocator,
            exporter,
            [
                Fourcc::Argb8888,
                Fourcc::Xrgb8888,
                Fourcc::Abgr8888,
                Fourcc::Xbgr8888,
            ],
            render_formats,
            cursor_size,
            Some(gpu.gbm.clone()),
        ) {
            Ok(c) => c,
            Err(err) => {
                tracing::error!("DrmCompositor::new failed for {name}: {err}");
                if attempts + 1 < MAX_CONNECTOR_RETRIES {
                    gpu.pending_connectors.insert(
                        conn.handle(),
                        (Some(crtc_h), attempts + 1, Instant::now() + Duration::from_millis(250)),
                    );
                }
                continue;
            }
        };

        // Build per-output DMA-BUF feedback with a `TrancheFlags::Scanout` preference tranche
        // so fullscreen Vulkan/GLES/video apps allocate directly-scannable KMS buffers.
        let render_node = gpu
            .node
            .node_with_type(NodeType::Render)
            .and_then(Result::ok)
            .unwrap_or(gpu.node);
        let scanout_formats: Vec<_> = compositor
            .surface()
            .plane_info()
            .formats
            .iter()
            .copied()
            .filter(|f| tex_formats.contains(f))
            .collect();
        let dmabuf_feedback = if !scanout_formats.is_empty() {
            DmabufFeedbackBuilder::new(render_node.dev_id(), tex_formats)
                .add_preference_tranche(
                    gpu.node.dev_id(),
                    Some(TrancheFlags::Scanout),
                    scanout_formats,
                )
                .build()
                .ok()
        } else {
            None
        };

        let vrr_supported = matches!(
            compositor.vrr_supported(conn.handle()),
            Ok(VrrSupport::Supported)
        );
        if vrr_supported {
            tracing::info!("seamless VRR supported on {name}");
        }

        gpu.crtcs.insert(
            crtc_h,
            OutputRenderState {
                connector: conn.handle(),
                output: output.clone(),
                output_name: name.clone(),
                compositor,
                available_drm_modes: conn.modes().to_vec(),
                dmabuf_feedback,
                vrr_supported,
                vrr_active: false,
                waiting_vblank: false,
                vblank_since: None,
                pending_redraw: true,
                needs_modeset_commit: true,
                next_retry_at: None,
                last_frame_cb_at: Instant::now(),
                deferred_frame_cb_at: None,
                in_flight_frame_callbacks: Vec::new(),
                deferred_frame_callbacks: Vec::new(),
                pacing: FramePacingController::new(
                    1_000_000_000_000 / (wl_mode.refresh.max(1_000) as u64),
                ),
                next_submit_at: None,
                last_submit_at: None,
                scene_cache: SceneBufferCache::new(),
            },
        );
        gpu.output_names.insert(conn.handle(), (crtc_h, name.clone()));
        state.set_output_serial(&name, serial);
        state.add_output(output, loc, primary);
    }

    // Reconcile existing outputs' layout when topology changed (e.g., 2nd monitor reconnected
    // seconds after 1st, or 2->1 disconnect) so monitors never overlap at (0,0) or leave gaps.
    if let Some(cfg) = matched {
        let min_x = cfg.logical_monitors.iter().map(|lm| lm.x).min().unwrap_or(0);
        let min_y = cfg.logical_monitors.iter().map(|lm| lm.y).min().unwrap_or(0);
        let mut matched_primary: Option<String> = None;
        for out in state.outputs.clone() {
            let out_name = out.name();
            let props = out.physical_properties();
            let serial = state.output_serials.get(&out_name).cloned().unwrap_or_default();
            let Some((lm, desired_mode)) =
                find_saved_monitor_entry(cfg, &out_name, &props.make, &props.model, &serial)
            else {
                continue;
            };
            if lm.primary && matched_primary.is_none() {
                matched_primary = Some(out_name.clone());
            }
            let target_loc = Point::<i32, Logical>::from((lm.x - min_x, lm.y - min_y));
            let target_transform = map_transform(lm.transform);
            let target_scale = scale_from_f64(lm.scale);
            let mut next_wl_mode = None;
            if let Some(ors) = gpu.crtcs.values_mut().find(|o| o.output_name == out_name) {
                if let Some(&first_mode) = ors.available_drm_modes.first() {
                    let best_drm = select_best_drm_mode(&ors.available_drm_modes, desired_mode, first_mode);
                    let best_wl = WlMode::from(best_drm);
                    if out.current_mode() != Some(best_wl) {
                        if ors.compositor.use_mode(best_drm).is_ok() {
                            ors.pending_redraw = true;
                            ors.needs_modeset_commit = true;
                            next_wl_mode = Some(best_wl);
                        }
                    }
                }
            }
            out.change_current_state(next_wl_mode, Some(target_transform), target_scale, Some(target_loc));
            state.space.map_output(&out, target_loc);
            if let Some(m) = out.current_mode() {
                state.fbo_pool.ensure_output(&out_name, m.size.w.max(1) as u32, m.size.h.max(1) as u32);
            }
        }
        if let Some(prim) = matched_primary {
            state.primary_output_name = Some(prim);
        }
    } else if state.outputs.len() == 1 {
        let out = state.outputs[0].clone();
        let cur_loc = state.space.output_geometry(&out).map(|g| g.loc).unwrap_or_default();
        if cur_loc != (0, 0).into() {
            out.change_current_state(None, None, None, Some((0, 0).into()));
            state.space.map_output(&out, (0, 0));
        }
        state.primary_output_name = Some(out.name());
    } else if state.outputs.len() > 1 {
        let geos: Vec<(Output, Rectangle<i32, Logical>)> = state
            .outputs
            .iter()
            .filter_map(|o| state.space.output_geometry(o).map(|g| (o.clone(), g)))
            .collect();
        let mut has_overlap = false;
        for i in 0..geos.len() {
            for j in (i + 1)..geos.len() {
                if geos[i].1.overlaps(geos[j].1) {
                    has_overlap = true;
                    break;
                }
            }
            if has_overlap {
                break;
            }
        }
        if has_overlap {
            let mut ordered = geos;
            ordered.sort_by(|a, b| {
                (a.1.loc.x, a.1.loc.y)
                    .cmp(&(b.1.loc.x, b.1.loc.y))
                    .then_with(|| a.0.name().cmp(&b.0.name()))
            });
            let mut next_x = 0;
            for (out, g) in ordered {
                let loc = Point::<i32, Logical>::from((next_x, 0));
                out.change_current_state(None, None, None, Some(loc));
                state.space.map_output(&out, loc);
                next_x += g.size.w.max(1);
            }
        }
    }

    let (mw, mh) = state.max_output_physical_size();
    state.wallpaper.set_max_output_size(mw, mh);
    state.translate_windows_after_layout_change(&old_geos);
    state.reconcile_workspaces();
    state.ensure_windows_inside_outputs();
    state.sync_dbus_monitor_transforms();
    state.sync_dbus_monitor_modes();
    state.notify_monitors_changed();
    crate::input::clamp_pointer(state);
    state.workarea_dirty = true;
    state.snapshot_dirty = true;
    state.needs_redraw = true;
    let _ = state.display_handle.flush_clients();
}

pub(crate) fn should_bypass_frame_pacing(
    has_effective_fs: bool,
    vrr_active: bool,
    has_active_game_or_vm: bool,
) -> bool {
    has_effective_fs || vrr_active || has_active_game_or_vm
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, PhysicalProperties, Subpixel};

    #[test]
    fn empty_frame_pacing_matches_output_refresh_and_defers_within_window() {
        let phys = PhysicalProperties {
            size: (600, 340).into(),
            subpixel: Subpixel::Unknown,
            make: "Ringo".into(),
            model: "DP-2".into(),
        };
        let out_144 = Output::new("DP-2".into(), phys.clone());
        out_144.change_current_state(
            Some(Mode {
                size: (1920, 1080).into(),
                refresh: 144_000,
            }),
            None,
            None,
            None,
        );
        let pacing = output_frame_pacing_duration(&out_144);
        assert!(
            pacing >= Duration::from_millis(6) && pacing <= Duration::from_millis(8),
            "144Hz pacing was {pacing:?}"
        );

        let out_60 = Output::new("HDMI-A-1".into(), phys.clone());
        out_60.change_current_state(
            Some(Mode {
                size: (1920, 1080).into(),
                refresh: 60_000,
            }),
            None,
            None,
            None,
        );
        let pacing_60 = output_frame_pacing_duration(&out_60);
        assert!(
            pacing_60 >= Duration::from_millis(16) && pacing_60 <= Duration::from_millis(17),
            "60Hz pacing was {pacing_60:?}"
        );

        let out_1000 = Output::new("TEST-1000".into(), phys);
        out_1000.change_current_state(
            Some(Mode {
                size: (1920, 1080).into(),
                refresh: 1_000_000,
            }),
            None,
            None,
            None,
        );
        assert!(
            output_frame_pacing_duration(&out_1000) >= Duration::from_millis(2),
            "floor pacing must be >= 2ms"
        );

        let t0 = Instant::now();
        assert_eq!(
            schedule_or_fire_frame_callback(t0, t0 + Duration::from_millis(2), pacing),
            Some(t0 + pacing)
        );
        assert_eq!(
            schedule_or_fire_frame_callback(t0, t0 + pacing, pacing),
            None
        );
    }

    #[test]
    fn frame_pacing_bypass_for_fullscreen_vrr_or_game() {
        assert!(!should_bypass_frame_pacing(false, false, false));
        assert!(should_bypass_frame_pacing(true, false, false));
        assert!(should_bypass_frame_pacing(false, true, false));
        assert!(should_bypass_frame_pacing(false, false, true));
    }
}
