//! Bare-metal DRM/KMS/libseat/libinput multi-GPU backend with real `DrmCompositor`
//! modeset, VBlank page-flip loop, primary GPU `DmabufGlobal`, and VFIO-safe GPU hot-unplug.
//!
//! Target hardware: dual Radeon RX 7800 XT (`pci-0000:06:00.0` primary display GPU +
//! `pci-0000:0b:00.0` dynamically unbound/rebound for Win11 VM VFIO passthrough).

use ringo_ipc::{
    match_monitors_config, parse_monitors_xml, AppearanceMode, ConnectedMonitorInfo,
    MonitorConfig, MonitorTransform,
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
use smithay::reexports::drm::control::{connector, crtc, Device as ControlDevice};
use smithay::reexports::input::Libinput;
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Clock, DeviceFd, Logical, Monotonic, Point, Transform};
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder};
use smithay::wayland::drm_syncobj::{supports_syncobj_eventfd, DrmSyncobjState};
use smithay::wayland::presentation::Refresh;
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use crate::input::process_input_event;
use crate::protocols::screencopy::{fulfill_drm_screencopies, fulfill_drm_screenshots};
use crate::render::{compose_output_elements, GpuWallpaperCache, RingoShaders, SceneBufferCache};
use crate::state::RingoState;

type RingoDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;

struct OutputRenderState {
    output: Output,
    output_name: String,
    compositor: RingoDrmCompositor,
    available_drm_modes: Vec<smithay::reexports::drm::control::Mode>,
    dmabuf_feedback: Option<DmabufFeedback>,
    vrr_supported: bool,
    vrr_active: bool,
    waiting_vblank: bool,
    pending_redraw: bool,
    scene_cache: SceneBufferCache,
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
                            ors.pending_redraw = true;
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

                            state.send_frame_callbacks_for_output(&ors.output);
                        }
                    }
                    DrmEvent::Error(err) => {
                        tracing::warn!("DRM event error on {node}: {err}");
                    }
                }
            }
        }
        if any_vblank {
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
                            let latest_configs = load_saved_monitor_configs();
                            scan_connectors(gpu, state, &latest_configs);
                            render_gpu_outputs(gpu, state, true);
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

        state.tick();
        if let Some(ipc) = &mut state.ipc {
            for cmd in ipc.poll_io() {
                state.apply_ipc_command(cmd);
            }
        }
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

        if state.needs_redraw || state.animations.is_animating() {
            state.needs_redraw = false;
            for gpu in gpus.values_mut() {
                for ors in gpu.crtcs.values_mut() {
                    ors.pending_redraw = true;
                }
            }
        }
        for gpu in gpus.values_mut() {
            render_gpu_outputs(gpu, state, false);
        }

        let _ = state.display_handle.flush_clients();
        let any_active = state.animations.is_animating()
            || gpus.values().any(|g| {
                g.crtcs
                    .values()
                    .any(|o| o.pending_redraw || o.waiting_vblank)
            });
        let dispatch_timeout = if any_active {
            Duration::from_millis(7)
        } else {
            Duration::from_millis(40)
        };
        event_loop
            .dispatch(dispatch_timeout, state)
            .map_err(|e| format!("udev event loop error: {e}"))?;
    }

    Ok(())
}

fn render_gpu_outputs(gpu: &mut GpuDeviceState, state: &mut RingoState, force: bool) {
    let bg = if state.glass_config.appearance == AppearanceMode::Dark {
        Color32F::new(0.08, 0.09, 0.12, 1.0)
    } else {
        Color32F::new(0.92, 0.93, 0.95, 1.0)
    };

    for ors in gpu.crtcs.values_mut() {
        if !force && (!ors.pending_redraw || ors.waiting_vblank) {
            continue;
        }
        ors.pending_redraw = false;

        // Enable seamless VRR (no modeset) only while this output displays a fullscreen window.
        if ors.vrr_supported {
            let out_ws = state.workspace_for_output(&ors.output_name);
            let want_vrr = state.windows.iter().any(|w| {
                let on_active = w
                    .meta
                    .lock()
                    .map(|m| {
                        m.monitor == ors.output_name && m.workspace == out_ws && !m.minimized
                    })
                    .unwrap_or(false);
                on_active && w.is_fullscreen()
            });
            if want_vrr != ors.vrr_active && ors.compositor.use_vrr(want_vrr).is_ok() {
                ors.vrr_active = want_vrr;
                tracing::debug!("VRR set to {want_vrr} on {}", ors.output_name);
            }
        }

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
                if !res.is_empty || force {
                    match ors.compositor.queue_frame(Some(pres_fb)) {
                        Ok(()) => {
                            ors.waiting_vblank = true;
                        }
                        Err(err) => {
                            tracing::warn!("queue_frame skipped on {}: {err}", ors.output_name);
                            state.send_frame_callbacks_for_output(&ors.output);
                        }
                    }
                } else {
                    drop(pres_fb);
                    state.send_frame_callbacks_for_output(&ors.output);
                }
            }
            Err(err) => {
                tracing::warn!("render_frame failed on {}: {err}", ors.output_name);
                state.send_frame_callbacks_for_output(&ors.output);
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
                state
                    .dmabuf_state
                    .create_global_with_default_feedback::<RingoState>(&state.display_handle, &feedback)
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
        is_primary,
    };
    scan_connectors(&mut gpu, state, saved_configs);
    Ok((node, gpu))
}

fn scan_connectors(
    gpu: &mut GpuDeviceState,
    state: &mut RingoState,
    saved_configs: &[MonitorConfig],
) {
    let events = match gpu.scanner.scan_connectors(&gpu.drm) {
        Ok(e) => e,
        Err(err) => {
            tracing::warn!("DRM connector scan failed: {err}");
            return;
        }
    };

    let mut added_conns = Vec::new();
    for event in events {
        match event {
            DrmScanEvent::Connected { connector, crtc } => {
                let Some(crtc_h) = crtc else {
                    continue;
                };
                let name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
                let (make, model, serial) = read_connector_edid(&gpu.drm, connector.handle());
                gpu.connected_edids.insert(
                    connector.handle(),
                    ConnectedMonitorInfo {
                        connector: name.clone(),
                        vendor: make.clone(),
                        product: model.clone(),
                        serial: serial.clone(),
                    },
                );
                added_conns.push((connector, crtc_h, name, make, model, serial));
            }
            DrmScanEvent::Disconnected { connector, crtc: _ } => {
                gpu.connected_edids.remove(&connector.handle());
                if let Some((crtc_h, name)) = gpu.output_names.remove(&connector.handle()) {
                    gpu.crtcs.remove(&crtc_h);
                    state.remove_output_by_name(&name);
                }
            }
        }
    }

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

    for (conn, crtc_h, name, make, model, serial) in added_conns {
        let Some(first_mode) = conn.modes().first().copied() else {
            continue;
        };
        let saved_lm = matched.and_then(|cfg| {
            let norm = ringo_ipc::normalize_connector_name(&name);
            cfg.logical_monitors.iter().find(|lm| {
                lm.monitors.iter().any(|(s, _)| {
                    ringo_ipc::normalize_connector_name(&s.connector) == norm
                        || (!s.vendor.is_empty() && s.vendor == make && s.product == model)
                })
            })
        });

        let (loc, transform, scale_opt, primary, drm_mode) = if let Some(lm) = saved_lm {
            let desired_mode = lm
                .monitors
                .iter()
                .find(|(s, _)| {
                    ringo_ipc::normalize_connector_name(&s.connector)
                        == ringo_ipc::normalize_connector_name(&name)
                        || (!s.vendor.is_empty() && s.vendor == make && s.product == model)
                })
                .map(|(_, ms)| ms)
                .or_else(|| lm.monitors.first().map(|(_, ms)| ms));
            let best_mode = if let Some(ms) = desired_mode {
                let target_mhz = (ms.rate * 1000.0).round() as i32;
                conn.modes()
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
                    .unwrap_or(first_mode)
            } else {
                first_mode
            };
            let out_scale = if lm.scale > 0.0 {
                let rounded = lm.scale.round();
                if (lm.scale - rounded).abs() < 1e-3 && rounded >= 1.0 {
                    Some(OutputScale::Integer(rounded as i32))
                } else {
                    Some(OutputScale::Fractional(lm.scale))
                }
            } else {
                None
            };
            (
                Point::<i32, Logical>::from((lm.x, lm.y)),
                map_transform(lm.transform),
                out_scale,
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
                output: output.clone(),
                output_name: name.clone(),
                compositor,
                available_drm_modes: conn.modes().to_vec(),
                dmabuf_feedback,
                vrr_supported,
                vrr_active: false,
                waiting_vblank: false,
                pending_redraw: true,
                scene_cache: SceneBufferCache::new(),
            },
        );
        gpu.output_names.insert(conn.handle(), (crtc_h, name.clone()));
        state.set_output_serial(&name, serial);
        state.add_output(output, loc, primary);
    }
}
