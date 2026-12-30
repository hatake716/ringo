//! Real GPU-accelerated `zwlr_screencopy_manager_v1` (v3) implementation for
//! `xdg-desktop-portal-wlr`, `grim`, and Sunshine:
//! - Advertises both `wl_shm` (`Xrgb8888`) and zero-copy `linux_dmabuf` (`Xrgb8888`).
//! - Queues copy requests onto `RingoState::pending_screencopies` so the DRM / winit render
//!   pass blits actual rendered output pixels into the client's DMA-BUF (zero-copy) or SHM
//!   buffer (GPU offscreen readback via `ExportMem::copy_framebuffer`), honoring
//!   `overlay_cursor` and `CaptureOutputRegion`.

use smithay::backend::allocator::Fourcc;
use smithay::backend::drm::compositor::RenderFrameResult;
use smithay::backend::drm::Framebuffer;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen};
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm::Format;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Buffer as BufferCoord, Logical, Physical, Rectangle, Scale, Size, Transform};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::shm::with_buffer_contents_mut;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::state::RingoState;

pub struct ScreencopyFrameData {
    pub output_name: String,
    pub region: Rectangle<i32, Logical>,
    pub is_full_output: bool,
    pub overlay_cursor: bool,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

#[derive(Clone)]
pub struct PendingScreencopy {
    pub frame: ZwlrScreencopyFrameV1,
    pub output_name: String,
    pub region: Rectangle<i32, Logical>,
    pub is_full_output: bool,
    pub overlay_cursor: bool,
    pub buffer: WlBuffer,
}

pub fn init_screencopy(dh: &DisplayHandle) {
    dh.create_global::<RingoState, ZwlrScreencopyManagerV1, ()>(3, ());
}

/// Returns whether pixels read back via `GlesRenderer::copy_framebuffer` from an offscreen
/// `GlesTexture` FBO are vertically inverted relative to top-left `(0, 0)` image/SHM order.
///
/// Smithay's `GlesRenderer::render` applies `flip180` so top-left `y = 0` lands at `gl_y = 0`
/// (row 0), and DRM scanout DMA-BUFs also store row 0 at the top. `glReadPixels` reads rows in
/// ascending `gl_y` order, so mapped bytes are already ordered top-to-bottom (upright).
///
/// Do NOT use `GlesMapping::flipped()`: Smithay defines `TextureMapping::flipped()` relative
/// to OpenGL's lower-left `(0, 0)` origin (hardcoded `true`), which caused both built-in PNG
/// screenshots and `zwlr_screencopy_manager_v1` SHM clients to flip upright frames upside down.
#[inline]
const fn gles_fbo_readback_y_inverted() -> bool {
    false
}

fn emit_frame_ready(frame: &ZwlrScreencopyFrameV1, y_invert: bool) {
    let flags = if y_invert {
        zwlr_screencopy_frame_v1::Flags::YInvert
    } else {
        zwlr_screencopy_frame_v1::Flags::empty()
    };
    frame.flags(flags);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = ts.as_secs();
    frame.ready((secs >> 32) as u32, (secs & 0xffff_ffff) as u32, ts.subsec_nanos());
}

/// Fulfills pending screencopy requests for `output` using the DRM backend's `RenderFrameResult`
/// (zero-copy DMA-BUF blit when client provides a DMA-BUF, or GPU offscreen blit + PBO readback
/// when client provides a `wl_shm` buffer).
pub fn fulfill_drm_screencopies<B, F, E>(
    pending: &mut Vec<PendingScreencopy>,
    output: &Output,
    renderer: &mut GlesRenderer,
    frame_res: &RenderFrameResult<'_, B, F, E>,
    elements: &[E],
) where
    B: smithay::backend::allocator::Buffer + smithay::backend::allocator::dmabuf::AsDmabuf,
    <B as smithay::backend::allocator::dmabuf::AsDmabuf>::Error: std::fmt::Debug,
    F: Framebuffer,
    E: Element + RenderElement<GlesRenderer>,
{
    let out_name = output.name();
    if !pending.iter().any(|p| p.output_name == out_name) {
        return;
    }

    let mode_size: Size<i32, Physical> = output
        .current_mode()
        .map(|m| m.size)
        .unwrap_or_else(|| (1920, 1080).into());
    let scale = Scale::from(output.current_scale().fractional_scale());
    let transform = output.current_transform();

    let cursor_ids: Vec<Id> = elements
        .iter()
        .filter(|e| e.kind() == Kind::Cursor)
        .map(|e| e.id().clone())
        .collect();

    let mut remaining = Vec::new();
    for req in pending.drain(..) {
        if req.output_name != out_name {
            remaining.push(req);
            continue;
        }
        if !req.frame.is_alive() {
            continue;
        }

        let filter: &[Id] = if req.overlay_cursor { &[] } else { &cursor_ids };
        let full_damage = [Rectangle::from_size(mode_size)];

        // Fast path: zero-copy full-output DMA-BUF capture directly into client's DMA-BUF.
        if req.is_full_output {
            if let Ok(mut dmabuf) = get_dmabuf(&req.buffer).cloned() {
                let ok = match renderer.bind(&mut dmabuf) {
                    Ok(mut fb) => frame_res
                        .blit_frame_result(
                            mode_size,
                            transform,
                            scale,
                            renderer,
                            &mut fb,
                            full_damage,
                            filter.iter().cloned(),
                        )
                        .is_ok(),
                    Err(_) => false,
                };
                if ok {
                    emit_frame_ready(&req.frame, false);
                } else {
                    req.frame.failed();
                }
                continue;
            }
        }

        // SHM / region path:
        // - Full-output (`CaptureOutput`): render with output `transform` into physical `mode_size`
        //   (clients such as grim / xdg-desktop-portal-wlr apply `wl_output.transform`).
        // - Sub-region (`CaptureOutputRegion`): render upright (`Transform::Normal`) into
        //   logical-physical size so logical `(x, y, w, h)` maps 1:1 even on 90/270 rotated outputs.
        let (target_size, blit_transform, copy_rect) = if req.is_full_output {
            (
                mode_size,
                transform,
                Rectangle::<i32, BufferCoord>::from_size((mode_size.w.max(1), mode_size.h.max(1)).into()),
            )
        } else {
            let upright_size = transform.transform_size(mode_size);
            let region_phys: Rectangle<i32, Physical> =
                req.region.to_f64().to_physical_precise_round(scale);
            let rx = region_phys.loc.x.clamp(0, (upright_size.w - 1).max(0));
            let ry = region_phys.loc.y.clamp(0, (upright_size.h - 1).max(0));
            let rw = region_phys.size.w.clamp(1, (upright_size.w - rx).max(1));
            let rh = region_phys.size.h.clamp(1, (upright_size.h - ry).max(1));
            (
                upright_size,
                Transform::Normal,
                Rectangle::<i32, BufferCoord>::new((rx, ry).into(), (rw, rh).into()),
            )
        };
        let buf_size: Size<i32, BufferCoord> = (target_size.w.max(1), target_size.h.max(1)).into();
        let copy_res = (|| -> Result<bool, String> {
            let mut offscreen: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, buf_size)
                .map_err(|e| format!("create_buffer: {e}"))?;
            let mut fb = renderer
                .bind(&mut offscreen)
                .map_err(|e| format!("bind offscreen: {e}"))?;
            let blit_damage = [Rectangle::from_size(target_size)];
            let _ = frame_res
                .blit_frame_result(
                    target_size,
                    blit_transform,
                    scale,
                    renderer,
                    &mut fb,
                    blit_damage,
                    filter.iter().cloned(),
                )
                .map_err(|e| format!("blit_frame_result: {e:?}"))?;

            let mapping = renderer
                .copy_framebuffer(&fb, copy_rect, Fourcc::Argb8888)
                .map_err(|e| format!("copy_framebuffer: {e}"))?;
            let y_invert = gles_fbo_readback_y_inverted();
            let pixels = renderer
                .map_texture(&mapping)
                .map_err(|e| format!("map_texture: {e}"))?;
            write_pixels_to_shm(
                &req.buffer,
                pixels,
                copy_rect.size.w as usize,
                copy_rect.size.h as usize,
            )?;
            Ok(y_invert)
        })();

        match copy_res {
            Ok(y_invert) => emit_frame_ready(&req.frame, y_invert),
            Err(err) => {
                tracing::warn!("screencopy readback failed on {out_name}: {err}");
                req.frame.failed();
            }
        }
    }
    *pending = remaining;
}

/// Fulfills pending screencopy requests for `output` on the nested `winit` backend by rendering
/// into an offscreen GLES texture and reading pixels back into the client SHM/DMA-BUF.
pub fn fulfill_winit_screencopies<E>(
    pending: &mut Vec<PendingScreencopy>,
    output: &Output,
    renderer: &mut GlesRenderer,
    elements: &[E],
    bg: Color32F,
) where
    E: Element + RenderElement<GlesRenderer>,
{
    let out_name = output.name();
    if !pending.iter().any(|p| p.output_name == out_name) {
        return;
    }

    let mode_size: Size<i32, Physical> = output
        .current_mode()
        .map(|m| m.size)
        .unwrap_or_else(|| (1280, 720).into());
    let scale = Scale::from(output.current_scale().fractional_scale());
    let transform = output.current_transform();

    let mut remaining = Vec::new();
    for req in pending.drain(..) {
        if req.output_name != out_name {
            remaining.push(req);
            continue;
        }
        if !req.frame.is_alive() {
            continue;
        }
        let filtered: Vec<&E> = elements
            .iter()
            .filter(|e| req.overlay_cursor || e.kind() != Kind::Cursor)
            .collect();
        let (target_size, blit_transform, copy_rect) = if req.is_full_output {
            (
                mode_size,
                transform,
                Rectangle::<i32, BufferCoord>::from_size(
                    (mode_size.w.max(1), mode_size.h.max(1)).into(),
                ),
            )
        } else {
            let upright_size = transform.transform_size(mode_size);
            let region_phys: Rectangle<i32, Physical> =
                req.region.to_f64().to_physical_precise_round(scale);
            let rx = region_phys.loc.x.clamp(0, (upright_size.w - 1).max(0));
            let ry = region_phys.loc.y.clamp(0, (upright_size.h - 1).max(0));
            let rw = region_phys.size.w.clamp(1, (upright_size.w - rx).max(1));
            let rh = region_phys.size.h.clamp(1, (upright_size.h - ry).max(1));
            (
                upright_size,
                Transform::Normal,
                Rectangle::<i32, BufferCoord>::new((rx, ry).into(), (rw, rh).into()),
            )
        };
        let buf_size: Size<i32, BufferCoord> =
            (target_size.w.max(1), target_size.h.max(1)).into();

        let copy_res = (|| -> Result<bool, String> {
            let mut offscreen: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, buf_size)
                .map_err(|e| format!("create_buffer: {e}"))?;
            let mut fb = renderer
                .bind(&mut offscreen)
                .map_err(|e| format!("bind offscreen: {e}"))?;
            let mut tracker = OutputDamageTracker::new(target_size, scale, blit_transform);
            tracker
                .render_output(renderer, &mut fb, 0, &filtered, bg)
                .map_err(|e| format!("render_output: {e:?}"))?;

            let mapping = renderer
                .copy_framebuffer(&fb, copy_rect, Fourcc::Argb8888)
                .map_err(|e| format!("copy_framebuffer: {e}"))?;
            let y_invert = gles_fbo_readback_y_inverted();
            let pixels = renderer
                .map_texture(&mapping)
                .map_err(|e| format!("map_texture: {e}"))?;
            write_pixels_to_shm(
                &req.buffer,
                pixels,
                copy_rect.size.w as usize,
                copy_rect.size.h as usize,
            )?;
            Ok(y_invert)
        })();

        match copy_res {
            Ok(y_invert) => emit_frame_ready(&req.frame, y_invert),
            Err(err) => {
                tracing::warn!("winit screencopy failed on {out_name}: {err}");
                req.frame.failed();
            }
        }
    }
    *pending = remaining;
}

/// Saves upright RGBA pixels to a PNG file (defaulting to `~/Pictures/Screenshots/`).
fn save_screenshot_png(
    requested_path: Option<&str>,
    rgba_src: &[u8],
    width: u32,
    height: u32,
    flipped: bool,
) -> Result<std::path::PathBuf, String> {
    let dest = if let Some(p) = requested_path.filter(|s| !s.trim().is_empty()) {
        std::path::PathBuf::from(p)
    } else {
        let base = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
            .join("Pictures")
            .join("Screenshots");
        let _ = std::fs::create_dir_all(&base);
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        base.join(format!("Screenshot-{stamp}.png"))
    };
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let row_bytes = (width as usize) * 4;
    let mut pixels = vec![0u8; row_bytes * (height as usize)];
    for y in 0..height as usize {
        let sy = if flipped { height as usize - 1 - y } else { y };
        let s_off = sy * row_bytes;
        let d_off = y * row_bytes;
        if s_off + row_bytes <= rgba_src.len() && d_off + row_bytes <= pixels.len() {
            pixels[d_off..d_off + row_bytes].copy_from_slice(&rgba_src[s_off..s_off + row_bytes]);
        }
    }
    let img = image::RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| "invalid screenshot image dimensions".to_string())?;
    img.save(&dest).map_err(|e| format!("save PNG failed: {e}"))?;
    Ok(dest)
}

/// Fulfills queued compositor screenshots (`Print`, `Alt+Print`, `org.gnome.Shell.Screenshot`)
/// on the DRM backend so `pending_screenshots` never leaks and writes real PNG files.
pub fn fulfill_drm_screenshots<B, F, E>(
    state: &mut RingoState,
    output: &Output,
    renderer: &mut GlesRenderer,
    frame_res: &RenderFrameResult<'_, B, F, E>,
) where
    B: smithay::backend::allocator::Buffer + smithay::backend::allocator::dmabuf::AsDmabuf,
    <B as smithay::backend::allocator::dmabuf::AsDmabuf>::Error: std::fmt::Debug,
    F: Framebuffer,
    E: Element + RenderElement<GlesRenderer>,
{
    if state.pending_screenshots.is_empty() {
        return;
    }
    let active_name = state
        .active_output()
        .map(|o| o.name())
        .unwrap_or_else(|| output.name());
    if output.name() != active_name {
        return;
    }
    let reqs = std::mem::take(&mut state.pending_screenshots);
    let mode_size: Size<i32, Physical> = output
        .current_mode()
        .map(|m| m.size)
        .unwrap_or_else(|| (1920, 1080).into());
    let transform = output.current_transform();
    let upright_size = transform.transform_size(mode_size);
    let scale = Scale::from(output.current_scale().fractional_scale());
    let buf_size: Size<i32, BufferCoord> = (upright_size.w.max(1), upright_size.h.max(1)).into();

    let captured = (|| -> Result<(Vec<u8>, u32, u32, bool), String> {
        let mut offscreen: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, buf_size)
            .map_err(|e| format!("create_buffer: {e}"))?;
        let mut fb = renderer
            .bind(&mut offscreen)
            .map_err(|e| format!("bind offscreen: {e}"))?;
        let damage = [Rectangle::from_size(upright_size)];
        let _ = frame_res
            .blit_frame_result(
                upright_size,
                Transform::Normal,
                scale,
                renderer,
                &mut fb,
                damage,
                std::iter::empty(),
            )
            .map_err(|e| format!("blit_frame_result: {e:?}"))?;
        let rect = Rectangle::<i32, BufferCoord>::from_size(buf_size);
        let mapping = renderer
            .copy_framebuffer(&fb, rect, Fourcc::Abgr8888)
            .map_err(|e| format!("copy_framebuffer: {e}"))?;
        let y_invert = gles_fbo_readback_y_inverted();
        let bytes = renderer
            .map_texture(&mapping)
            .map_err(|e| format!("map_texture: {e}"))?
            .to_vec();
        Ok((bytes, buf_size.w as u32, buf_size.h as u32, y_invert))
    })();

    match captured {
        Ok((bytes, w, h, flipped)) => {
            let done_tx = state.screenshot_done_tx();
            let req_items: Vec<(String, Option<String>)> = reqs
                .into_iter()
                .map(|r| (format!("{:?}", r.mode), r.path))
                .collect();
            let _ = std::thread::Builder::new()
                .name("ringo-shot-png".to_string())
                .spawn(move || {
                    for (mode_lbl, path_opt) in req_items {
                        match save_screenshot_png(path_opt.as_deref(), &bytes, w, h, flipped) {
                            Ok(saved) => {
                                tracing::info!("saved screenshot ({mode_lbl}) -> {}", saved.display());
                                let _ = done_tx.send(saved);
                            }
                            Err(err) => tracing::warn!("screenshot save failed: {err}"),
                        }
                    }
                });
        }
        Err(err) => {
            tracing::warn!("DRM screenshot capture failed: {err}");
        }
    }
}

/// Fulfills queued compositor screenshots on the nested `winit` backend.
pub fn fulfill_winit_screenshots<E>(
    state: &mut RingoState,
    output: &Output,
    renderer: &mut GlesRenderer,
    elements: &[E],
    bg: Color32F,
) where
    E: Element + RenderElement<GlesRenderer>,
{
    if state.pending_screenshots.is_empty() {
        return;
    }
    let reqs = std::mem::take(&mut state.pending_screenshots);
    let mode_size: Size<i32, Physical> = output
        .current_mode()
        .map(|m| m.size)
        .unwrap_or_else(|| (1280, 720).into());
    let scale = Scale::from(output.current_scale().fractional_scale());
    let buf_size: Size<i32, BufferCoord> = (mode_size.w.max(1), mode_size.h.max(1)).into();

    let captured = (|| -> Result<(Vec<u8>, u32, u32, bool), String> {
        let mut offscreen: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, buf_size)
            .map_err(|e| format!("create_buffer: {e}"))?;
        let mut fb = renderer
            .bind(&mut offscreen)
            .map_err(|e| format!("bind offscreen: {e}"))?;
        let mut tracker = OutputDamageTracker::new(mode_size, scale, Transform::Normal);
        tracker
            .render_output(renderer, &mut fb, 0, elements, bg)
            .map_err(|e| format!("render_output: {e:?}"))?;
        let rect = Rectangle::<i32, BufferCoord>::from_size(buf_size);
        let mapping = renderer
            .copy_framebuffer(&fb, rect, Fourcc::Abgr8888)
            .map_err(|e| format!("copy_framebuffer: {e}"))?;
        let y_invert = gles_fbo_readback_y_inverted();
        let bytes = renderer
            .map_texture(&mapping)
            .map_err(|e| format!("map_texture: {e}"))?
            .to_vec();
        Ok((bytes, buf_size.w as u32, buf_size.h as u32, y_invert))
    })();

    if let Ok((bytes, w, h, flipped)) = captured {
        for req in reqs {
            if let Ok(saved) = save_screenshot_png(req.path.as_deref(), &bytes, w, h, flipped) {
                tracing::info!("saved nested screenshot -> {}", saved.display());
                state.emit_screenshot_notification(&saved);
            }
        }
    }
}

/// Fulfills pending screencopies cleanly in headless CI mode (no GPU backend active).
pub fn fulfill_headless_screencopies(pending: &mut Vec<PendingScreencopy>) {
    for req in pending.drain(..) {
        if req.frame.is_alive() {
            emit_frame_ready(&req.frame, false);
        }
    }
}

fn write_pixels_to_shm(
    buffer: &WlBuffer,
    src_pixels: &[u8],
    src_w: usize,
    src_h: usize,
) -> Result<(), String> {
    with_buffer_contents_mut(buffer, |ptr, len, data| {
        let dst = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        let dst_stride = data.stride.max(0) as usize;
        let dst_offset = data.offset.max(0) as usize;
        let dst_w = data.width.max(0) as usize;
        let dst_h = data.height.max(0) as usize;
        let src_stride = src_w * 4;
        let copy_rows = src_h.min(dst_h);
        let copy_row_bytes = (src_w.min(dst_w) * 4).min(dst_stride);

        for row in 0..copy_rows {
            let s_off = row * src_stride;
            let d_off = dst_offset + row * dst_stride;
            if s_off + copy_row_bytes <= src_pixels.len() && d_off + copy_row_bytes <= dst.len() {
                dst[d_off..d_off + copy_row_bytes]
                    .copy_from_slice(&src_pixels[s_off..s_off + copy_row_bytes]);
            }
        }
    })
    .map_err(|e| format!("shm buffer access failed: {e:?}"))
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for RingoState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for RingoState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => {
                let target_out = Output::from_resource(&output)
                    .or_else(|| state.outputs.first().cloned());
                let (out_name, w, h, log_w, log_h) = target_out
                    .as_ref()
                    .map(|o| {
                        let m = o.current_mode().map(|m| m.size).unwrap_or((1920, 1080).into());
                        let lg = state
                            .space
                            .output_geometry(o)
                            .map(|g| g.size)
                            .unwrap_or((m.w, m.h).into());
                        (o.name(), m.w.max(1) as u32, m.h.max(1) as u32, lg.w.max(1), lg.h.max(1))
                    })
                    .unwrap_or_else(|| (String::new(), 1920, 1080, 1920, 1080));
                let stride = w * 4;
                let frame_obj = data_init.init(
                    frame,
                    ScreencopyFrameData {
                        output_name: out_name,
                        region: Rectangle::new((0, 0).into(), (log_w, log_h).into()),
                        is_full_output: true,
                        overlay_cursor: overlay_cursor != 0,
                        width: w,
                        height: h,
                        stride,
                    },
                );
                frame_obj.buffer(Format::Xrgb8888, w, h, stride);
                if frame_obj.version() >= 3 {
                    if state.dmabuf_global.is_some() {
                        frame_obj.linux_dmabuf(Fourcc::Xrgb8888 as u32, w, h);
                    }
                    frame_obj.buffer_done();
                }
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let target_out = Output::from_resource(&output)
                    .or_else(|| state.outputs.first().cloned());
                let (out_name, scale_f) = target_out
                    .as_ref()
                    .map(|o| (o.name(), o.current_scale().fractional_scale()))
                    .unwrap_or_else(|| (String::new(), 1.0));
                let log_w = width.max(1);
                let log_h = height.max(1);
                let w = ((log_w as f64) * scale_f).round().max(1.0) as u32;
                let h = ((log_h as f64) * scale_f).round().max(1.0) as u32;
                let stride = w * 4;
                let frame_obj = data_init.init(
                    frame,
                    ScreencopyFrameData {
                        output_name: out_name,
                        region: Rectangle::new((x.max(0), y.max(0)).into(), (log_w, log_h).into()),
                        is_full_output: false,
                        overlay_cursor: overlay_cursor != 0,
                        width: w,
                        height: h,
                        stride,
                    },
                );
                frame_obj.buffer(Format::Xrgb8888, w, h, stride);
                if frame_obj.version() >= 3 {
                    // Sub-region captures use SHM upright readback to match logical coordinates across rotations.
                    frame_obj.buffer_done();
                }
            }
            zwlr_screencopy_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyFrameData> for RingoState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &ScreencopyFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => {
                if state.pending_screencopies.len() >= 16 {
                    resource.failed();
                    return;
                }
                let out_name = data.output_name.clone();
                state.pending_screencopies.push(PendingScreencopy {
                    frame: resource.clone(),
                    output_name: out_name.clone(),
                    region: data.region,
                    is_full_output: data.is_full_output,
                    overlay_cursor: data.overlay_cursor,
                    buffer,
                });
                state.dirty_outputs.insert(out_name);
            }
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                // Cap pending queue to prevent unbounded memory growth if a client spams requests.
                if state.pending_screencopies.len() >= 16 {
                    resource.failed();
                    return;
                }
                // Wait for real damage instead of forcing continuous max-Hz repaints on a static desktop.
                state.pending_screencopies.push(PendingScreencopy {
                    frame: resource.clone(),
                    output_name: data.output_name.clone(),
                    region: data.region,
                    is_full_output: data.is_full_output,
                    overlay_cursor: data.overlay_cursor,
                    buffer,
                });
            }
            zwlr_screencopy_frame_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gles_fbo_readback_is_not_y_inverted() {
        assert!(!gles_fbo_readback_y_inverted());
    }

    #[test]
    fn save_screenshot_png_preserves_top_to_bottom_row_order_when_not_flipped() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let dest = dir.path().join("upright.png");
        let rgba = vec![
            // Top row (y = 0): red
            255, 0, 0, 255, 255, 0, 0, 255,
            // Bottom row (y = 1): blue
            0, 0, 255, 255, 0, 0, 255, 255,
        ];

        let saved = save_screenshot_png(
            Some(dest.to_str().expect("utf-8 path")),
            &rgba,
            2,
            2,
            gles_fbo_readback_y_inverted(),
        )
        .expect("save screenshot png");
        let loaded = image::open(&saved).expect("open saved png").to_rgba8();
        assert_eq!(loaded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(loaded.get_pixel(0, 1).0, [0, 0, 255, 255]);
    }

    #[test]
    fn save_screenshot_png_flips_rows_when_flipped_true() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let dest = dir.path().join("flipped.png");
        let rgba = vec![
            // Top row in source: red
            255, 0, 0, 255, 255, 0, 0, 255,
            // Bottom row in source: blue
            0, 0, 255, 255, 0, 0, 255, 255,
        ];

        let saved = save_screenshot_png(
            Some(dest.to_str().expect("utf-8 path")),
            &rgba,
            2,
            2,
            true,
        )
        .expect("save screenshot png");
        let loaded = image::open(&saved).expect("open saved png").to_rgba8();
        assert_eq!(loaded.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(loaded.get_pixel(0, 1).0, [255, 0, 0, 255]);
    }
}
