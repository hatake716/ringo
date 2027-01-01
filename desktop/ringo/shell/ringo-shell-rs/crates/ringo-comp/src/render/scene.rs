//! Unified front-to-back GLES scene composer shared by both bare-metal `udev`/`DrmCompositor`
//! and nested `winit` backends, with macOS-conformant GPU animations:
//! - App window open (220ms `ease_out_quint`), close (140ms `ease_in_quad` zero-copy snapshot),
//!   tile/maximize glide (260ms `ease_out_quint`), and 2-phase Magic Lamp / Genie minimize/unminimize (420ms)
//! - Spaces horizontal slide transitions (420ms `ease_out_quint`)
//! - Layer-shell chrome animations (Notch Dynamic Island bloom, Control Center bloom,
//!   Notification Center & Banner right-edge slide, OSD float, Modal Dialog bloom, Panel/Dock slide)
//! - Anchor-pivoted macOS 26 Liquid Glass bloom/retract for all menu bar, system tray, and Dock popups
//!
//! Strict front-to-back ordering (matching Smithay `render_frame` / `OutputDamageTracker`):
//! 1. Software cursor (surface cursor or cached named pointer glyph)
//! 2. Lock screen ONLY when `state.overlays.locked` (never renders client windows while locked!)
//! 3. Active or fading-out compositor overlay (`Overview`, `AppGrid`, `Switcher`, `TilePreview`)
//! 4. `Layer::Overlay` surfaces + popups + closing overlays/popups
//! 5. `Layer::Top` surfaces + popups + closing top panels
//! 6. Override-redirect X11 surfaces + active/transitioning windows + closing window snapshots
//! 7. `Layer::Bottom` & `Layer::Background` surfaces (`ding-daemon`, widgets)
//! 8. Cached Wallpaper buffer (re-uploaded only when `wallpaper.generation` changes)

use ringo_ipc::{compute_rounded_opaque_cross, OcclusionAccumulator, PressureLevel, RectI32};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::surface::{
    render_elements_from_surface_tree, WaylandSurfaceRenderElement, WaylandSurfaceTexture,
};
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::utils::{
    Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::backend::renderer::element::{AsRenderElements, Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ContextId, ImportMem, Renderer, Texture};
use smithay::desktop::{layer_map_for_output, PopupManager};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::render_elements;
use smithay::utils::{Buffer as BufferCoord, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::shell::wlr_layer::Layer;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

use crate::render::animations::{AnimationManager, LauncherMorphSample, SurfaceTransform};
use crate::render::cursor::{surface_cursor_hotspot, CursorCache};
use crate::render::decorations::{DecorationCache, TitlebarKey, SSD_CORNER_RADIUS};
use crate::render::shaders::RingoShaders;
use crate::state::RingoState;

enum RingoShaderSource {
    Surface {
        el: WaylandSurfaceRenderElement<GlesRenderer>,
        dst_loc: Point<f64, Physical>,
        dst_size: Size<i32, Logical>,
    },
    Texture {
        inner: TextureRenderElement<GlesTexture>,
        texture: GlesTexture,
    },
}

/// Zero-allocation, stable-`Id` shader render element replacing Smithay's `TextureShaderElement`.
/// Preserves `OutputDamageTracker` identity and exact `CommitCounter`/partial surface damage across
/// frames, avoids per-frame `Vec<Uniform>` heap allocations, and supplies Minkowski-inset opaque
/// regions for rounded windows.
pub struct RingoShaderElement {
    id: Id,
    source: RingoShaderSource,
    program: GlesTexProgram,
    uniforms: [Uniform<'static>; 8],
    uniform_len: usize,
    opaque_rects: [Option<Rectangle<i32, Physical>>; 2],
}

impl RingoShaderElement {
    pub fn from_surface(
        id: Id,
        el: WaylandSurfaceRenderElement<GlesRenderer>,
        dst_loc: Point<f64, Physical>,
        dst_size: Size<i32, Logical>,
        program: GlesTexProgram,
        uniforms: [Uniform<'static>; 8],
        uniform_len: usize,
        opaque_rects: [Option<Rectangle<i32, Physical>>; 2],
    ) -> Self {
        Self {
            id,
            source: RingoShaderSource::Surface {
                el,
                dst_loc,
                dst_size,
            },
            program,
            uniforms,
            uniform_len: uniform_len.min(8),
            opaque_rects,
        }
    }

    pub fn from_texture(
        id: Id,
        inner: TextureRenderElement<GlesTexture>,
        texture: GlesTexture,
        program: GlesTexProgram,
        uniforms: [Uniform<'static>; 8],
        uniform_len: usize,
        opaque_rects: [Option<Rectangle<i32, Physical>>; 2],
    ) -> Self {
        Self {
            id,
            source: RingoShaderSource::Texture { inner, texture },
            program,
            uniforms,
            uniform_len: uniform_len.min(8),
            opaque_rects,
        }
    }
}

impl Element for RingoShaderElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        match &self.source {
            RingoShaderSource::Surface { el, .. } => el.current_commit(),
            RingoShaderSource::Texture { inner, .. } => inner.current_commit(),
        }
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        match &self.source {
            RingoShaderSource::Surface {
                dst_loc, dst_size, ..
            } => Rectangle::new(
                dst_loc.to_i32_round(),
                dst_size.to_f64().to_physical_precise_round(scale),
            ),
            RingoShaderSource::Texture { inner, .. } => inner.geometry(scale),
        }
    }

    fn transform(&self) -> Transform {
        match &self.source {
            RingoShaderSource::Surface { el, .. } => el.transform(),
            RingoShaderSource::Texture { inner, .. } => inner.transform(),
        }
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        match &self.source {
            RingoShaderSource::Surface { el, .. } => el.src(),
            RingoShaderSource::Texture { inner, .. } => inner.src(),
        }
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        match &self.source {
            RingoShaderSource::Surface { el, .. } => {
                let geo = self.geometry(scale);
                if el.geometry(scale) == geo {
                    el.damage_since(scale, commit)
                } else {
                    DamageSet::from_slice(&[Rectangle::from_size(geo.size)])
                }
            }
            RingoShaderSource::Texture { inner, .. } => inner.damage_since(scale, commit),
        }
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let mut buf = [Rectangle::<i32, Physical>::default(); 2];
        let mut len = 0;
        for r in self.opaque_rects.into_iter().flatten() {
            buf[len] = r;
            len += 1;
        }
        if len == 0 {
            OpaqueRegions::default()
        } else {
            OpaqueRegions::from_slice(&buf[..len])
        }
    }

    fn alpha(&self) -> f32 {
        match &self.source {
            RingoShaderSource::Surface { el, .. } => el.alpha(),
            RingoShaderSource::Texture { inner, .. } => inner.alpha(),
        }
    }

    fn kind(&self) -> Kind {
        match &self.source {
            RingoShaderSource::Surface { el, .. } => el.kind(),
            RingoShaderSource::Texture { inner, .. } => inner.kind(),
        }
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        match &self.source {
            RingoShaderSource::Surface { dst_loc, .. } => dst_loc.to_i32_round(),
            RingoShaderSource::Texture { inner, .. } => inner.location(scale),
        }
    }
}

impl RenderElement<GlesRenderer> for RingoShaderElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let tex = match &self.source {
            RingoShaderSource::Surface { el, .. } => match el.texture() {
                WaylandSurfaceTexture::Texture(t) => t,
                _ => return Ok(()),
            },
            RingoShaderSource::Texture { texture, .. } => texture,
        };
        frame.render_texture_from_to(
            tex,
            src,
            dst,
            damage,
            opaque_regions,
            self.transform(),
            self.alpha(),
            Some(&self.program),
            &self.uniforms[..self.uniform_len],
        )
    }
}

render_elements! {
    pub RingoRenderElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    RescaledSurface=RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    RelocatedSurface=RelocateRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    TransformedSurface=RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    Texture=TextureRenderElement<GlesTexture>,
    RescaledTexture=RescaleRenderElement<TextureRenderElement<GlesTexture>>,
    TransformedTexture=RelocateRenderElement<RescaleRenderElement<TextureRenderElement<GlesTexture>>>,
    Shader=RingoShaderElement,
    RescaledShader=RescaleRenderElement<RingoShaderElement>,
    Solid=SolidColorRenderElement,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    RescaledMemory=RescaleRenderElement<MemoryRenderBufferRenderElement<GlesRenderer>>,
    RelocatedMemory=RelocateRenderElement<MemoryRenderBufferRenderElement<GlesRenderer>>,
    TransformedMemory=RelocateRenderElement<RescaleRenderElement<MemoryRenderBufferRenderElement<GlesRenderer>>>,
}

/// Stable hash key for a Wayland surface's protocol `ObjectId` (used for popup animations).
pub fn wl_surface_key(wl: &WlSurface) -> u64 {
    let mut hasher = DefaultHasher::new();
    wl.id().hash(&mut hasher);
    hasher.finish()
}

/// Zero-copy `Arc`-cloned GPU texture reference for animating closing windows/popups/layers.
/// Costs zero extra VRAM while the source surface is alive and is immediately evicted when
/// the 140-200ms close animation completes.
#[derive(Clone)]
pub struct CachedSurfacePart {
    pub id: Id,
    pub texture: GlesTexture,
    pub rel_loc: Point<f64, Logical>,
    pub logical_size: Size<i32, Logical>,
    pub src_logical: Rectangle<f64, Logical>,
    pub src_buf: Rectangle<f64, BufferCoord>,
    pub buffer_scale: i32,
    pub transform: Transform,
}

#[derive(Clone)]
pub struct CachedSurfaceSnapshot {
    pub parts: Vec<CachedSurfacePart>,
    pub bounds: RectI32,
    pub content_bounds: RectI32,
    pub corner_radius: f32,
    pub is_csd: bool,
}

struct UploadedWallpaper {
    generation: u64,
    id: Id,
    context_id: ContextId<GlesTexture>,
    texture: GlesTexture,
    width: u32,
    height: u32,
}

/// Shared per-GPU resident wallpaper texture reused across all outputs attached to that GPU.
#[derive(Default)]
pub struct GpuWallpaperCache {
    entry: Option<UploadedWallpaper>,
}

impl GpuWallpaperCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entry = None;
    }

    fn matches(&self, generation: u64, ctx: &ContextId<GlesTexture>) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|e| e.generation == generation && &e.context_id == ctx)
    }
}

/// Strictly bounded cache of CPU-backed `MemoryRenderBuffer`s (cursor cache, SSD titlebars)
/// plus zero-copy GPU texture handles for closing animations and GPU-resident overlays.
pub struct SceneBufferCache {
    cursor_cache: CursorCache,
    decorations: DecorationCache,
    overlay_tex: Option<UploadedOverlay>,
    overview_header_tex: Option<UploadedOverlay>,
    overview_hover_tex: Option<(UploadedOverlay, f32, f32)>,
    overview_scrim_buffers: HashMap<String, SolidColorBuffer>,
    overview_scrim_params: HashMap<String, (Size<i32, Logical>, [f32; 4])>,
    overview_card_ids: Vec<Id>,
    overview_card_shader_ids: Vec<(u64, Id)>,
    overview_card_fallback_buffers: Vec<SolidColorBuffer>,
    output_geo_cache: HashMap<String, (u32, u32)>,
    dim_buffers: HashMap<String, SolidColorBuffer>,
    dim_buffer_params: HashMap<String, (Size<i32, Logical>, [f32; 4])>,
    window_shader_ids: HashMap<u64, (u64, Id)>,
    window_snapshot_keys: HashMap<u64, (CommitCounter, RectI32)>,
    popup_snapshot_keys: HashMap<u64, (CommitCounter, RectI32)>,
    layer_snapshot_keys: HashMap<String, (CommitCounter, RectI32)>,
    live_windows: HashMap<u64, CachedSurfaceSnapshot>,
    closing_windows: HashMap<u64, CachedSurfaceSnapshot>,
    live_popups: HashMap<u64, CachedSurfaceSnapshot>,
    closing_popups: HashMap<u64, CachedSurfaceSnapshot>,
    live_layers: HashMap<String, CachedSurfaceSnapshot>,
    closing_layers: HashMap<String, CachedSurfaceSnapshot>,
}

struct UploadedOverlay {
    version: u64,
    id: Id,
    context_id: ContextId<GlesTexture>,
    texture: GlesTexture,
    width: u32,
    height: u32,
}

impl UploadedOverlay {
    fn matches(&self, version: u64, ctx: &ContextId<GlesTexture>) -> bool {
        self.version == version && &self.context_id == ctx
    }
}

impl Default for SceneBufferCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneBufferCache {
    pub fn new() -> Self {
        Self {
            cursor_cache: CursorCache::new(),
            decorations: DecorationCache::new(),
            overlay_tex: None,
            overview_header_tex: None,
            overview_hover_tex: None,
            overview_scrim_buffers: HashMap::new(),
            overview_scrim_params: HashMap::new(),
            overview_card_ids: Vec::new(),
            overview_card_shader_ids: Vec::new(),
            overview_card_fallback_buffers: Vec::new(),
            output_geo_cache: HashMap::new(),
            dim_buffers: HashMap::new(),
            dim_buffer_params: HashMap::new(),
            window_shader_ids: HashMap::new(),
            window_snapshot_keys: HashMap::new(),
            popup_snapshot_keys: HashMap::new(),
            layer_snapshot_keys: HashMap::new(),
            live_windows: HashMap::new(),
            closing_windows: HashMap::new(),
            live_popups: HashMap::new(),
            closing_popups: HashMap::new(),
            live_layers: HashMap::new(),
            closing_layers: HashMap::new(),
        }
    }

    pub fn clear_overlay(&mut self) {
        self.overlay_tex = None;
        self.overview_header_tex = None;
        self.overview_hover_tex = None;
        self.overview_card_shader_ids.clear();
        self.overview_card_fallback_buffers.clear();
    }

    pub fn clear_overview_gpu_state(&mut self, out_name: &str) {
        self.overview_header_tex = None;
        self.overview_hover_tex = None;
        self.overview_card_shader_ids.clear();
        self.overview_scrim_buffers.remove(out_name);
        self.overview_card_fallback_buffers.clear();
    }

    pub fn retain_outputs(&mut self, names: &[String]) {
        self.output_geo_cache.retain(|k, _| names.iter().any(|n| n == k));
        self.dim_buffers.retain(|k, _| names.iter().any(|n| n == k));
        self.overview_scrim_buffers.retain(|k, _| names.iter().any(|n| n == k));
    }

    pub fn entry_count(&self) -> u64 {
        let mut n = self.cursor_cache.entry_count().max(1);
        if self.overlay_tex.is_some() {
            n += 1;
        }
        if self.overview_header_tex.is_some() {
            n += 1;
        }
        if self.overview_hover_tex.is_some() {
            n += 1;
        }
        n
    }

    /// Promotes newly-closing live handles into closing maps and evicts completed closing snapshots.
    fn sync_closing_snapshots(&mut self, anims: &AnimationManager) {
        let closing_win_ids: Vec<u64> = anims.closing_windows().map(|a| a.id).collect();
        for id in &closing_win_ids {
            if !self.closing_windows.contains_key(id) {
                if let Some(snap) = self.live_windows.remove(id) {
                    self.closing_windows.insert(*id, snap);
                }
            }
        }
        self.closing_windows.retain(|id, _| anims.has_closing_window(*id));

        let closing_pop_ids: Vec<u64> = anims.closing_popups().map(|a| a.surface_key).collect();
        for id in &closing_pop_ids {
            if !self.closing_popups.contains_key(id) {
                if let Some(snap) = self.live_popups.remove(id) {
                    self.closing_popups.insert(*id, snap);
                }
            }
        }
        self.closing_popups.retain(|id, _| anims.has_closing_popup(*id));

        let closing_layer_keys: Vec<String> = anims.closing_layers().map(|a| a.key.clone()).collect();
        for key in &closing_layer_keys {
            if !self.closing_layers.contains_key(key) {
                if let Some(snap) = self.live_layers.remove(key) {
                    self.closing_layers.insert(key.clone(), snap);
                } else if let Some(prefix) = key.strip_suffix("::ringo-notch-collapse") {
                    // Notch collapse morph clones the last expanded `ringo-notch` frame while the live pill stays visible.
                    let src_key = format!("{prefix}::ringo-notch");
                    if let Some(snap) = self.live_layers.get(&src_key).cloned() {
                        self.closing_layers.insert(key.clone(), snap);
                    }
                }
            }
        }
        self.closing_layers.retain(|k, _| anims.has_closing_layer(k));
    }
}

fn snapshot_from_elements(
    els: &[WaylandSurfaceRenderElement<GlesRenderer>],
    scale: Scale<f64>,
    fallback_bounds: RectI32,
    content_bounds: RectI32,
    corner_radius: f32,
    is_csd: bool,
) -> Option<CachedSurfaceSnapshot> {
    let mut parts = Vec::with_capacity(els.len());
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for el in els {
        let WaylandSurfaceTexture::Texture(tex) = el.texture() else {
            continue;
        };
        let geo_phys = el.geometry(scale);
        let geo_log = geo_phys.to_f64().to_logical(scale);
        let buf_log = el.buffer_size();
        let tex_sz = tex.size();
        let buffer_scale = if buf_log.w > 0 {
            (tex_sz.w / buf_log.w).max(1)
        } else {
            1
        };
        let lsize: Size<i32, Logical> = (
            geo_log.size.w.round().max(1.0) as i32,
            geo_log.size.h.round().max(1.0) as i32,
        )
            .into();
        let lx = geo_log.loc.x.round() as i32;
        let ly = geo_log.loc.y.round() as i32;
        min_x = min_x.min(lx);
        min_y = min_y.min(ly);
        max_x = max_x.max(lx + lsize.w);
        max_y = max_y.max(ly + lsize.h);

        parts.push(CachedSurfacePart {
            id: Id::new(),
            texture: tex.clone(),
            rel_loc: geo_log.loc,
            logical_size: lsize,
            src_logical: el.view().src,
            src_buf: el.src(),
            buffer_scale,
            transform: el.transform(),
        });
    }

    if parts.is_empty() {
        return None;
    }
    let bounds = if min_x < max_x && min_y < max_y {
        RectI32::new(min_x, min_y, max_x - min_x, max_y - min_y)
    } else {
        fallback_bounds
    };
    let eff_content = if !content_bounds.is_empty() {
        content_bounds
    } else {
        bounds
    };
    Some(CachedSurfaceSnapshot {
        parts,
        bounds,
        content_bounds: eff_content,
        corner_radius,
        is_csd,
    })
}

/// Computes cropped logical source rectangle and normalized texture UV rectangle so CSD
/// transparent drop-shadow padding around `content_rect_rel` is excluded during morphs.
pub(crate) fn compute_cropped_texture_src(
    el_geo_log: Rectangle<f64, Logical>,
    view_src: Rectangle<f64, Logical>,
    src_buf: Rectangle<f64, BufferCoord>,
    tex_size: Size<i32, BufferCoord>,
    content_rect_rel: RectI32,
) -> (Rectangle<f64, Logical>, [f32; 4]) {
    let tw = tex_size.w.max(1) as f64;
    let th = tex_size.h.max(1) as f64;
    let uncropped_uv = [
        (src_buf.loc.x / tw) as f32,
        (src_buf.loc.y / th) as f32,
        (src_buf.size.w / tw) as f32,
        (src_buf.size.h / th) as f32,
    ];

    if content_rect_rel.is_empty()
        || el_geo_log.size.w <= 1.0
        || el_geo_log.size.h <= 1.0
        || view_src.size.w <= 0.0
        || view_src.size.h <= 0.0
        || src_buf.size.w <= 0.0
        || src_buf.size.h <= 0.0
    {
        return (view_src, uncropped_uv);
    }

    let c_left = content_rect_rel.x as f64;
    let c_top = content_rect_rel.y as f64;
    let c_right = content_rect_rel.x2() as f64;
    let c_bottom = content_rect_rel.y2() as f64;

    let e_left = el_geo_log.loc.x;
    let e_top = el_geo_log.loc.y;
    let e_right = el_geo_log.loc.x + el_geo_log.size.w;
    let e_bottom = el_geo_log.loc.y + el_geo_log.size.h;

    if c_left < e_left - 2.0
        || c_top < e_top - 2.0
        || c_right > e_right + 2.0
        || c_bottom > e_bottom + 2.0
    {
        return (view_src, uncropped_uv);
    }

    let left_frac = ((c_left - e_left) / el_geo_log.size.w).clamp(0.0, 1.0);
    let top_frac = ((c_top - e_top) / el_geo_log.size.h).clamp(0.0, 1.0);
    let w_frac = (content_rect_rel.width as f64 / el_geo_log.size.w).clamp(0.0, 1.0 - left_frac);
    let h_frac = (content_rect_rel.height as f64 / el_geo_log.size.h).clamp(0.0, 1.0 - top_frac);
    if w_frac <= 0.01 || h_frac <= 0.01 {
        return (view_src, uncropped_uv);
    }

    let cropped_view = Rectangle::new(
        (
            view_src.loc.x + view_src.size.w * left_frac,
            view_src.loc.y + view_src.size.h * top_frac,
        )
            .into(),
        (view_src.size.w * w_frac, view_src.size.h * h_frac).into(),
    );
    let cropped_buf: Rectangle<f64, BufferCoord> = Rectangle::new(
        (
            src_buf.loc.x + src_buf.size.w * left_frac,
            src_buf.loc.y + src_buf.size.h * top_frac,
        )
            .into(),
        (src_buf.size.w * w_frac, src_buf.size.h * h_frac).into(),
    );
    let uv = [
        (cropped_buf.loc.x / tw) as f32,
        (cropped_buf.loc.y / th) as f32,
        (cropped_buf.size.w / tw) as f32,
        (cropped_buf.size.h / th) as f32,
    ];
    (cropped_view, uv)
}

fn push_transformed_surface_elements(
    els: Vec<WaylandSurfaceRenderElement<GlesRenderer>>,
    bounds: RectI32,
    tf: SurfaceTransform,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) {
    if tf.alpha <= 0.002 {
        return;
    }
    let has_scale = (tf.scale_x - 1.0).abs() > 1e-4 || (tf.scale_y - 1.0).abs() > 1e-4;
    let delta_phys: Point<i32, Physical> = Point::<f64, Logical>::from((tf.translate.0 as f64, tf.translate.1 as f64))
        .to_physical_precise_round(scale);
    let has_translate = delta_phys.x != 0 || delta_phys.y != 0;

    if !has_scale && !has_translate {
        for el in els {
            out.push(el.into());
        }
        return;
    }

    let origin_phys: Point<i32, Physical> = Point::<f64, Logical>::from((
        bounds.x as f64 + bounds.width.max(1) as f64 * tf.pivot.0 as f64,
        bounds.y as f64 + bounds.height.max(1) as f64 * tf.pivot.1 as f64,
    ))
    .to_physical_precise_round(scale);
    let s_vec = Scale::from((tf.scale_x.max(0.01) as f64, tf.scale_y.max(0.01) as f64));

    for el in els {
        if has_scale && has_translate {
            let rescaled = RescaleRenderElement::from_element(el, origin_phys, s_vec);
            out.push(RelocateRenderElement::from_element(rescaled, delta_phys, Relocate::Relative).into());
        } else if has_scale {
            out.push(RescaleRenderElement::from_element(el, origin_phys, s_vec).into());
        } else {
            out.push(RelocateRenderElement::from_element(el, delta_phys, Relocate::Relative).into());
        }
    }
}

fn push_transformed_memory_element(
    elem: MemoryRenderBufferRenderElement<GlesRenderer>,
    bounds: RectI32,
    tf: SurfaceTransform,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) {
    if tf.alpha <= 0.002 {
        return;
    }
    let has_scale = (tf.scale_x - 1.0).abs() > 1e-4 || (tf.scale_y - 1.0).abs() > 1e-4;
    let delta_phys: Point<i32, Physical> = Point::<f64, Logical>::from((tf.translate.0 as f64, tf.translate.1 as f64))
        .to_physical_precise_round(scale);
    let has_translate = delta_phys.x != 0 || delta_phys.y != 0;

    if !has_scale && !has_translate {
        out.push(elem.into());
        return;
    }

    let origin_phys: Point<i32, Physical> = Point::<f64, Logical>::from((
        bounds.x as f64 + bounds.width.max(1) as f64 * tf.pivot.0 as f64,
        bounds.y as f64 + bounds.height.max(1) as f64 * tf.pivot.1 as f64,
    ))
    .to_physical_precise_round(scale);
    let s_vec = Scale::from((tf.scale_x.max(0.01) as f64, tf.scale_y.max(0.01) as f64));

    if has_scale && has_translate {
        let rescaled = RescaleRenderElement::from_element(elem, origin_phys, s_vec);
        out.push(RelocateRenderElement::from_element(rescaled, delta_phys, Relocate::Relative).into());
    } else if has_scale {
        out.push(RescaleRenderElement::from_element(elem, origin_phys, s_vec).into());
    } else {
        out.push(RelocateRenderElement::from_element(elem, delta_phys, Relocate::Relative).into());
    }
}

fn push_transformed_snapshot(
    renderer: &GlesRenderer,
    snap: &CachedSurfaceSnapshot,
    tf: SurfaceTransform,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) {
    push_transformed_snapshot_with_origin(renderer, snap, snap.bounds, tf, scale, out);
}

fn push_transformed_snapshot_with_origin(
    renderer: &GlesRenderer,
    snap: &CachedSurfaceSnapshot,
    origin_bounds: RectI32,
    tf: SurfaceTransform,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) {
    if tf.alpha <= 0.002 || snap.parts.is_empty() {
        return;
    }
    let origin_phys: Point<i32, Physical> = Point::<f64, Logical>::from((
        origin_bounds.x as f64 + origin_bounds.width.max(1) as f64 * tf.pivot.0 as f64,
        origin_bounds.y as f64 + origin_bounds.height.max(1) as f64 * tf.pivot.1 as f64,
    ))
    .to_physical_precise_round(scale);
    let delta_phys: Point<i32, Physical> = Point::<f64, Logical>::from((tf.translate.0 as f64, tf.translate.1 as f64))
        .to_physical_precise_round(scale);
    let has_scale = (tf.scale_x - 1.0).abs() > 1e-4 || (tf.scale_y - 1.0).abs() > 1e-4;
    let has_translate = delta_phys.x != 0 || delta_phys.y != 0;
    let s_vec = Scale::from((tf.scale_x.max(0.01) as f64, tf.scale_y.max(0.01) as f64));
    let ctx_id = renderer.context_id();

    for part in &snap.parts {
        let loc_phys = part.rel_loc.to_physical(scale);
        let tex_el = TextureRenderElement::from_static_texture(
            part.id.clone(),
            ctx_id.clone(),
            loc_phys,
            part.texture.clone(),
            part.buffer_scale,
            part.transform,
            Some(tf.alpha.clamp(0.0, 1.0)),
            Some(part.src_logical),
            Some(part.logical_size),
            None,
            Kind::Unspecified,
        );
        if has_scale && has_translate {
            let rescaled = RescaleRenderElement::from_element(tex_el, origin_phys, s_vec);
            out.push(RelocateRenderElement::from_element(rescaled, delta_phys, Relocate::Relative).into());
        } else if has_scale {
            out.push(RescaleRenderElement::from_element(tex_el, origin_phys, s_vec).into());
        } else if has_translate {
            let rescaled = RescaleRenderElement::from_element(tex_el, origin_phys, Scale::from(1.0));
            out.push(RelocateRenderElement::from_element(rescaled, delta_phys, Relocate::Relative).into());
        } else {
            out.push(tex_el.into());
        }
    }
}

fn push_magic_lamp_elements(
    renderer: &GlesRenderer,
    shaders: &RingoShaders,
    els: &[WaylandSurfaceRenderElement<GlesRenderer>],
    win_rect: RectI32,
    icon_rect: RectI32,
    progress: f32,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) {
    let p = progress.clamp(0.0, 1.0);
    let k = (p / 0.30).clamp(0.0, 1.0);
    let j = ((p - 0.30) / 0.70).clamp(0.0, 1.0);

    let win_x = win_rect.x as f32;
    let win_y = win_rect.y as f32;
    let win_w = win_rect.width.max(4) as f32;
    let win_h = win_rect.height.max(4) as f32;

    let icon_x = icon_rect.x as f32;
    let icon_y = icon_rect.y as f32;
    let icon_w = icon_rect.width.max(24) as f32;
    let icon_h = icon_rect.height.max(24) as f32;

    let icon_bot = (icon_y + icon_h * 0.5).max(win_y + 4.0);
    let dst_top = ringo_ipc::motion::lerp(win_y, icon_y.min(icon_bot - 2.0), j);
    let dst_bot = ringo_ipc::motion::lerp(win_y + win_h, icon_bot, k).max(dst_top + 2.0);
    let dst_left = win_x.min(icon_x) - 2.0;
    let dst_right = (win_x + win_w).max(icon_x + icon_w) + 2.0;
    let dst_w = (dst_right - dst_left).max(4.0);
    let dst_h = (dst_bot - dst_top).max(2.0);

    let dst_loc_phys = Point::<f64, Logical>::from((dst_left as f64, dst_top as f64)).to_physical(scale);
    let dst_size_log: Size<i32, Logical> = (dst_w.round() as i32, dst_h.round() as i32).into();
    let ctx_id = renderer.context_id();

    // Only warp primary/full-window elements (avoid blowing up tiny child subsurfaces like
    // video/popover layers to full `dst_rect` during the 420ms genie warp).
    let primary_min_w = (win_w * 0.45).max(16.0);
    let primary_min_h = (win_h * 0.45).max(16.0);
    let has_large = els.iter().any(|el| {
        let sz = el.geometry(scale).size;
        (sz.w as f32 / scale.x as f32) >= primary_min_w
            && (sz.h as f32 / scale.y as f32) >= primary_min_h
    });

    for el in els {
        if has_large {
            let sz = el.geometry(scale).size;
            if (sz.w as f32 / scale.x as f32) < primary_min_w
                || (sz.h as f32 / scale.y as f32) < primary_min_h
            {
                continue;
            }
        }
        let WaylandSurfaceTexture::Texture(tex) = el.texture() else {
            continue;
        };
        let tex_sz = tex.size();
        let tw = tex_sz.w.max(1) as f32;
        let th = tex_sz.h.max(1) as f32;
        let src_buf = el.src();
        let uv_rect = [
            src_buf.loc.x as f32 / tw,
            src_buf.loc.y as f32 / th,
            src_buf.size.w as f32 / tw,
            src_buf.size.h as f32 / th,
        ];
        let y_sign = if tex.is_y_inverted() { -1.0_f32 } else { 1.0_f32 };
        let buf_log = el.buffer_size();
        let buf_scale = if buf_log.w > 0 {
            (tex_sz.w / buf_log.w).max(1)
        } else {
            1
        };

        let tex_el = TextureRenderElement::from_static_texture(
            el.id().clone(),
            ctx_id.clone(),
            dst_loc_phys,
            tex.clone(),
            buf_scale,
            el.transform(),
            Some(1.0),
            Some(el.view().src),
            Some(dst_size_log),
            None,
            Kind::Unspecified,
        );
        let shader_el = RingoShaderElement::from_texture(
            Id::new(),
            tex_el,
            tex.clone(),
            shaders.magic_lamp.clone(),
            [
                Uniform::new("progress", p),
                Uniform::new("win_rect", [win_x, win_y, win_w, win_h]),
                Uniform::new("icon_rect", [icon_x, icon_y, icon_w, icon_h]),
                Uniform::new("dst_rect", [dst_left, dst_top, dst_w, dst_h]),
                Uniform::new("uv_rect", uv_rect),
                Uniform::new("y_sign", y_sign),
                Uniform::new("y_sign", y_sign),
                Uniform::new("y_sign", y_sign),
            ],
            6,
            [None, None],
        );
        out.push(shader_el.into());
    }
}

/// Builds the front-to-back render element list for `output`.
pub fn compose_output_elements(
    state: &mut RingoState,
    renderer: &mut GlesRenderer,
    shaders: &RingoShaders,
    output: &Output,
    cache: &mut SceneBufferCache,
    gpu_wallpaper: &mut GpuWallpaperCache,
) -> Vec<RingoRenderElement> {
    let now = Instant::now();
    crate::protocols::reposition_active_im_popups(state);
    cache.sync_closing_snapshots(&state.animations);

    let mut elements: Vec<RingoRenderElement> = Vec::new();
    let out_name = output.name();
    let out_geo = state
        .space
        .output_geometry(output)
        .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1920, 1080).into()));
    let scale = Scale::from(output.current_scale().fractional_scale());
    let out_w = out_geo.size.w.max(1) as u32;
    let out_h = out_geo.size.h.max(1) as u32;
    cache.output_geo_cache.insert(out_name.clone(), (out_w, out_h));

    // 1. Cursor (topmost, `Kind::Cursor` so DrmCompositor promotes it to the HW cursor plane).
    let ptr_rel = Point::<f64, Logical>::from((
        state.pointer_location.x - out_geo.loc.x as f64,
        state.pointer_location.y - out_geo.loc.y as f64,
    ));
    if ptr_rel.x >= -64.0
        && ptr_rel.y >= -64.0
        && ptr_rel.x <= out_geo.size.w as f64 + 64.0
        && ptr_rel.y <= out_geo.size.h as f64 + 64.0
    {
        let scale_int = output.current_scale().integer_scale().max(1);
        match &state.cursor_status {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surf) => {
                if surf.alive() {
                    let hot = surface_cursor_hotspot(surf);
                    let cur_loc = Point::<f64, Logical>::from((
                        ptr_rel.x - hot.x as f64,
                        ptr_rel.y - hot.y as f64,
                    ))
                    .to_physical_precise_round(scale);
                    let mut cur_els: Vec<RingoRenderElement> = render_elements_from_surface_tree(
                        renderer,
                        surf,
                        cur_loc,
                        scale,
                        1.0,
                        Kind::Cursor,
                    );
                    elements.append(&mut cur_els);
                } else {
                    let cached = cache
                        .cursor_cache
                        .get_or_load(smithay::input::pointer::CursorIcon::Default, scale_int);
                    let cur_loc = Point::<f64, Logical>::from((
                        ptr_rel.x - cached.hotspot.x as f64,
                        ptr_rel.y - cached.hotspot.y as f64,
                    ))
                    .to_physical(scale);
                    if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        cur_loc,
                        &cached.buffer,
                        None,
                        None,
                        None,
                        Kind::Cursor,
                    ) {
                        elements.push(elem.into());
                    }
                }
            }
            CursorImageStatus::Named(icon) => {
                let cached = cache.cursor_cache.get_or_load(*icon, scale_int);
                let cur_loc = Point::<f64, Logical>::from((
                    ptr_rel.x - cached.hotspot.x as f64,
                    ptr_rel.y - cached.hotspot.y as f64,
                ))
                .to_physical(scale);
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    cur_loc,
                    &cached.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                ) {
                    elements.push(elem.into());
                }
            }
        }
        if let Some(ref icon) = state.dnd_icon {
            if icon.alive() {
                let dnd_loc = ptr_rel.to_physical_precise_round(scale);
                let mut dnd_els: Vec<RingoRenderElement> = render_elements_from_surface_tree(
                    renderer,
                    icon,
                    dnd_loc,
                    scale,
                    0.88,
                    Kind::Unspecified,
                );
                elements.append(&mut dnd_els);
            }
        }
    }

    let cursor_el_count = elements.len();
    let out_geo_rect = RectI32::new(out_geo.loc.x, out_geo.loc.y, out_geo.size.w, out_geo.size.h);

    // 2. Session lock: NEVER expose client windows while locked!
    if state.overlays.locked {
        if let Some(lock_surf) = state.lock_surfaces.get(&out_name) {
            let mut lock_els: Vec<RingoRenderElement> = render_elements_from_surface_tree(
                renderer,
                lock_surf.wl_surface(),
                (0, 0),
                scale,
                1.0,
                Kind::Unspecified,
            );
            elements.append(&mut lock_els);
        } else {
            append_overlay_element(state, renderer, &out_name, out_geo_rect, scale, 1.0, cache, &mut elements);
        }
        append_wallpaper_element(state, renderer, out_w, out_h, scale, gpu_wallpaper, &mut elements);
        apply_output_brightness(state, &out_name, out_geo, scale, cache, &mut elements);
        return elements;
    }

    // Determine active workspace & unified 全体ビュー (AllWorkspaces) spatial camera homothety.
    let out_ws = state.workspace_for_output(&out_name);
    let ov_p = if state.animations.enabled {
        state.animations.overview_eased()
    } else if state.overlays.overview_active {
        1.0
    } else {
        0.0
    };
    let in_overview = state.overlays.overview_active
        || (!state.overlays.any_active() && ov_p > 0.001);

    let all_ws_layout = if in_overview {
        let win_ws = state.visible_window_workspaces();
        let ws_snaps = state.workspaces.snapshots(&win_ws);
        let grid = crate::render::overlay::compute_all_workspaces_grid(
            out_w as f32,
            out_h as f32,
            &ws_snaps,
        );
        let camera = compute_all_workspaces_camera(
            out_w as f32,
            out_h as f32,
            grid.cell_for_workspace(out_ws),
            ov_p,
        );
        let mut mon_geos: HashMap<String, RectI32> = HashMap::new();
        for o in &state.outputs {
            if let Some(g) = state.space.output_geometry(o) {
                mon_geos.insert(o.name(), RectI32::new(g.loc.x, g.loc.y, g.size.w, g.size.h));
            }
        }
        Some((grid, mon_geos, camera))
    } else {
        cache.clear_overview_gpu_state(&out_name);
        None
    };

    // 3. Determine active/fading compositor overlay Z-band:
    //    - Modal Switcher & Snap Layouts draw ABOVE chrome (`Layer::Overlay` / `Layer::Top`).
    //    - 全体ビュー, App Grid, Tile Drag Preview & Snap Assist draw BELOW the Top Menu Bar so
    //      the macOS Menu Bar & Left Workspace Bar stay crisp and interactive.
    let active_here = state.overlays.has_active_for_output(&out_name);
    let instant_here = state.overlays.is_instant_overlay_for_output(&out_name);
    let ov_alpha = if in_overview {
        ringo_ipc::motion::ease_out_quad((ov_p / 0.55).clamp(0.0, 1.0))
    } else if instant_here {
        1.0
    } else if active_here {
        if state.animations.enabled {
            state.animations.overlay_eased().max(0.02)
        } else {
            1.0
        }
    } else if state.animations.enabled {
        state.animations.overlay_eased()
    } else {
        0.0
    };
    let should_draw_overlay = in_overview
        || active_here
        || (ov_alpha > 0.005 && cache.overlay_tex.is_some());
    let overlay_above_chrome = state.overlays.switcher_active
        || state.overlays.snap_layout_modal.is_some()
        || state.overlays.mouse_gesture.is_some();

    if should_draw_overlay && overlay_above_chrome {
        append_overlay_element(state, renderer, &out_name, out_geo_rect, scale, ov_alpha, cache, &mut elements);
    } else if !should_draw_overlay {
        cache.clear_overlay();
    }

    // Determine if this output currently shows an effective fullscreen window
    // (explicit fullscreen OR borderless full-output X11/Steam/VM surface).
    let monitor_fullscreen = state.output_has_effective_fullscreen(&out_name);

    let mut seen_popups: HashSet<u64> = HashSet::new();
    let mut seen_layers: HashSet<String> = HashSet::new();

    // 4. Layer::Overlay (Dock, Control Center, Notch, Notification Center, OSD, Dialogs) + popups.
    append_layer_elements(
        state,
        renderer,
        output,
        &out_name,
        Layer::Overlay,
        scale,
        now,
        None,
        cache,
        &mut seen_popups,
        &mut seen_layers,
        &mut elements,
    );

    // 5. Layer::Top (Top menu bar panel — stays crisp above 全体ビュー & hidden on fullscreen) + popups.
    if !monitor_fullscreen {
        append_layer_elements(
            state,
            renderer,
            output,
            &out_name,
            Layer::Top,
            scale,
            now,
            None,
            cache,
            &mut seen_popups,
            &mut seen_layers,
            &mut elements,
        );
    }

    let mut seen_windows: HashSet<u64> = HashSet::new();
    let scale_int = output.current_scale().integer_scale().max(1);
    let maximize_with_gap = state.tiling.settings.maximize_with_gap;
    let active_overview_drag = if state.overlays.overview_active {
        state
            .overlays
            .overview_drag
            .as_ref()
            .filter(|d| d.dragging)
            .cloned()
    } else {
        None
    };

    // 5a. Actively dragged Mission Control Overview window renders ABOVE the Overview scrim &
    //     Spaces strip (still BELOW the Top Menu Bar and Dock/Overlay chrome) so it never clips.
    if let Some(ref drag) = active_overview_drag {
        let dragged_entry = state
            .space
            .elements()
            .find_map(|space_win| {
                let rw = state
                    .ringo_window_for_space_elem(space_win)
                    .filter(|rw| rw.id == drag.window_id && rw.wl_surface().is_some())?;
                let (last_rect, tiled_state) = rw
                    .meta
                    .lock()
                    .map(|m| (m.last_rect, m.tiled))
                    .unwrap_or((RectI32::default(), ringo_ipc::TiledState::None));
                let title = rw.title();
                let ssd_h = rw.ssd_height();
                let is_maximized_flush =
                    tiled_state == ringo_ipc::TiledState::Maximized && !maximize_with_gap;
                Some((
                    space_win.clone(),
                    title,
                    ssd_h,
                    is_maximized_flush,
                    last_rect,
                ))
            });
        if let Some((space_win, title, ssd_h, is_maximized_flush, last_rect)) = dragged_entry {
            seen_windows.insert(drag.window_id);
            if let Some(elem_loc) = state.space.element_location(&space_win) {
                let win_geo = space_win.geometry();
                let rel_log = Point::<f64, Logical>::from((
                    (elem_loc.x - win_geo.loc.x - out_geo.loc.x) as f64,
                    (elem_loc.y - win_geo.loc.y - out_geo.loc.y) as f64,
                ));
                let rel_phys = rel_log.to_physical_precise_round(scale);
                let win_geo_size = win_geo.size;
                let content_w = if win_geo_size.w > 0 {
                    win_geo_size.w
                } else {
                    last_rect.width.max(64)
                };
                let content_h = if win_geo_size.h > 0 {
                    win_geo_size.h
                } else {
                    (last_rect.height - ssd_h).max(64)
                };
                let outer_w = content_w;
                let outer_h = content_h + ssd_h;
                let outer_rect_rel = RectI32::new(
                    elem_loc.x - out_geo.loc.x,
                    elem_loc.y - ssd_h - out_geo.loc.y,
                    outer_w,
                    outer_h,
                );
                let (center_local_x, center_local_y, eff_scale, alpha) =
                    crate::render::overlay::compute_overview_drag_transform(drag, out_geo_rect);
                let half_w = outer_w as f32 * eff_scale * 0.5;
                let half_h = outer_h as f32 * eff_scale * 0.5;
                if center_local_x + half_w >= -16.0
                    && center_local_x - half_w <= out_w as f32 + 16.0
                    && center_local_y + half_h >= -16.0
                    && center_local_y - half_h <= out_h as f32 + 16.0
                {
                    let cur_cx = outer_rect_rel.x as f32 + outer_w as f32 * 0.5;
                    let cur_cy = outer_rect_rel.y as f32 + outer_h as f32 * 0.5;
                    let tf = SurfaceTransform {
                        scale_x: eff_scale,
                        scale_y: eff_scale,
                        pivot: (0.5, 0.5),
                        translate: (center_local_x - cur_cx, center_local_y - cur_cy),
                        alpha,
                    };
                    let raw_els: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                        space_win.render_elements(renderer, rel_phys, scale, alpha);
                    let ssd_titlebar_el = if ssd_h > 0 {
                        let key = TitlebarKey {
                            width: outer_w.max(64),
                            scale_int,
                            title,
                            focused: state.focused_window_id == Some(drag.window_id),
                            appearance: state.glass_config.appearance,
                            cluster_hovered: false,
                            hovered_button: None,
                            square_top: is_maximized_flush,
                        };
                        let buf_opt = cache.decorations.get_or_rasterize(
                            drag.window_id,
                            key,
                            &mut state.font_system,
                            &mut state.swash_cache,
                        );
                        let tb_loc_phys = Point::<f64, Logical>::from((
                            outer_rect_rel.x as f64,
                            outer_rect_rel.y as f64,
                        ))
                        .to_physical(scale);
                        let tb_size_log: Size<i32, Logical> = (outer_w.max(64), ssd_h).into();
                        buf_opt.and_then(|buf| {
                            MemoryRenderBufferRenderElement::from_buffer(
                                renderer,
                                tb_loc_phys,
                                buf,
                                Some(alpha),
                                None,
                                Some(tb_size_log),
                                Kind::Unspecified,
                            )
                            .ok()
                        })
                    } else {
                        None
                    };
                    push_transformed_surface_elements(
                        raw_els,
                        outer_rect_rel,
                        tf,
                        scale,
                        &mut elements,
                    );
                    if let Some(tb_el) = ssd_titlebar_el {
                        push_transformed_memory_element(
                            tb_el,
                            outer_rect_rel,
                            tf,
                            scale,
                            &mut elements,
                        );
                    }
                }
            }
        }
    }

    // 5b. Below-chrome compositor overlays:
    //     - In 全体ビュー: Screen-space Header HUD (slides smoothly from under 32px Menu Bar),
    //       then World-space Grid Chrome zoomed in lockstep with the camera homothety.
    //     - Outside 全体ビュー: App Grid, Tile Drag Preview, Snap Assist.
    if let Some((_, _, ref camera)) = all_ws_layout {
        append_all_workspaces_chrome_elements(
            state,
            renderer,
            &out_name,
            out_geo_rect,
            scale,
            ov_p,
            *camera,
            cache,
            &mut elements,
        );
    } else if should_draw_overlay && !overlay_above_chrome {
        append_overlay_element(
            state,
            renderer,
            &out_name,
            out_geo_rect,
            scale,
            ov_alpha,
            cache,
            &mut elements,
        );
    }

    // 6a. Override-redirect X11 popups/tooltips/IME candidates.
    for or_x11 in state.override_redirect_x11.iter().rev() {
        if let Some(wl) = or_x11.wl_surface() {
            let g = or_x11.geometry();
            let loc = Point::<f64, Logical>::from((
                (g.loc.x - out_geo.loc.x) as f64,
                (g.loc.y - out_geo.loc.y) as f64,
            ))
            .to_physical_precise_round(scale);
            let mut or_els: Vec<RingoRenderElement> =
                render_elements_from_surface_tree(renderer, &wl, loc, scale, 1.0, Kind::Unspecified);
            elements.append(&mut or_els);
        }
    }

    // 6b. Closing window snapshots (140ms macOS close or 320ms iOS launcher return morph).
    let closing_win_list: Vec<_> = state
        .animations
        .closing_windows()
        .filter(|cw| {
            (cw.output_name.is_empty() || cw.output_name == out_name) && cw.workspace == out_ws
        })
        .cloned()
        .collect();
    for cw in &closing_win_list {
        if let Some(snap) = cache.closing_windows.get(&cw.id) {
            if let Some(target_abs) = cw.launcher_target.filter(|_| !cw.is_spotlight) {
                let end_rect_rel = RectI32::new(
                    target_abs.x - out_geo.loc.x,
                    target_abs.y - out_geo.loc.y,
                    target_abs.width,
                    target_abs.height,
                );
                if let Some(morph) =
                    cw.launcher_morph_sample_rel(now, snap.content_bounds, end_rect_rel)
                {
                    if !push_launcher_morph_snapshot(
                        renderer,
                        shaders,
                        snap,
                        morph,
                        state.glass_config.appearance,
                        scale,
                        &mut elements,
                    ) && morph.alpha > 0.002
                    {
                        let (fx, fy, fw, fh) = morph.rect_f;
                        let cw_f = snap.content_bounds.width.max(1) as f32;
                        let ch_f = snap.content_bounds.height.max(1) as f32;
                        let fallback_tf = SurfaceTransform {
                            scale_x: (fw / cw_f).clamp(0.01, 4.0),
                            scale_y: (fh / ch_f).clamp(0.01, 4.0),
                            pivot: (0.0, 0.0),
                            translate: (
                                fx - snap.content_bounds.x as f32,
                                fy - snap.content_bounds.y as f32,
                            ),
                            alpha: morph.alpha,
                        };
                        push_transformed_snapshot_with_origin(
                            renderer,
                            snap,
                            snap.content_bounds,
                            fallback_tf,
                            scale,
                            &mut elements,
                        );
                    }
                    continue;
                }
            }
            let tf = cw.sample_transform(now);
            push_transformed_snapshot(renderer, snap, tf, scale, &mut elements);
        }
    }

    // 6c. Active-viewport (and Spaces-transitioning) windows (topmost -> bottommost).
    let ws_transition = state.animations.workspace_progress_2d(now);
    let output_rects = state.ordered_output_rects();

    let pure_fullscreen_candidate = monitor_fullscreen
        && !should_draw_overlay
        && ov_p <= 0.001
        && ws_transition.is_none()
        && closing_win_list.is_empty()
        && elements.len() == cursor_el_count;

    let win_list: Vec<_> = state
        .space
        .elements()
        .rev()
        .filter_map(|space_win| {
            let rw = state
                .ringo_window_for_space_elem(space_win)
                .filter(|rw| rw.wl_surface().is_some())?;
            let (hidden_helper, minimized, ws, sticky, mon, last_rect, tiled_state) = rw
                .meta
                .lock()
                .map(|m| {
                    (
                        m.hidden_helper,
                        m.minimized,
                        m.workspace,
                        m.sticky,
                        m.monitor.clone(),
                        m.last_rect,
                        m.tiled,
                    )
                })
                .unwrap_or((
                    false,
                    false,
                    out_ws,
                    false,
                    String::new(),
                    RectI32::default(),
                    ringo_ipc::TiledState::None,
                ));
            if hidden_helper {
                return None;
            }
            let is_minimizing = state.animations.is_window_minimizing(rw.id);
            if minimized && !is_minimizing {
                return None;
            }
            let app_id = rw.app_id();
            let (ws_offset_x, ws_offset_y) = if in_overview {
                if crate::wm::is_desktop_icons_window(&app_id) {
                    return None;
                }
                (0.0_f32, 0.0_f32)
            } else if sticky {
                (0.0_f32, 0.0_f32)
            } else if let Some((from_ws, to_ws, axis, p)) = ws_transition {
                compute_workspace_slide_offset_2d(
                    ws,
                    from_ws,
                    to_ws,
                    axis,
                    p,
                    &output_rects,
                    out_h as f32,
                )?
            } else if state.is_workspace_visible(ws) {
                (0.0_f32, 0.0_f32)
            } else {
                return None;
            };
            let title = rw.title();
            let is_fs = state.is_window_effective_fullscreen(rw, out_geo);
            let ssd_h = rw.ssd_height();
            let is_maximized_flush =
                tiled_state == ringo_ipc::TiledState::Maximized && !maximize_with_gap;
            Some((
                space_win.clone(),
                rw.id,
                ws,
                mon,
                app_id,
                title,
                is_fs,
                ssd_h,
                is_maximized_flush,
                last_rect,
                ws_offset_x,
                ws_offset_y,
            ))
        })
        .collect();

    let allow_occlusion = !in_overview && ws_transition.is_none();
    let mut occlusion = OcclusionAccumulator::new();
    let critical_pressure = state.pressure_governor.level() == PressureLevel::Critical;

    for (
        space_win,
        win_id,
        win_ws,
        win_mon,
        app_id,
        title,
        is_fs,
        ssd_h,
        is_maximized_flush,
        last_rect,
        ws_offset_x,
        ws_offset_y,
    ) in win_list
    {
        let Some(elem_loc) = state.space.element_location(&space_win) else {
            continue;
        };
        seen_windows.insert(win_id);
        if active_overview_drag
            .as_ref()
            .is_some_and(|d| d.window_id == win_id)
        {
            continue;
        }
        // Subtract CSD window geometry offset (drop-shadow margin) matching Smithay's
        // `Space::render_location() = elem_loc - win.geometry().loc`, so visible window frames
        // align pixel-accurately with tiled/maximized/workarea bounds and hit-testing.
        let win_geo = space_win.geometry();
        let rel_log = Point::<f64, Logical>::from((
            (elem_loc.x - win_geo.loc.x - out_geo.loc.x) as f64,
            (elem_loc.y - win_geo.loc.y - out_geo.loc.y) as f64,
        ));
        let rel_phys = rel_log.to_physical_precise_round(scale);
        let win_geo_size = win_geo.size;
        let content_w = if win_geo_size.w > 0 {
            win_geo_size.w
        } else {
            last_rect.width.max(64)
        };
        let content_h = if win_geo_size.h > 0 {
            win_geo_size.h
        } else {
            (last_rect.height - ssd_h).max(64)
        };
        let content_rect_rel = RectI32::new(
            elem_loc.x - out_geo.loc.x,
            elem_loc.y - out_geo.loc.y,
            content_w,
            content_h,
        );
        let outer_w = content_w;
        let outer_h = content_h + ssd_h;
        let outer_rect_rel = RectI32::new(
            elem_loc.x - out_geo.loc.x,
            elem_loc.y - ssd_h - out_geo.loc.y,
            outer_w,
            outer_h,
        );
        let outer_rect_abs = RectI32::new(elem_loc.x, elem_loc.y - ssd_h, outer_w, outer_h);

        let win_anim = state.animations.get_window(win_id).cloned();

        // Cull windows wholly outside this output's span (keeps cross-bezel drag/slide intact).
        if ov_p <= 0.001 && win_anim.is_none() {
            let vis_left = outer_rect_rel.x as f32 + ws_offset_x;
            let vis_right = vis_left + outer_w as f32;
            let vis_top = outer_rect_rel.y as f32 + ws_offset_y;
            let vis_bottom = vis_top + outer_h as f32;
            if vis_right < -64.0
                || vis_left > out_w as f32 + 64.0
                || vis_bottom < -64.0
                || vis_top > out_h as f32 + 64.0
            {
                continue;
            }
        }

        // Magic Lamp (Genie) GPU shader path for Minimize / Unminimize.
        if let Some(ref anim) = win_anim {
            if let Some(lamp_p) = anim.magic_lamp_progress(now) {
                let raw_els: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                    space_win.render_elements(renderer, rel_phys, scale, 1.0);
                if !raw_els.is_empty() {
                    let icon_rect_rel = anim
                        .dock_target
                        .map(|r| {
                            RectI32::new(
                                (r.x - out_geo.loc.x).clamp(8, out_geo.size.w.saturating_sub(32).max(8)),
                                (r.y - out_geo.loc.y).clamp(8, out_geo.size.h.saturating_sub(16).max(8)),
                                r.width.clamp(28, 96),
                                r.height.clamp(28, 96),
                            )
                        })
                        .unwrap_or_else(|| {
                            RectI32::new(
                                (out_geo.size.w / 2 - 24).max(0),
                                (out_geo.size.h - 56).max(0),
                                48,
                                48,
                            )
                        });
                    push_magic_lamp_elements(
                        renderer,
                        shaders,
                        &raw_els,
                        content_rect_rel,
                        icon_rect_rel,
                        lamp_p,
                        scale,
                        &mut elements,
                    );
                    continue;
                }
            }
        }

        // Compose Map / Spotlight / Geometry + 2D Spaces slide + unified 全体ビュー camera zoom.
        let mut tf = win_anim
            .as_ref()
            .map(|a| a.sample_transform(now, outer_rect_abs))
            .unwrap_or(SurfaceTransform::IDENTITY);
        tf.translate.0 += ws_offset_x;
        tf.translate.1 += ws_offset_y;
        if let Some((ref grid, ref mon_geos, camera)) = all_ws_layout {
            let Some(cell) = grid.cell_for_workspace(win_ws) else {
                continue;
            };
            let win_mon_geo = if !win_mon.is_empty() {
                mon_geos.get(&win_mon).copied().unwrap_or(out_geo_rect)
            } else {
                out_geo_rect
            };
            let (px, py, pw, ph, card_scale) =
                crate::render::overlay::compute_window_rect_in_cell(cell, outer_rect_abs, win_mon_geo);
            let target_cx = px + pw * 0.5;
            let target_cy = py + ph * 0.5;
            let cur_cx = outer_rect_rel.x as f32 + outer_w as f32 * 0.5;
            let cur_cy = outer_rect_rel.y as f32 + outer_h as f32 * 0.5;
            let on_this_output_now =
                win_ws == out_ws && (win_mon.is_empty() || win_mon == out_name);
            tf.pivot = (0.5, 0.5);
            if on_this_output_now {
                let s = ringo_ipc::motion::lerp(1.0, card_scale, ov_p);
                tf.scale_x *= s;
                tf.scale_y *= s;
                tf.translate.0 += (target_cx - cur_cx) * ov_p;
                tf.translate.1 += (target_cy - cur_cy) * ov_p;
            } else {
                let wx = camera.pivot_x + (target_cx - camera.pivot_x) * camera.zoom;
                let wy = camera.pivot_y + (target_cy - camera.pivot_y) * camera.zoom;
                let s = (card_scale * camera.zoom).max(0.02);
                let hw = outer_w as f32 * s * 0.5;
                let hh = outer_h as f32 * s * 0.5;
                if wx + hw < -32.0
                    || wx - hw > out_w as f32 + 32.0
                    || wy + hh < -32.0
                    || wy - hh > out_h as f32 + 32.0
                {
                    continue;
                }
                tf.scale_x *= s;
                tf.scale_y *= s;
                tf.translate.0 += wx - cur_cx;
                tf.translate.1 += wy - cur_cy;
                tf.alpha *= ringo_ipc::motion::ease_out_quad((ov_p / 0.45).clamp(0.0, 1.0));
            }
        }
        if tf.alpha <= 0.002 {
            continue;
        }

        let is_csd = win_geo.loc.x != 0
            || win_geo.loc.y != 0
            || app_id.starts_with("org.gnome.")
            || app_id.starts_with("gnome-")
            || app_id.starts_with("org.ringo.")
            || (app_id.starts_with("org.nixos.") && app_id != "org.nixos.AndroidMirroring");
        let skip_rounding = is_fs || crate::wm::is_desktop_icons_window(&app_id) || is_csd;
        let final_corner_r = if is_fs || (ssd_h > 0 && is_maximized_flush) {
            0.0_f32
        } else if ssd_h > 0 {
            SSD_CORNER_RADIUS
        } else if app_id == "org.nixos.AndroidMirroring" {
            34.0_f32
        } else if is_csd {
            14.0_f32
        } else {
            20.0_f32
        };

        // Skip windows wholly occluded by opaque windows above them.
        if allow_occlusion
            && win_anim.is_none()
            && occlusion.is_occluded(outer_rect_rel)
        {
            continue;
        }

        let raw_els: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
            space_win.render_elements(renderer, rel_phys, scale, tf.alpha.clamp(0.0, 1.0));

        let is_identity_tf = (tf.scale_x - 1.0).abs() <= 1e-4
            && (tf.scale_y - 1.0).abs() <= 1e-4
            && tf.translate.0.abs() <= 0.25
            && tf.translate.1.abs() <= 0.25;
        let skip_direct_scanout_snap = pure_fullscreen_candidate
            && is_fs
            && is_identity_tf
            && tf.alpha >= 0.999
            && ssd_h == 0
            && win_anim.is_none();

        // Capture zero-copy Arc<GlesTexture> snapshot lazily by (CommitCounter, RectI32).
        let keep_snap = !skip_direct_scanout_snap
            && (!critical_pressure || state.focused_window_id == Some(win_id));
        if keep_snap {
            let snap_key = raw_els
                .first()
                .map(|el| (el.current_commit(), content_rect_rel));
            let needs_snap = snap_key.is_some_and(|k| {
                cache.window_snapshot_keys.get(&win_id).copied() != Some(k)
                    || !cache.live_windows.contains_key(&win_id)
            });
            if needs_snap {
                if let Some(snap) = snapshot_from_elements(
                    &raw_els,
                    scale,
                    content_rect_rel,
                    content_rect_rel,
                    final_corner_r,
                    is_csd,
                ) {
                    cache.live_windows.insert(win_id, snap);
                    if let Some(k) = snap_key {
                        cache.window_snapshot_keys.insert(win_id, k);
                    }
                }
            }
        }

        // Prepare SSD titlebar element before pushing client surface so front-to-back order puts
        // client `xdg_popup`s overlapping the titlebar ABOVE the titlebar chrome.
        let ssd_titlebar_el = if ssd_h > 0 {
            let key = TitlebarKey {
                width: outer_w.max(64),
                scale_int,
                title,
                focused: state.focused_window_id == Some(win_id),
                appearance: state.glass_config.appearance,
                cluster_hovered: state.hovered_ssd_cluster == Some(win_id),
                hovered_button: state
                    .hovered_ssd_button
                    .filter(|(id, _)| *id == win_id)
                    .map(|(_, b)| b),
                square_top: is_maximized_flush,
            };
            let buf_opt = cache.decorations.get_or_rasterize(
                win_id,
                key,
                &mut state.font_system,
                &mut state.swash_cache,
            );
            let tb_loc_phys = Point::<f64, Logical>::from((
                outer_rect_rel.x as f64,
                outer_rect_rel.y as f64,
            ))
            .to_physical(scale);
            let tb_size_log: Size<i32, Logical> = (outer_w.max(64), ssd_h).into();
            buf_opt.and_then(|buf| {
                MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    tb_loc_phys,
                    buf,
                    Some(tf.alpha.clamp(0.0, 1.0)),
                    None,
                    Some(tb_size_log),
                    Kind::Unspecified,
                )
                .ok()
            })
        } else {
            None
        };

        // Apply macOS continuous squircle rounded corners + subtle 1px Light/Dark glass border
        // on non-fullscreen, non-CSD-shadowed windows (skipping GNOME/libadwaita apps that draw
        // their own CSD rounded corners & shadows, matching legacy rounded-corners.js), or run
        // the dynamic iOS squircle morph when launching from the App Launcher widget.
        let mut pushed_rounded = false;
        let can_try_round = !skip_rounding
            && is_identity_tf
            && !(ssd_h > 0 && is_maximized_flush)
            && raw_els.len() == 1;

        // Evaluate occlusion from underlying surface BEFORE optionally moving `raw_els[0]` into `RingoShaderElement`.
        let covers_content_for_occ = if allow_occlusion && is_identity_tf && win_anim.is_none() && tf.alpha >= 0.999 && raw_els.len() == 1 {
            let opaque = raw_els[0].opaque_regions(scale);
            let el_geo_phys = raw_els[0].geometry(scale);
            opaque.iter().any(|r| {
                r.size.w + 2 >= el_geo_phys.size.w && r.size.h + 2 >= el_geo_phys.size.h
            })
        } else {
            false
        };

        if !in_overview && ws_offset_x.abs() <= 0.1 && ws_offset_y.abs() <= 0.1 {
            if let Some(morph) = win_anim
                .as_ref()
                .and_then(|a| a.launcher_morph_sample(now, outer_rect_abs))
            {
                if raw_els.len() == 1 && raw_els[0].transform() == Transform::Normal {
                    pushed_rounded = push_launcher_morph_surface(
                        renderer,
                        shaders,
                        &raw_els[0],
                        out_geo.loc,
                        outer_h,
                        ssd_h,
                        content_rect_rel,
                        morph,
                        final_corner_r,
                        is_csd,
                        state.glass_config.appearance,
                        scale,
                        &mut elements,
                    );
                }
            }
        }
        let mut raw_els_opt = Some(raw_els);
        if !pushed_rounded && can_try_round {
            let border_color = match state.glass_config.appearance {
                ringo_ipc::AppearanceMode::Light => [0.0_f32, 0.0, 0.0, 0.10],
                ringo_ipc::AppearanceMode::Dark => [1.0_f32, 1.0, 1.0, 0.20],
            };
            let mut uhash = DefaultHasher::new();
            (content_rect_rel.x, content_rect_rel.y, content_rect_rel.width, content_rect_rel.height).hash(&mut uhash);
            final_corner_r.to_bits().hash(&mut uhash);
            for c in border_color {
                c.to_bits().hash(&mut uhash);
            }
            (ssd_h > 0).hash(&mut uhash);
            ((tf.alpha.clamp(0.0, 1.0) * 255.0).round() as u8).hash(&mut uhash);
            let uniform_hash = uhash.finish();
            let stable_id = match cache.window_shader_ids.get(&win_id) {
                Some((prev_h, prev_id)) if *prev_h == uniform_hash => prev_id.clone(),
                _ => {
                    let next_id = Id::new();
                    cache
                        .window_shader_ids
                        .insert(win_id, (uniform_hash, next_id.clone()));
                    next_id
                }
            };
            if let Some(el) = raw_els_opt.as_mut().and_then(Vec::pop) {
                match push_rounded_window_element(
                    shaders,
                    stable_id,
                    el,
                    content_rect_rel,
                    final_corner_r,
                    border_color,
                    tf.alpha.clamp(0.0, 1.0),
                    ssd_h > 0,
                    scale,
                    &mut elements,
                ) {
                    Ok(()) => pushed_rounded = true,
                    Err(el_back) => {
                        raw_els_opt = Some(vec![el_back]);
                    }
                }
            }
        }

        // Feed truly opaque front windows into the occlusion accumulator for culling below.
        if covers_content_for_occ {
            if pushed_rounded && final_corner_r > 0.5 {
                let cross = compute_rounded_opaque_cross(
                    content_rect_rel,
                    final_corner_r,
                    1.75,
                    ssd_h > 0,
                );
                for bar in cross.into_iter().flatten() {
                    occlusion.add(bar);
                }
            } else {
                occlusion.add(content_rect_rel);
            }
            if ssd_h > 0 && !pushed_rounded {
                occlusion.add(RectI32::new(
                    outer_rect_rel.x,
                    outer_rect_rel.y,
                    outer_rect_rel.width,
                    ssd_h,
                ));
            }
        }

        if !pushed_rounded {
            if let Some(remaining) = raw_els_opt {
                push_transformed_surface_elements(remaining, outer_rect_rel, tf, scale, &mut elements);
            }
        }
        if let Some(tb_el) = ssd_titlebar_el {
            push_transformed_memory_element(tb_el, outer_rect_rel, tf, scale, &mut elements);
        }

        // Pure fullscreen fast path: skip occluded windows, desktop layers, wallpaper, and
        // snapshot pruning so DrmCompositor can promote the game surface to direct scanout.
        if pure_fullscreen_candidate
            && is_fs
            && is_identity_tf
            && tf.alpha >= 0.999
            && ssd_h == 0
            && !pushed_rounded
        {
            apply_output_brightness(state, &out_name, out_geo, scale, cache, &mut elements);
            return elements;
        }
    }

    // 7. Layer::Bottom & Layer::Background (desktop icons, widgets — transformed into active 全体ビュー card).
    let desktop_overview_cam = all_ws_layout
        .as_ref()
        .filter(|_| ov_p > 0.001)
        .map(|(_, _, cam)| (*cam, ov_p));
    let out_rel_rect = RectI32::new(0, 0, out_geo.size.w, out_geo.size.h);
    let full_occluded = allow_occlusion && occlusion.is_occluded(out_rel_rect);

    if !full_occluded {
        append_layer_elements(
            state,
            renderer,
            output,
            &out_name,
            Layer::Bottom,
            scale,
            now,
            desktop_overview_cam,
            cache,
            &mut seen_popups,
            &mut seen_layers,
            &mut elements,
        );
        append_layer_elements(
            state,
            renderer,
            output,
            &out_name,
            Layer::Background,
            scale,
            now,
            desktop_overview_cam,
            cache,
            &mut seen_popups,
            &mut seen_layers,
            &mut elements,
        );
    }

    // 7b & 7c. Ensure wallpaper GPU texture is ready, then push GPU per-card rounded miniature
    //          wallpapers and GPU backdrop scrim for 全体ビュー (drawn above full-screen wallpaper).
    ensure_wallpaper_uploaded(state, renderer, gpu_wallpaper);
    if let Some((ref grid, _, camera)) = all_ws_layout {
        append_all_workspaces_card_wallpapers_and_scrim(
            state,
            renderer,
            shaders,
            &out_name,
            out_geo_rect,
            out_ws,
            ov_p,
            grid,
            camera,
            scale,
            cache,
            gpu_wallpaper,
            &mut elements,
        );
    }

    // Prune stale live snapshots and cached SSD titlebars for surfaces no longer on this output.
    cache.live_windows.retain(|id, _| {
        seen_windows.contains(id) && (!critical_pressure || state.focused_window_id == Some(*id))
    });
    cache.window_snapshot_keys.retain(|id, _| seen_windows.contains(id));
    cache.window_shader_ids.retain(|id, _| seen_windows.contains(id));
    cache.decorations.retain_windows(&seen_windows);
    cache.live_popups.retain(|id, _| seen_popups.contains(id));
    cache.popup_snapshot_keys.retain(|id, _| seen_popups.contains(id));
    cache.live_layers.retain(|k, _| seen_layers.contains(k));
    cache.layer_snapshot_keys.retain(|k, _| seen_layers.contains(k));

    // 8. Cached GPU-shared Wallpaper texture (skipped when fully occluded by opaque windows).
    if !full_occluded {
        append_wallpaper_element(state, renderer, out_w, out_h, scale, gpu_wallpaper, &mut elements);
    }

    // 9. Per-output software brightness dimming overlay (zero cost at 100%).
    apply_output_brightness(state, &out_name, out_geo, scale, cache, &mut elements);

    elements
}

fn apply_output_brightness(
    state: &RingoState,
    out_name: &str,
    out_geo: Rectangle<i32, Logical>,
    scale: Scale<f64>,
    cache: &mut SceneBufferCache,
    elements: &mut Vec<RingoRenderElement>,
) {
    let br = state.brightness_for_output(out_name);
    if br >= 0.999 {
        cache.dim_buffers.remove(out_name);
        return;
    }
    let alpha = (1.0 - br).clamp(0.0, 0.90) as f32;
    let color = [0.0_f32, 0.0, 0.0, alpha];
    let buf = cache
        .dim_buffers
        .entry(out_name.to_string())
        .or_insert_with(|| SolidColorBuffer::new(out_geo.size, color));
    let param = (out_geo.size, color);
    if cache.dim_buffer_params.get(out_name).copied() != Some(param) {
        buf.update(out_geo.size, color);
        cache.dim_buffer_params.insert(out_name.to_string(), param);
    }
    elements.insert(
        0,
        SolidColorRenderElement::from_buffer(buf, (0, 0), scale, 1.0, Kind::Unspecified).into(),
    );
}

#[allow(clippy::too_many_arguments)]
fn append_layer_elements(
    state: &RingoState,
    renderer: &mut GlesRenderer,
    output: &Output,
    out_name: &str,
    layer: Layer,
    scale: Scale<f64>,
    now: Instant,
    desktop_overview_cam: Option<(AllWorkspacesCamera, f32)>,
    cache: &mut SceneBufferCache,
    seen_popups: &mut HashSet<u64>,
    seen_layers: &mut HashSet<String>,
    out: &mut Vec<RingoRenderElement>,
) {
    // Render closing popups (topmost within Overlay pass so retracting menus draw cleanly above chrome).
    if layer == Layer::Overlay {
        for cp in state.animations.closing_popups() {
            if cp.output_name == out_name {
                if let Some(snap) = cache.closing_popups.get(&cp.surface_key) {
                    let tf = cp.sample_transform(now);
                    push_transformed_snapshot(renderer, snap, tf, scale, out);
                }
            }
        }
    }

    // Render closing layer surfaces matching this layer band (Control Center, Notch, NC, Banners, OSD, Dialog, Panel, Dock).
    if matches!(layer, Layer::Overlay | Layer::Top) {
        let want_overlay = layer == Layer::Overlay;
        for cl in state.animations.closing_layers() {
            if cl.output_name == out_name && cl.layer_is_overlay == want_overlay {
                if let Some(snap) = cache.closing_layers.get(&cl.key) {
                    let tf = cl.sample_transform(now);
                    push_transformed_snapshot(renderer, snap, tf, scale, out);
                }
            }
        }
    }

    let map = layer_map_for_output(output);
    // Pass 1: render ALL attached xdg_popups across this layer band first (front-to-back),
    // so menus anchored to `ringo-glass-panel` always draw above `ringo-glass-corner` and
    // `ringo-glass-left-bar` regardless of layer surface order.
    for ls in map.layers_on(layer).rev() {
        let Some(geo) = map.layer_geometry(ls) else {
            continue;
        };
        // Render attached xdg_popups in leaf-to-root (child-before-parent) order in the
        // front-to-back render list so nested submenus always draw ON TOP of parent menus.
        let popups_vec: Vec<_> = PopupManager::popups_for_surface(ls.wl_surface()).collect();
        for (popup, popup_offset) in popups_vec.into_iter().rev() {
            let pop_key = wl_surface_key(popup.wl_surface());
            seen_popups.insert(pop_key);
            let pop_geo = popup.geometry();
            let pop_origin = geo.loc + popup_offset - pop_geo.loc;
            let pop_loc_phys = pop_origin.to_f64().to_physical_precise_round(scale);
            let pop_bounds = RectI32::new(
                pop_origin.x,
                pop_origin.y,
                pop_geo.size.w.max(32),
                pop_geo.size.h.max(24),
            );
            let pop_tf = state
                .animations
                .get_popup_open(pop_key)
                .map(|a| a.sample_transform(now))
                .unwrap_or(SurfaceTransform::IDENTITY);
            let pop_els: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                render_elements_from_surface_tree(
                    renderer,
                    popup.wl_surface(),
                    pop_loc_phys,
                    scale,
                    pop_tf.alpha.clamp(0.0, 1.0),
                    Kind::Unspecified,
                );
            let pop_key_snap = pop_els
                .first()
                .map(|el| (el.current_commit(), pop_bounds));
            if pop_key_snap.is_some_and(|k| {
                cache.popup_snapshot_keys.get(&pop_key).copied() != Some(k)
                    || !cache.live_popups.contains_key(&pop_key)
            }) {
                if let Some(snap) = snapshot_from_elements(&pop_els, scale, pop_bounds, pop_bounds, 12.0, true) {
                    cache.live_popups.insert(pop_key, snap);
                    if let Some(k) = pop_key_snap {
                        cache.popup_snapshot_keys.insert(pop_key, k);
                    }
                }
            }
            push_transformed_surface_elements(pop_els, pop_bounds, pop_tf, scale, out);
        }
    }

    // Pass 2: render each layer surface itself with its macOS namespace animation preset.
    for ls in map.layers_on(layer).rev() {
        let Some(geo) = map.layer_geometry(ls) else {
            continue;
        };
        let ns = ls.namespace();
        let layer_key = AnimationManager::layer_key(out_name, ns);
        seen_layers.insert(layer_key.clone());
        let layer_bounds = RectI32::new(geo.loc.x, geo.loc.y, geo.size.w.max(1), geo.size.h.max(1));
        let mut layer_tf = state
            .animations
            .get_layer_open(out_name, ns)
            .map(|a| a.sample_transform(now, layer_bounds))
            .unwrap_or(SurfaceTransform::IDENTITY);
        if matches!(layer, Layer::Bottom | Layer::Background) {
            if let Some((cam, ov_p)) = desktop_overview_cam {
                let s_desk = ringo_ipc::motion::lerp(1.0, cam.grid_scale, ov_p);
                let lx = layer_bounds.x as f32;
                let ly = layer_bounds.y as f32;
                layer_tf.pivot = (0.0, 0.0);
                layer_tf.scale_x *= s_desk;
                layer_tf.scale_y *= s_desk;
                layer_tf.translate.0 = layer_tf.translate.0 * s_desk
                    + cam.active_cell_x * ov_p
                    + lx * (s_desk - 1.0);
                layer_tf.translate.1 = layer_tf.translate.1 * s_desk
                    + cam.active_cell_y * ov_p
                    + ly * (s_desk - 1.0);
            }
        }

        let loc = geo.loc.to_f64().to_physical_precise_round(scale);
        let ls_els: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
            render_elements_from_surface_tree(
                renderer,
                ls.wl_surface(),
                loc,
                scale,
                layer_tf.alpha.clamp(0.0, 1.0),
                Kind::Unspecified,
            );
        if matches!(layer, Layer::Overlay | Layer::Top) {
            let ls_key_snap = ls_els
                .first()
                .map(|el| (el.current_commit(), layer_bounds));
            if ls_key_snap.is_some_and(|k| {
                cache.layer_snapshot_keys.get(&layer_key).copied() != Some(k)
                    || !cache.live_layers.contains_key(&layer_key)
            }) {
                if let Some(snap) = snapshot_from_elements(&ls_els, scale, layer_bounds, layer_bounds, 12.0, true) {
                    cache.live_layers.insert(layer_key.clone(), snap);
                    if let Some(k) = ls_key_snap {
                        cache.layer_snapshot_keys.insert(layer_key, k);
                    }
                }
            }
        }
        push_transformed_surface_elements(ls_els, layer_bounds, layer_tf, scale, out);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AllWorkspacesCamera {
    pub pivot_x: f32,
    pub pivot_y: f32,
    pub zoom: f32,
    pub grid_scale: f32,
    pub active_cell_x: f32,
    pub active_cell_y: f32,
}

pub(crate) fn compute_all_workspaces_camera(
    out_w: f32,
    out_h: f32,
    active_cell: Option<&crate::render::overlay::AllWorkspacesCell>,
    ov_p: f32,
) -> AllWorkspacesCamera {
    if let Some(c) = active_cell {
        let g = (c.w / out_w.max(1.0)).clamp(0.06, 0.90);
        let inv_one_minus_g = 1.0 / (1.0 - g).max(0.05);
        let pivot_x = c.x * inv_one_minus_g;
        let pivot_y = c.y * inv_one_minus_g;
        let card_ratio = ringo_ipc::motion::lerp(1.0, g, ov_p);
        let zoom = (card_ratio / g).max(0.5);
        AllWorkspacesCamera {
            pivot_x,
            pivot_y,
            zoom,
            grid_scale: g,
            active_cell_x: c.x,
            active_cell_y: c.y,
        }
    } else {
        AllWorkspacesCamera {
            pivot_x: out_w * 0.5,
            pivot_y: out_h * 0.5,
            zoom: ringo_ipc::motion::lerp(1.25, 1.0, ov_p).max(0.5),
            grid_scale: 0.5,
            active_cell_x: 0.0,
            active_cell_y: 0.0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_all_workspaces_chrome_elements(
    state: &mut RingoState,
    renderer: &mut GlesRenderer,
    out_name: &str,
    out_geo: RectI32,
    scale: Scale<f64>,
    ov_p: f32,
    camera: AllWorkspacesCamera,
    cache: &mut SceneBufferCache,
    out: &mut Vec<RingoRenderElement>,
) {
    let out_w = out_geo.width.max(1) as u32;
    let ctx_id = renderer.context_id();
    let mut uploaded_first_frame = false;

    if state.overlays.overview_active {
        let out_ws = state.workspace_for_output(out_name);
        let win_ws = state.visible_window_workspaces();
        let ws_snaps = state.workspaces.snapshots(&win_ws);
        let win_snaps: Vec<_> = state
            .windows
            .iter()
            .filter(|w| !w.is_hidden_helper())
            .map(|w| w.snapshot(state.focused_window_id, None))
            .collect();
        let accent = state.glass_config.accent_hex.clone();
        let appearance = state.glass_config.appearance;

        let uploaded_hdr_ver = cache
            .overview_header_tex
            .as_ref()
            .filter(|t| t.context_id == ctx_id)
            .map(|t| t.version);
        if let Some(hdr) = state.overlays.ensure_overview_header_rasterized_with_uploaded(
            out_name,
            out_w,
            appearance,
            &accent,
            &mut state.font_system,
            &mut state.swash_cache,
            uploaded_hdr_ver,
        ) {
            let need_upload = cache
                .overview_header_tex
                .as_ref()
                .is_none_or(|t| !t.matches(hdr.version, &ctx_id));
            if need_upload {
                let size = Size::<i32, BufferCoord>::from((hdr.width as i32, hdr.height as i32));
                match renderer.import_memory(&hdr.rgba, Fourcc::Abgr8888, size, false) {
                    Ok(texture) => {
                        cache.overview_header_tex = Some(UploadedOverlay {
                            version: hdr.version,
                            id: Id::new(),
                            context_id: ctx_id.clone(),
                            texture,
                            width: hdr.width,
                            height: hdr.height,
                        });
                        state.overlays.release_uploaded_overview_header_rgba(out_name);
                        uploaded_first_frame = true;
                    }
                    Err(err) => {
                        tracing::warn!("failed to upload overview header texture: {err}");
                    }
                }
            }
        }

        let uploaded_ov_ver = cache
            .overlay_tex
            .as_ref()
            .filter(|t| t.context_id == ctx_id)
            .map(|t| t.version);
        if let Some(surf) = state.overlays.ensure_rasterized_with_uploaded(
            out_name,
            out_geo,
            appearance,
            &ws_snaps,
            out_ws,
            &win_snaps,
            &accent,
            &mut state.font_system,
            &mut state.swash_cache,
            uploaded_ov_ver,
        ) {
            let need_upload = cache
                .overlay_tex
                .as_ref()
                .is_none_or(|t| !t.matches(surf.version, &ctx_id));
            if need_upload {
                let size = Size::<i32, BufferCoord>::from((surf.width as i32, surf.height as i32));
                match renderer.import_memory(&surf.rgba, Fourcc::Abgr8888, size, false) {
                    Ok(texture) => {
                        cache.overlay_tex = Some(UploadedOverlay {
                            version: surf.version,
                            id: Id::new(),
                            context_id: ctx_id.clone(),
                            texture,
                            width: surf.width,
                            height: surf.height,
                        });
                        state.overlays.release_uploaded_rgba(out_name);
                        uploaded_first_frame = true;
                    }
                    Err(err) => {
                        tracing::warn!("failed to upload overview grid texture: {err}");
                    }
                }
            }
        }

        let uploaded_hov_ver = cache
            .overview_hover_tex
            .as_ref()
            .filter(|(t, _, _)| t.context_id == ctx_id)
            .map(|(t, _, _)| t.version);
        if let Some(hov) = state.overlays.ensure_overview_hover_patch_with_uploaded(
            out_name,
            out_geo,
            &ws_snaps,
            &win_snaps,
            &accent,
            &mut state.font_system,
            &mut state.swash_cache,
            uploaded_hov_ver,
        ) {
            let need_upload = cache
                .overview_hover_tex
                .as_ref()
                .is_none_or(|(t, _, _)| !t.matches(hov.version, &ctx_id));
            if need_upload {
                let size = Size::<i32, BufferCoord>::from((hov.width as i32, hov.height as i32));
                match renderer.import_memory(&hov.rgba, Fourcc::Abgr8888, size, false) {
                    Ok(texture) => {
                        cache.overview_hover_tex = Some((
                            UploadedOverlay {
                                version: hov.version,
                                id: Id::new(),
                                context_id: ctx_id.clone(),
                                texture,
                                width: hov.width,
                                height: hov.height,
                            },
                            hov.x,
                            hov.y,
                        ));
                        state.overlays.release_uploaded_overview_hover_rgba(out_name);
                    }
                    Err(err) => {
                        tracing::warn!("failed to upload overview hover patch texture: {err}");
                    }
                }
            }
        } else {
            cache.overview_hover_tex = None;
        }
    }

    if uploaded_first_frame {
        state
            .animations
            .mark_overview_first_frame_ready(Instant::now());
    }

    let hdr_alpha = ringo_ipc::motion::ease_out_quad(ov_p.clamp(0.0, 1.0));
    if hdr_alpha > 0.002 {
        if let Some(hdr_tex) = &cache.overview_header_tex {
            if hdr_tex.context_id == ctx_id {
                let hdr_y = crate::render::overlay::OVERVIEW_HEADER_Y
                    + ringo_ipc::motion::lerp(-14.0, 0.0, ov_p);
                let loc_phys = Point::<f64, Logical>::from((0.0, hdr_y as f64)).to_physical(scale);
                let dst_sz: Size<i32, Logical> =
                    (hdr_tex.width as i32, hdr_tex.height as i32).into();
                let elem = TextureRenderElement::from_static_texture(
                    hdr_tex.id.clone(),
                    ctx_id.clone(),
                    loc_phys,
                    hdr_tex.texture.clone(),
                    1,
                    Transform::Normal,
                    Some(hdr_alpha),
                    None,
                    Some(dst_sz),
                    None,
                    Kind::Unspecified,
                );
                out.push(elem.into());
            }
        }
    }

    let grid_alpha = ringo_ipc::motion::ease_out_quad((ov_p / 0.55).clamp(0.0, 1.0));
    if grid_alpha > 0.002 {
        if let Some((hov_tex, hx, hy)) = &cache.overview_hover_tex {
            if hov_tex.context_id == ctx_id {
                let loc_phys =
                    Point::<f64, Logical>::from((*hx as f64, *hy as f64)).to_physical(scale);
                let dst_sz: Size<i32, Logical> =
                    (hov_tex.width as i32, hov_tex.height as i32).into();
                let elem = TextureRenderElement::from_static_texture(
                    hov_tex.id.clone(),
                    ctx_id.clone(),
                    loc_phys,
                    hov_tex.texture.clone(),
                    1,
                    Transform::Normal,
                    Some(grid_alpha),
                    None,
                    Some(dst_sz),
                    None,
                    Kind::Unspecified,
                );
                if (camera.zoom - 1.0).abs() > 1e-4 {
                    let origin_phys: Point<i32, Physical> = Point::<f64, Logical>::from((
                        camera.pivot_x as f64,
                        camera.pivot_y as f64,
                    ))
                    .to_physical_precise_round(scale);
                    out.push(
                        RescaleRenderElement::from_element(
                            elem,
                            origin_phys,
                            Scale::from(camera.zoom as f64),
                        )
                        .into(),
                    );
                } else {
                    out.push(elem.into());
                }
            }
        }
        if let Some(grid_tex) = &cache.overlay_tex {
            if grid_tex.context_id == ctx_id {
                let dst_sz: Size<i32, Logical> =
                    (grid_tex.width as i32, grid_tex.height as i32).into();
                let elem = TextureRenderElement::from_static_texture(
                    grid_tex.id.clone(),
                    ctx_id,
                    (0.0, 0.0),
                    grid_tex.texture.clone(),
                    1,
                    Transform::Normal,
                    Some(grid_alpha),
                    None,
                    Some(dst_sz),
                    None,
                    Kind::Unspecified,
                );
                if (camera.zoom - 1.0).abs() > 1e-4 {
                    let origin_phys: Point<i32, Physical> = Point::<f64, Logical>::from((
                        camera.pivot_x as f64,
                        camera.pivot_y as f64,
                    ))
                    .to_physical_precise_round(scale);
                    out.push(
                        RescaleRenderElement::from_element(
                            elem,
                            origin_phys,
                            Scale::from(camera.zoom as f64),
                        )
                        .into(),
                    );
                } else {
                    out.push(elem.into());
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_all_workspaces_card_wallpapers_and_scrim(
    state: &RingoState,
    renderer: &GlesRenderer,
    shaders: &RingoShaders,
    out_name: &str,
    out_geo: RectI32,
    out_ws: usize,
    ov_p: f32,
    grid: &crate::render::overlay::AllWorkspacesGridGeometry,
    camera: AllWorkspacesCamera,
    scale: Scale<f64>,
    cache: &mut SceneBufferCache,
    gpu_wallpaper: &GpuWallpaperCache,
    out: &mut Vec<RingoRenderElement>,
) {
    let out_w = out_geo.width.max(1) as f32;
    let out_h = out_geo.height.max(1) as f32;
    let ctx_id = renderer.context_id();
    let origin_phys: Point<i32, Physical> =
        Point::<f64, Logical>::from((camera.pivot_x as f64, camera.pivot_y as f64))
            .to_physical_precise_round(scale);
    let accent = ringo_common::color::parse_hex_rgb(&state.glass_config.accent_hex)
        .unwrap_or([10, 132, 255]);
    let ac_r = accent[0] as f32 / 255.0;
    let ac_g = accent[1] as f32 / 255.0;
    let ac_b = accent[2] as f32 / 255.0;
    let inactive_alpha = ringo_ipc::motion::ease_out_quad((ov_p / 0.45).clamp(0.0, 1.0));
    let p_clamped = ov_p.clamp(0.0, 1.0);

    while cache.overview_card_ids.len() < grid.cells.len() {
        cache.overview_card_ids.push(Id::new());
    }
    while cache.overview_card_shader_ids.len() < grid.cells.len() {
        cache.overview_card_shader_ids.push((0, Id::new()));
    }

    // Step 7b: GPU per-card rounded miniature wallpapers (front-to-back above backdrop scrim).
    if let Some(wp) = &gpu_wallpaper.entry {
        cache.overview_card_fallback_buffers.clear();
        let iw = wp.width.max(1) as f64;
        let ih = wp.height.max(1) as f64;
        let out_aspect = out_w as f64 / out_h as f64;
        let img_aspect = iw / ih;
        let src = if img_aspect > out_aspect {
            let crop_w = ih * out_aspect;
            Rectangle::new(((iw - crop_w) * 0.5, 0.0).into(), (crop_w, ih).into())
        } else {
            let crop_h = iw / out_aspect;
            Rectangle::new((0.0, (ih - crop_h) * 0.5).into(), (iw, crop_h).into())
        };
        let uv_rect = [
            (src.loc.x / iw) as f32,
            (src.loc.y / ih) as f32,
            (src.size.w / iw) as f32,
            (src.size.h / ih) as f32,
        ];
        let y_sign = if wp.texture.is_y_inverted() { -1.0_f32 } else { 1.0_f32 };
        let use_zoom = (camera.zoom - 1.0).abs() > 1e-4;

        for (idx, cell) in grid.cells.iter().enumerate() {
            let sx = camera.pivot_x + (cell.x - camera.pivot_x) * camera.zoom;
            let sy = camera.pivot_y + (cell.y - camera.pivot_y) * camera.zoom;
            let sw = cell.w * camera.zoom;
            let sh = cell.h * camera.zoom;
            if sx + sw < -16.0 || sx > out_w + 16.0 || sy + sh < -16.0 || sy > out_h + 16.0 {
                continue;
            }
            let is_active = cell.flat_index == out_ws;
            let card_alpha = if is_active { 1.0 } else { inactive_alpha };
            if card_alpha <= 0.002 {
                continue;
            }

            let card_loc_phys =
                Point::<f64, Logical>::from((cell.x as f64, cell.y as f64)).to_physical(scale);
            let card_w_i = cell.w.round().max(1.0) as i32;
            let card_h_i = cell.h.round().max(1.0) as i32;
            let dst_size: Size<i32, Logical> = (card_w_i, card_h_i).into();

            let tex_el = TextureRenderElement::from_static_texture(
                cache.overview_card_ids[idx].clone(),
                ctx_id.clone(),
                card_loc_phys,
                wp.texture.clone(),
                1,
                Transform::Normal,
                Some(card_alpha),
                Some(src),
                Some(dst_size),
                None,
                Kind::Unspecified,
            );
            let is_cell_hovered = matches!(
                state.overlays.overview_hover,
                Some(crate::render::overlay::OverviewHoverTarget::AllCell(idx))
                    | Some(crate::render::overlay::OverviewHoverTarget::AllCloseWorkspace(idx))
                    if idx == cell.flat_index
            );
            let border_color = if is_active {
                [ac_r, ac_g, ac_b, 0.55 * p_clamped]
            } else if is_cell_hovered {
                [1.0, 1.0, 1.0, 0.82 * p_clamped]
            } else {
                [1.0, 1.0, 1.0, 0.22 * p_clamped]
            };
            let border_width = if is_active {
                1.5
            } else if is_cell_hovered {
                1.8
            } else {
                1.0
            } / camera.zoom.max(1.0);
            let corner_radius = (13.5 * p_clamped) / camera.zoom.max(1.0);
            let mut uhash = DefaultHasher::new();
            wp.generation.hash(&mut uhash);
            card_loc_phys.x.to_bits().hash(&mut uhash);
            card_loc_phys.y.to_bits().hash(&mut uhash);
            card_w_i.hash(&mut uhash);
            card_h_i.hash(&mut uhash);
            corner_radius.to_bits().hash(&mut uhash);
            for c in border_color {
                c.to_bits().hash(&mut uhash);
            }
            border_width.to_bits().hash(&mut uhash);
            card_alpha.to_bits().hash(&mut uhash);
            for c in uv_rect {
                c.to_bits().hash(&mut uhash);
            }
            y_sign.to_bits().hash(&mut uhash);
            let uniform_hash = uhash.finish();
            let shader_id = if cache.overview_card_shader_ids[idx].0 == uniform_hash {
                cache.overview_card_shader_ids[idx].1.clone()
            } else {
                let next_id = Id::new();
                cache.overview_card_shader_ids[idx] = (uniform_hash, next_id.clone());
                next_id
            };
            let shader_el = RingoShaderElement::from_texture(
                shader_id,
                tex_el,
                wp.texture.clone(),
                shaders.rounded_corner.clone(),
                [
                    Uniform::new("geo_size", [card_w_i as f32, card_h_i as f32]),
                    Uniform::new("corner_radius", corner_radius),
                    Uniform::new("border_color", border_color),
                    Uniform::new("border_width", border_width),
                    Uniform::new("smoothing", 0.55_f32),
                    Uniform::new("uv_rect", uv_rect),
                    Uniform::new("y_sign", y_sign),
                    Uniform::new("ssd_attached", 0.0_f32),
                ],
                8,
                [None, None],
            );
            if use_zoom {
                out.push(
                    RescaleRenderElement::from_element(
                        shader_el,
                        origin_phys,
                        Scale::from(camera.zoom as f64),
                    )
                    .into(),
                );
            } else {
                out.push(shader_el.into());
            }
        }
    } else {
        cache
            .overview_card_fallback_buffers
            .resize_with(grid.cells.len(), || {
                SolidColorBuffer::new((16, 16), [0.12, 0.14, 0.18, 1.0])
            });
        for (idx, cell) in grid.cells.iter().enumerate() {
            let sx = camera.pivot_x + (cell.x - camera.pivot_x) * camera.zoom;
            let sy = camera.pivot_y + (cell.y - camera.pivot_y) * camera.zoom;
            let sw = cell.w * camera.zoom;
            let sh = cell.h * camera.zoom;
            if sx + sw < -16.0 || sx > out_w + 16.0 || sy + sh < -16.0 || sy > out_h + 16.0 {
                continue;
            }
            let is_active = cell.flat_index == out_ws;
            let card_alpha = if is_active { 1.0 } else { inactive_alpha };
            if card_alpha <= 0.002 {
                continue;
            }
            let buf = &mut cache.overview_card_fallback_buffers[idx];
            let sz: Size<i32, Logical> =
                (sw.round().max(1.0) as i32, sh.round().max(1.0) as i32).into();
            buf.update(
                sz,
                [0.12 * card_alpha, 0.14 * card_alpha, 0.18 * card_alpha, card_alpha],
            );
            let loc =
                Point::<f64, Logical>::from((sx as f64, sy as f64)).to_physical_precise_round(scale);
            out.push(
                SolidColorRenderElement::from_buffer(buf, loc, scale, 1.0, Kind::Unspecified).into(),
            );
        }
    }

    // Step 7c: GPU backdrop scrim between card wallpapers (above) and full-screen wallpaper (below).
    let scrim_alpha = match state.glass_config.appearance {
        ringo_ipc::AppearanceMode::Dark => 0.78,
        ringo_ipc::AppearanceMode::Light => 0.62,
    } * ringo_ipc::motion::ease_out_quad(p_clamped);
    if scrim_alpha > 0.002 {
        let (sr, sg, sb) = match state.glass_config.appearance {
            ringo_ipc::AppearanceMode::Dark => (11.0 / 255.0, 13.0 / 255.0, 20.0 / 255.0),
            ringo_ipc::AppearanceMode::Light => (20.0 / 255.0, 24.0 / 255.0, 34.0 / 255.0),
        };
        let scrim_color = [sr * scrim_alpha, sg * scrim_alpha, sb * scrim_alpha, scrim_alpha];
        let scrim_size: Size<i32, Logical> = (out_geo.width.max(1), out_geo.height.max(1)).into();
        let buf = cache
            .overview_scrim_buffers
            .entry(out_name.to_string())
            .or_insert_with(|| SolidColorBuffer::new(scrim_size, scrim_color));
        let param = (scrim_size, scrim_color);
        if cache.overview_scrim_params.get(out_name).copied() != Some(param) {
            buf.update(scrim_size, scrim_color);
            cache.overview_scrim_params.insert(out_name.to_string(), param);
        }
        out.push(
            SolidColorRenderElement::from_buffer(buf, (0, 0), scale, 1.0, Kind::Unspecified).into(),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn append_overlay_element(
    state: &mut RingoState,
    renderer: &mut GlesRenderer,
    out_name: &str,
    out_geo: RectI32,
    scale: Scale<f64>,
    overlay_alpha: f32,
    cache: &mut SceneBufferCache,
    out: &mut Vec<RingoRenderElement>,
) {
    let out_w = out_geo.width.max(1) as u32;
    let out_h = out_geo.height.max(1) as u32;
    let ctx_id = renderer.context_id();
    if state.overlays.has_active_for_output(out_name) {
        let out_ws = state.workspace_for_output(out_name);
        let win_ws = state.visible_window_workspaces();
        let ws_snaps = state.workspaces.snapshots(&win_ws);
        let win_snaps: Vec<_> = if state.overlays.switcher_active {
            state
                .mru_ordered_windows()
                .iter()
                .map(|w| w.snapshot(state.focused_window_id, None))
                .collect()
        } else {
            state
                .windows
                .iter()
                .filter(|w| !w.is_hidden_helper())
                .map(|w| w.snapshot(state.focused_window_id, None))
                .collect()
        };
        let accent = state.glass_config.accent_hex.clone();
        let appearance = state.glass_config.appearance;

        let uploaded_ov_ver = cache
            .overlay_tex
            .as_ref()
            .filter(|t| t.context_id == ctx_id)
            .map(|t| t.version);
        if let Some(surf) = state.overlays.ensure_rasterized_with_uploaded(
            out_name,
            out_geo,
            appearance,
            &ws_snaps,
            out_ws,
            &win_snaps,
            &accent,
            &mut state.font_system,
            &mut state.swash_cache,
            uploaded_ov_ver,
        ) {
            let need_upload = cache
                .overlay_tex
                .as_ref()
                .is_none_or(|t| !t.matches(surf.version, &ctx_id));
            if need_upload {
                let size = Size::<i32, BufferCoord>::from((surf.width as i32, surf.height as i32));
                match renderer.import_memory(&surf.rgba, Fourcc::Abgr8888, size, false) {
                    Ok(texture) => {
                        cache.overlay_tex = Some(UploadedOverlay {
                            version: surf.version,
                            id: Id::new(),
                            context_id: ctx_id.clone(),
                            texture,
                            width: surf.width,
                            height: surf.height,
                        });
                        state.overlays.release_uploaded_rgba(out_name);
                    }
                    Err(err) => {
                        tracing::warn!("failed to upload overlay texture to GPU: {err}");
                    }
                }
            }
        }
    }

    if let Some(tex) = &cache.overlay_tex {
        if tex.context_id != ctx_id {
            return;
        }
        let fh_gpu_alpha = if state.overlays.is_sole_focus_hint_for_output(out_name) {
            state
                .overlays
                .focus_hint
                .as_ref()
                .map(|h| h.alpha as f32 / 255.0)
                .unwrap_or(1.0)
        } else {
            1.0
        };
        let alpha = (overlay_alpha * fh_gpu_alpha).clamp(0.0, 1.0);
        if alpha <= 0.002 {
            return;
        }
        let dst_sz: Size<i32, Logical> = (tex.width as i32, tex.height as i32).into();
        let elem = TextureRenderElement::from_static_texture(
            tex.id.clone(),
            ctx_id,
            (0.0, 0.0),
            tex.texture.clone(),
            1,
            Transform::Normal,
            Some(alpha),
            None,
            Some(dst_sz),
            None,
            Kind::Unspecified,
        );
        let s = ringo_ipc::motion::lerp(0.985, 1.0, alpha) as f64;
        if (s - 1.0).abs() > 1e-4 {
            let center_phys: Point<i32, Physical> =
                Point::<f64, Logical>::from((out_w as f64 * 0.5, out_h as f64 * 0.5))
                    .to_physical_precise_round(scale);
            out.push(RescaleRenderElement::from_element(elem, center_phys, Scale::from(s)).into());
        } else {
            out.push(elem.into());
        }
    }
}

fn ensure_wallpaper_uploaded(
    state: &mut RingoState,
    renderer: &mut GlesRenderer,
    gpu_wallpaper: &mut GpuWallpaperCache,
) {
    if !state.wallpaper.has_wallpaper() {
        gpu_wallpaper.clear();
        return;
    }
    let gen = state.wallpaper.generation();
    let ctx_id = renderer.context_id();
    if !gpu_wallpaper.matches(gen, &ctx_id) {
        if let Some((w, h, rgba)) = state.wallpaper.take_or_decode_pixels() {
            let size = Size::<i32, BufferCoord>::from((w as i32, h as i32));
            let res = renderer.import_memory(&rgba, Fourcc::Abgr8888, size, false);
            drop(rgba);
            crate::render::wallpaper::trim_process_heap();
            match res {
                Ok(texture) => {
                    gpu_wallpaper.entry = Some(UploadedWallpaper {
                        generation: gen,
                        id: Id::new(),
                        context_id: ctx_id,
                        texture,
                        width: w,
                        height: h,
                    });
                }
                Err(err) => {
                    tracing::warn!("failed to upload wallpaper texture to GPU: {err}");
                }
            }
        }
    }
}

fn append_wallpaper_element(
    state: &mut RingoState,
    renderer: &mut GlesRenderer,
    out_w: u32,
    out_h: u32,
    scale: Scale<f64>,
    gpu_wallpaper: &mut GpuWallpaperCache,
    out: &mut Vec<RingoRenderElement>,
) {
    ensure_wallpaper_uploaded(state, renderer, gpu_wallpaper);
    let ctx_id = renderer.context_id();
    if let Some(wp) = &gpu_wallpaper.entry {
        let iw = wp.width.max(1) as f64;
        let ih = wp.height.max(1) as f64;
        let ow = out_w.max(1) as f64;
        let oh = out_h.max(1) as f64;
        let out_aspect = ow / oh;
        let img_aspect = iw / ih;
        let src = if img_aspect > out_aspect {
            let crop_w = ih * out_aspect;
            Rectangle::new(((iw - crop_w) * 0.5, 0.0).into(), (crop_w, ih).into())
        } else {
            let crop_h = iw / out_aspect;
            Rectangle::new((0.0, (ih - crop_h) * 0.5).into(), (iw, crop_h).into())
        };
        let dst_size: Size<i32, Logical> = (out_w as i32, out_h as i32).into();
        let opaque = vec![Rectangle::from_size(Size::<i32, BufferCoord>::from((
            wp.width as i32,
            wp.height as i32,
        )))];
        let elem = TextureRenderElement::from_static_texture(
            wp.id.clone(),
            ctx_id,
            (0.0, 0.0),
            wp.texture.clone(),
            1,
            Transform::Normal,
            None,
            Some(src),
            Some(dst_size),
            Some(opaque),
            Kind::Unspecified,
        );
        let _ = scale;
        out.push(elem.into());
    }
}

/// Renders a single primary window surface through `shaders.rounded_corner` with squircle
/// continuous corners, `y_sign`/`uv_rect` normalization, and subtle 1px Light/Dark glass border.
#[allow(clippy::too_many_arguments)]
fn push_rounded_window_element(
    shaders: &RingoShaders,
    stable_id: Id,
    el: WaylandSurfaceRenderElement<GlesRenderer>,
    win_rect: RectI32,
    corner_radius: f32,
    border_color: [f32; 4],
    alpha: f32,
    ssd_attached: bool,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) -> Result<(), WaylandSurfaceRenderElement<GlesRenderer>> {
    let (tw, th, y_sign) = match el.texture() {
        WaylandSurfaceTexture::Texture(tex) => {
            let tex_sz = tex.size();
            (
                tex_sz.w.max(1) as f32,
                tex_sz.h.max(1) as f32,
                if tex.is_y_inverted() { -1.0_f32 } else { 1.0_f32 },
            )
        }
        _ => return Err(el),
    };
    let src_buf = el.src();
    let uv_rect = [
        src_buf.loc.x as f32 / tw,
        src_buf.loc.y as f32 / th,
        src_buf.size.w as f32 / tw,
        src_buf.size.h as f32 / th,
    ];
    let dst_loc_phys = Point::<f64, Logical>::from((win_rect.x as f64, win_rect.y as f64))
        .to_physical(scale);
    let dst_size_log: Size<i32, Logical> = (win_rect.width.max(1), win_rect.height.max(1)).into();

    let mut opaque_rects = [None, None];
    if alpha >= 0.999 && corner_radius > 0.5 {
        let el_opaque = el.opaque_regions(scale);
        let el_geo_phys = el.geometry(scale);
        let covers = el_opaque.iter().any(|r| {
            r.size.w + 2 >= el_geo_phys.size.w && r.size.h + 2 >= el_geo_phys.size.h
        });
        if covers {
            let cross =
                compute_rounded_opaque_cross(win_rect, corner_radius, 1.75, ssd_attached);
            let mut idx = 0;
            for bar in cross.into_iter().flatten() {
                if idx < 2 {
                    opaque_rects[idx] = Some(
                        Rectangle::<f64, Logical>::new(
                            ((bar.x - win_rect.x) as f64, (bar.y - win_rect.y) as f64).into(),
                            (bar.width as f64, bar.height as f64).into(),
                        )
                        .to_physical_precise_round(scale),
                    );
                    idx += 1;
                }
            }
        }
    }

    let shader_el = RingoShaderElement::from_surface(
        stable_id,
        el,
        dst_loc_phys,
        dst_size_log,
        shaders.rounded_corner.clone(),
        [
            Uniform::new("geo_size", [win_rect.width.max(1) as f32, win_rect.height.max(1) as f32]),
            Uniform::new("corner_radius", corner_radius),
            Uniform::new("border_color", border_color),
            Uniform::new("border_width", 1.0_f32),
            Uniform::new("smoothing", 0.55_f32),
            Uniform::new("uv_rect", uv_rect),
            Uniform::new("y_sign", y_sign),
            Uniform::new("ssd_attached", if ssd_attached { 1.0_f32 } else { 0.0_f32 }),
        ],
        8,
        opaque_rects,
    );
    out.push(shader_el.into());
    Ok(())
}

/// Renders an actively opening window morphing out of an App Launcher icon using
/// `shaders.rounded_corner` with dynamic iOS squircle corner-radius interpolation and
/// transparent CSD shadow margin cropping.
#[allow(clippy::too_many_arguments)]
fn push_launcher_morph_surface(
    renderer: &GlesRenderer,
    shaders: &RingoShaders,
    el: &WaylandSurfaceRenderElement<GlesRenderer>,
    out_origin: Point<i32, Logical>,
    outer_h: i32,
    ssd_h: i32,
    content_rect_rel: RectI32,
    morph: LauncherMorphSample,
    final_corner_r: f32,
    is_csd: bool,
    appearance: ringo_ipc::AppearanceMode,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) -> bool {
    if morph.alpha <= 0.002 {
        return true;
    }
    let WaylandSurfaceTexture::Texture(tex) = el.texture() else {
        return false;
    };
    let tex_sz = tex.size();
    let el_geo_log = el.geometry(scale).to_f64().to_logical(scale);
    let (cropped_view, uv_rect) = compute_cropped_texture_src(
        el_geo_log,
        el.view().src,
        el.src(),
        tex_sz,
        content_rect_rel,
    );
    let y_sign = if tex.is_y_inverted() { -1.0_f32 } else { 1.0_f32 };
    let buf_log = el.buffer_size();
    let buf_scale = if buf_log.w > 0 {
        (tex_sz.w / buf_log.w).max(1)
    } else {
        1
    };

    let (abs_x, abs_y, fw, fh) = morph.rect_f;
    let rx = abs_x - out_origin.x as f32;
    let ry = abs_y - out_origin.y as f32;
    let rw = fw.max(4.0);
    let rh = fh.max(4.0);

    let (content_x, content_y, content_w, content_h) = if ssd_h > 0 {
        let sy = rh / outer_h.max(1) as f32;
        let tb_h = (ssd_h as f32 * sy).clamp(1.0, (rh - 1.0).max(1.0));
        (rx, ry + tb_h, rw, (rh - tb_h).max(1.0))
    } else {
        (rx, ry, rw, rh)
    };

    let corner_r = ringo_ipc::motion::ios_morph_corner_radius(
        content_w,
        content_h,
        final_corner_r,
        morph.open_progress,
    );
    let base_border = match appearance {
        ringo_ipc::AppearanceMode::Light => [0.0_f32, 0.0, 0.0, 0.12],
        ringo_ipc::AppearanceMode::Dark => [1.0_f32, 1.0, 1.0, 0.22],
    };
    let border_alpha = if is_csd {
        base_border[3] * (1.0 - morph.open_progress).clamp(0.0, 1.0)
    } else {
        base_border[3]
    };
    let border_color = [base_border[0], base_border[1], base_border[2], border_alpha];

    let dst_loc_phys = Point::<f64, Logical>::from((content_x as f64, content_y as f64))
        .to_physical(scale);
    let dst_size_log: Size<i32, Logical> = (
        content_w.round().max(1.0) as i32,
        content_h.round().max(1.0) as i32,
    )
        .into();

    let tex_el = TextureRenderElement::from_static_texture(
        el.id().clone(),
        renderer.context_id(),
        dst_loc_phys,
        tex.clone(),
        buf_scale,
        el.transform(),
        Some(morph.alpha.clamp(0.0, 1.0)),
        Some(cropped_view),
        Some(dst_size_log),
        None,
        Kind::Unspecified,
    );
    let shader_el = RingoShaderElement::from_texture(
        Id::new(),
        tex_el,
        tex.clone(),
        shaders.rounded_corner.clone(),
        [
            Uniform::new("geo_size", [dst_size_log.w as f32, dst_size_log.h as f32]),
            Uniform::new("corner_radius", corner_r),
            Uniform::new("border_color", border_color),
            Uniform::new("border_width", 1.0_f32),
            Uniform::new("smoothing", 0.62_f32),
            Uniform::new("uv_rect", uv_rect),
            Uniform::new("y_sign", y_sign),
            Uniform::new("ssd_attached", if ssd_h > 0 { 1.0_f32 } else { 0.0_f32 }),
        ],
        8,
        [None, None],
    );
    out.push(shader_el.into());
    true
}

/// Renders a closing window snapshot shrinking back into an App Launcher icon with dynamic
/// iOS squircle corner-radius tightening and CSD shadow margin cropping.
#[allow(clippy::too_many_arguments)]
fn push_launcher_morph_snapshot(
    renderer: &GlesRenderer,
    shaders: &RingoShaders,
    snap: &CachedSurfaceSnapshot,
    morph: LauncherMorphSample,
    appearance: ringo_ipc::AppearanceMode,
    scale: Scale<f64>,
    out: &mut Vec<RingoRenderElement>,
) -> bool {
    if morph.alpha <= 0.002 {
        return true;
    }
    if snap.parts.len() != 1 || snap.parts[0].transform != Transform::Normal {
        return false;
    }
    let part = &snap.parts[0];
    let el_geo_log = Rectangle::new(
        part.rel_loc,
        (part.logical_size.w as f64, part.logical_size.h as f64).into(),
    );
    let (cropped_view, uv_rect) = compute_cropped_texture_src(
        el_geo_log,
        part.src_logical,
        part.src_buf,
        part.texture.size(),
        snap.content_bounds,
    );
    let y_sign = if part.texture.is_y_inverted() { -1.0_f32 } else { 1.0_f32 };
    let (rx, ry, fw, fh) = morph.rect_f;
    let rw = fw.max(4.0);
    let rh = fh.max(4.0);

    let corner_r = ringo_ipc::motion::ios_morph_corner_radius(
        rw,
        rh,
        snap.corner_radius,
        morph.open_progress,
    );
    let base_border = match appearance {
        ringo_ipc::AppearanceMode::Light => [0.0_f32, 0.0, 0.0, 0.12],
        ringo_ipc::AppearanceMode::Dark => [1.0_f32, 1.0, 1.0, 0.22],
    };
    let border_alpha = if snap.is_csd {
        base_border[3] * (1.0 - morph.open_progress).clamp(0.0, 1.0)
    } else {
        base_border[3]
    };
    let border_color = [base_border[0], base_border[1], base_border[2], border_alpha];

    let dst_loc_phys = Point::<f64, Logical>::from((rx as f64, ry as f64)).to_physical(scale);
    let dst_size_log: Size<i32, Logical> = (rw.round().max(1.0) as i32, rh.round().max(1.0) as i32).into();

    let tex_el = TextureRenderElement::from_static_texture(
        part.id.clone(),
        renderer.context_id(),
        dst_loc_phys,
        part.texture.clone(),
        part.buffer_scale,
        part.transform,
        Some(morph.alpha.clamp(0.0, 1.0)),
        Some(cropped_view),
        Some(dst_size_log),
        None,
        Kind::Unspecified,
    );
    let shader_el = RingoShaderElement::from_texture(
        Id::new(),
        tex_el,
        part.texture.clone(),
        shaders.rounded_corner.clone(),
        [
            Uniform::new("geo_size", [dst_size_log.w as f32, dst_size_log.h as f32]),
            Uniform::new("corner_radius", corner_r),
            Uniform::new("border_color", border_color),
            Uniform::new("border_width", 1.0_f32),
            Uniform::new("smoothing", 0.62_f32),
            Uniform::new("uv_rect", uv_rect),
            Uniform::new("y_sign", y_sign),
            Uniform::new("ssd_attached", 0.0_f32),
        ],
        8,
        [None, None],
    );
    out.push(shader_el.into());
    true
}

/// Computes the horizontal logical pixel offset for a window on workspace `ws` during a
/// Spaces viewport slide transition from `from_vp` to `to_vp` at eased progress `p` in `[0, 1]`.
///
/// On multi-monitor setups (`output_rects.len() >= 2`), workspaces form a single horizontal strip
/// viewed through a sliding `M`-monitor viewport (`vp .. vp + M`, ordered left-to-right).
/// Windows remaining visible have already been logically re-homed from `old_slot` to `new_slot`,
/// so this offsets them from their previous monitor back to their new monitor smoothly to `0.0`
/// with zero jump when the animation completes.
pub(crate) fn compute_workspace_slide_offset_2d(
    ws: usize,
    from_vp: usize,
    to_vp: usize,
    axis: crate::render::animations::WorkspaceSlideAxis,
    p: f32,
    output_rects: &[RectI32],
    out_h: f32,
) -> Option<(f32, f32)> {
    match axis {
        crate::render::animations::WorkspaceSlideAxis::Horizontal => {
            compute_workspace_slide_offset_x(ws, from_vp, to_vp, p, output_rects).map(|dx| (dx, 0.0))
        }
        crate::render::animations::WorkspaceSlideAxis::Vertical { dir_y } => {
            let m = output_rects.len().max(1);
            let span = out_h.max(1.0) + 48.0;
            let dir = if dir_y >= 0 { 1.0_f32 } else { -1.0_f32 };
            let from_vis = ws >= from_vp && ws < from_vp + m;
            let to_vis = ws >= to_vp && ws < to_vp + m;
            if from_vis {
                Some((0.0, -dir * span * p))
            } else if to_vis {
                Some((0.0, dir * span * (1.0 - p)))
            } else {
                None
            }
        }
    }
}

pub(crate) fn compute_workspace_slide_offset_x(
    ws: usize,
    from_vp: usize,
    to_vp: usize,
    p: f32,
    output_rects: &[RectI32],
) -> Option<f32> {
    let m = output_rects.len().max(1);
    if output_rects.is_empty() || m == 1 {
        let out_w = output_rects.first().map(|r| r.width).unwrap_or(1920) as f32;
        let slide_span = out_w + 48.0;
        let dir = if to_vp > from_vp { 1.0_f32 } else { -1.0_f32 };
        return if ws == from_vp {
            Some(-dir * slide_span * p)
        } else if ws == to_vp {
            Some(dir * slide_span * (1.0 - p))
        } else {
            None
        };
    }

    let old_slot = (ws >= from_vp && ws < from_vp + m).then(|| ws - from_vp);
    let new_slot = (ws >= to_vp && ws < to_vp + m).then(|| ws - to_vp);
    let step = to_vp as isize - from_vp as isize;
    let strip_left = output_rects[0].x;
    let last = output_rects[m - 1];
    let strip_right = last.x + last.width;
    let strip_w = (strip_right - strip_left).max(1) as f32;

    match (old_slot, new_slot) {
        (Some(os), Some(ns)) => {
            let dx_start = (output_rects[os].x - output_rects[ns].x) as f32;
            Some(dx_start * (1.0 - p))
        }
        (Some(os), None) => {
            if step > 0 {
                let shift = if (step as usize) < m {
                    (output_rects[0].x - output_rects[step as usize].x) as f32
                } else {
                    -strip_w
                };
                let min_exit = (strip_left - (output_rects[os].x + output_rects[os].width)) as f32;
                let eff = shift.min(min_exit);
                Some(eff * p)
            } else {
                let abs_step = step.unsigned_abs();
                let shift = if abs_step < m {
                    (output_rects[m - 1].x - output_rects[m - 1 - abs_step].x) as f32
                } else {
                    strip_w
                };
                let min_exit = (strip_right - output_rects[os].x) as f32;
                let eff = shift.max(min_exit);
                Some(eff * p)
            }
        }
        (None, Some(ns)) => {
            if step > 0 {
                let shift = if (step as usize) < m {
                    (output_rects[step as usize].x - output_rects[0].x) as f32
                } else {
                    strip_w
                };
                let min_start = (strip_right - output_rects[ns].x) as f32;
                let eff = shift.max(min_start);
                Some(eff * (1.0 - p))
            } else {
                let abs_step = step.unsigned_abs();
                let shift = if abs_step < m {
                    (output_rects[0].x - output_rects[abs_step].x) as f32
                } else {
                    -strip_w
                };
                let min_start = (strip_left - output_rects[ns].width - output_rects[ns].x) as f32;
                let eff = shift.min(min_start);
                Some(eff * (1.0 - p))
            }
        }
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_monitor_equal_slide_moves_right_space_to_left_seamlessly() {
        let outs = [
            RectI32::new(0, 0, 1920, 1080),
            RectI32::new(1920, 0, 1920, 1080),
        ];
        // Shift viewport 0 -> 1 (Space 0 exits left, Space 1 moves Right->Left, Space 2 enters right).
        // Space 0 (still logically at x=0): 0 -> -1920.
        assert_eq!(compute_workspace_slide_offset_x(0, 0, 1, 0.0, &outs), Some(0.0));
        assert_eq!(compute_workspace_slide_offset_x(0, 0, 1, 0.5, &outs), Some(-960.0));
        assert_eq!(compute_workspace_slide_offset_x(0, 0, 1, 1.0, &outs), Some(-1920.0));
        // Space 1 (already logically at x=0): +1920 -> 0 (no jump at end!).
        assert_eq!(compute_workspace_slide_offset_x(1, 0, 1, 0.0, &outs), Some(1920.0));
        assert_eq!(compute_workspace_slide_offset_x(1, 0, 1, 0.5, &outs), Some(960.0));
        assert_eq!(compute_workspace_slide_offset_x(1, 0, 1, 1.0, &outs), Some(0.0));
        // Space 2 (already logically at x=1920): +1920 -> 0 (enters from x=3840 to x=1920).
        assert_eq!(compute_workspace_slide_offset_x(2, 0, 1, 0.0, &outs), Some(1920.0));
        assert_eq!(compute_workspace_slide_offset_x(2, 0, 1, 1.0, &outs), Some(0.0));
        assert_eq!(compute_workspace_slide_offset_x(3, 0, 1, 0.5, &outs), None);

        // Shift viewport 1 -> 0 (reverse): Space 1 moves Left->Right (logically at x=1920: -1920 -> 0).
        assert_eq!(compute_workspace_slide_offset_x(1, 1, 0, 0.0, &outs), Some(-1920.0));
        assert_eq!(compute_workspace_slide_offset_x(1, 1, 0, 1.0, &outs), Some(0.0));
        // Space 0 enters from left (logically at x=0: -1920 -> 0).
        assert_eq!(compute_workspace_slide_offset_x(0, 1, 0, 0.0, &outs), Some(-1920.0));
        assert_eq!(compute_workspace_slide_offset_x(0, 1, 0, 1.0, &outs), Some(0.0));
        // Space 2 exits right (logically at x=1920: 0 -> +1920).
        assert_eq!(compute_workspace_slide_offset_x(2, 1, 0, 0.0, &outs), Some(0.0));
        assert_eq!(compute_workspace_slide_offset_x(2, 1, 0, 1.0, &outs), Some(1920.0));
    }

    #[test]
    fn dual_monitor_unequal_slide_and_multi_step_and_single_monitor() {
        let unequal = [
            RectI32::new(0, 0, 1080, 1920),
            RectI32::new(1080, 0, 1920, 1080),
        ];
        // Space 1 re-homed from x=1080 -> x=0 during 0 -> 1.
        assert_eq!(compute_workspace_slide_offset_x(1, 0, 1, 0.0, &unequal), Some(1080.0));
        assert_eq!(compute_workspace_slide_offset_x(1, 0, 1, 1.0, &unequal), Some(0.0));
        // Space 0 exits completely off left edge (<= -1080).
        assert_eq!(compute_workspace_slide_offset_x(0, 0, 1, 1.0, &unequal), Some(-1080.0));
        // Space 2 starts at strip_right (3000) when logically at 1080 => +1920.
        assert_eq!(compute_workspace_slide_offset_x(2, 0, 1, 0.0, &unequal), Some(1920.0));
        assert_eq!(compute_workspace_slide_offset_x(2, 0, 1, 1.0, &unequal), Some(0.0));

        // Reverse 1 -> 0: Space 2 (at x=1080) exits to strip_right (3000) => +1920.
        assert_eq!(compute_workspace_slide_offset_x(2, 1, 0, 1.0, &unequal), Some(1920.0));
        // Space 0 (at x=0) starts at strip_left - width (-1080) => -1080.
        assert_eq!(compute_workspace_slide_offset_x(0, 1, 0, 0.0, &unequal), Some(-1080.0));

        // Multi-step jump 0 -> 2 on equal monitors.
        let equal = [
            RectI32::new(0, 0, 1920, 1080),
            RectI32::new(1920, 0, 1920, 1080),
        ];
        assert_eq!(compute_workspace_slide_offset_x(0, 0, 2, 1.0, &equal), Some(-3840.0));
        assert_eq!(compute_workspace_slide_offset_x(1, 0, 2, 1.0, &equal), Some(-3840.0));
        assert_eq!(compute_workspace_slide_offset_x(2, 0, 2, 0.0, &equal), Some(3840.0));
        assert_eq!(compute_workspace_slide_offset_x(3, 0, 2, 0.0, &equal), Some(3840.0));

        // Single monitor preserves 48px gutter.
        let single = [RectI32::new(0, 0, 1920, 1080)];
        assert_eq!(compute_workspace_slide_offset_x(0, 0, 1, 1.0, &single), Some(-1968.0));
        assert_eq!(compute_workspace_slide_offset_x(1, 0, 1, 0.0, &single), Some(1968.0));
    }

    #[test]
    fn vertical_2d_workspace_slide_handles_single_and_dual_monitors() {
        use crate::render::animations::WorkspaceSlideAxis;

        let single = [RectI32::new(0, 0, 1920, 1080)];
        // Downward transition Row 0 -> Row 1: old slides up (negative Y), new slides up from bottom (positive Y -> 0).
        assert_eq!(
            compute_workspace_slide_offset_2d(
                0,
                0,
                1,
                WorkspaceSlideAxis::Vertical { dir_y: 1 },
                0.5,
                &single,
                1080.0
            ),
            Some((0.0, -564.0))
        );
        assert_eq!(
            compute_workspace_slide_offset_2d(
                1,
                0,
                1,
                WorkspaceSlideAxis::Vertical { dir_y: 1 },
                0.0,
                &single,
                1080.0
            ),
            Some((0.0, 1128.0))
        );
        assert_eq!(
            compute_workspace_slide_offset_2d(
                1,
                0,
                1,
                WorkspaceSlideAxis::Vertical { dir_y: 1 },
                1.0,
                &single,
                1080.0
            ),
            Some((0.0, 0.0))
        );

        // Dual monitor vertical transition Row 1 (spaces 2, 3) -> Row 0 (spaces 0, 1).
        let dual = [
            RectI32::new(0, 0, 1920, 1080),
            RectI32::new(1920, 0, 1920, 1080),
        ];
        assert_eq!(
            compute_workspace_slide_offset_2d(
                3,
                2,
                0,
                WorkspaceSlideAxis::Vertical { dir_y: -1 },
                1.0,
                &dual,
                1080.0
            ),
            Some((0.0, 1128.0))
        );
        assert_eq!(
            compute_workspace_slide_offset_2d(
                1,
                2,
                0,
                WorkspaceSlideAxis::Vertical { dir_y: -1 },
                0.0,
                &dual,
                1080.0
            ),
            Some((0.0, -1128.0))
        );
    }

    #[test]
    fn all_workspaces_camera_homothety_matches_full_screen_and_grid_endpoints() {
        use crate::render::overlay::AllWorkspacesCell;

        let out_w = 1920.0_f32;
        let out_h = 1080.0_f32;
        let c0 = AllWorkspacesCell {
            row: 0,
            col: 0,
            flat_index: 0,
            x: 240.0,
            y: 180.0,
            w: 640.0,
            h: 360.0,
        };
        let c1 = AllWorkspacesCell {
            row: 0,
            col: 1,
            flat_index: 1,
            x: c0.x + c0.w + 20.0,
            y: c0.y,
            w: c0.w,
            h: c0.h,
        };

        let xform = |cam: AllWorkspacesCamera, x: f32, y: f32| -> (f32, f32) {
            (
                cam.pivot_x + (x - cam.pivot_x) * cam.zoom,
                cam.pivot_y + (y - cam.pivot_y) * cam.zoom,
            )
        };

        // At ov_p = 0.0, active cell c0 fills exact [0..1920, 0..1080].
        let cam0 = compute_all_workspaces_camera(out_w, out_h, Some(&c0), 0.0);
        let (x0, y0) = xform(cam0, c0.x, c0.y);
        let (x0_end, y0_end) = xform(cam0, c0.x + c0.w, c0.y + c0.h);
        assert!(x0.abs() < 1e-3 && y0.abs() < 1e-3, "got ({x0}, {y0})");
        assert!(
            (x0_end - out_w).abs() < 1e-2 && (y0_end - out_h).abs() < 1e-2,
            "got ({x0_end}, {y0_end})"
        );

        // At ov_p = 0.5, active cell is smoothly intermediate and adjacent card stays separated.
        let cam_mid = compute_all_workspaces_camera(out_w, out_h, Some(&c0), 0.5);
        let (xm, _) = xform(cam_mid, c0.x, c0.y);
        let (xm_end, _) = xform(cam_mid, c0.x + c0.w, c0.y + c0.h);
        let (x1m, _) = xform(cam_mid, c1.x, c1.y);
        let wm = xm_end - xm;
        assert!(wm > c0.w && wm < out_w, "mid width={wm}");
        assert!(
            (x1m - xm_end - 20.0 * cam_mid.zoom).abs() < 1e-2,
            "gap must scale rigidly with camera zoom"
        );

        // At ov_p = 1.0, camera zoom == 1.0 and coordinates match exact grid layout.
        let cam1 = compute_all_workspaces_camera(out_w, out_h, Some(&c0), 1.0);
        assert!((cam1.zoom - 1.0).abs() < 1e-5);
        let (x1, y1) = xform(cam1, c0.x, c0.y);
        assert!((x1 - c0.x).abs() < 1e-4 && (y1 - c0.y).abs() < 1e-4);
    }

    #[test]
    fn compute_cropped_texture_src_strips_csd_shadow_margin_and_preserves_non_csd() {
        // Non-CSD window: element geometry == content geometry -> uncropped.
        let non_csd_geo = Rectangle::new((100.0, 80.0).into(), (800.0, 600.0).into());
        let non_csd_view = Rectangle::new((0.0, 0.0).into(), (800.0, 600.0).into());
        let non_csd_buf = Rectangle::new((0.0, 0.0).into(), (800.0, 600.0).into());
        let tex_sz = Size::from((800, 600));
        let (v0, uv0) = compute_cropped_texture_src(
            non_csd_geo,
            non_csd_view,
            non_csd_buf,
            tex_sz,
            RectI32::new(100, 80, 800, 600),
        );
        assert!((v0.loc.x - 0.0).abs() < 1e-4 && (v0.size.w - 800.0).abs() < 1e-4);
        assert!((uv0[0] - 0.0).abs() < 1e-4 && (uv0[2] - 1.0).abs() < 1e-4);

        // CSD HiDPI (2x) window with 26px horizontal and 20px top shadow padding around 800x600 content.
        // Total surface: 852x652 logical -> 1704x1304 texture pixels.
        let csd_geo = Rectangle::new((74.0, 60.0).into(), (852.0, 652.0).into());
        let csd_view = Rectangle::new((0.0, 0.0).into(), (852.0, 652.0).into());
        let csd_buf = Rectangle::new((0.0, 0.0).into(), (1704.0, 1304.0).into());
        let csd_tex = Size::from((1704, 1304));
        let (v1, uv1) = compute_cropped_texture_src(
            csd_geo,
            csd_view,
            csd_buf,
            csd_tex,
            RectI32::new(100, 80, 800, 600),
        );
        assert!((v1.loc.x - 26.0).abs() < 1e-3 && (v1.loc.y - 20.0).abs() < 1e-3);
        assert!((v1.size.w - 800.0).abs() < 1e-3 && (v1.size.h - 600.0).abs() < 1e-3);
        assert!((uv1[0] - (26.0 / 852.0) as f32).abs() < 1e-4);
        assert!((uv1[1] - (20.0 / 652.0) as f32).abs() < 1e-4);
        assert!((uv1[2] - (800.0 / 852.0) as f32).abs() < 1e-4);
        assert!((uv1[3] - (600.0 / 652.0) as f32).abs() < 1e-4);
    }
}
