//! Compositor rendering coordination and strictly bounded per-output FBO pool accounting.

pub mod animations;
pub mod cursor;
pub mod decorations;
pub mod overlay;
pub mod scene;
pub mod shaders;
pub mod wallpaper;

pub use animations::{
    AnimationManager, LauncherMorphSample, LayerAnimPreset, SurfaceTransform, WindowAnimKind,
};
pub use cursor::{surface_cursor_hotspot, CursorCache};
pub use decorations::{
    DecorationCache, SsdButton, SsdHit, SSD_CORNER_RADIUS, SSD_TITLEBAR_HEIGHT,
};
pub use overlay::{
    DragLayoutPickerOverlay, FocusHintOverlay, MouseGestureOverlay, OverlayState,
    SnapLayoutModalOverlay, TilePreviewOverlay, TilingPopupOverlay,
};
pub use scene::{
    compose_output_elements, wl_surface_key, GpuWallpaperCache, RingoRenderElement, SceneBufferCache,
};
pub use shaders::RingoShaders;
pub use wallpaper::WallpaperManager;

use std::collections::HashMap;

/// Strictly bounded pool of 2 reusable blur/glass FBO slots per active output.
/// Entries are immediately evicted whenever an output resizes or disconnects.
#[derive(Default)]
pub struct FboPoolRegistry {
    slots: HashMap<String, (u32, u32, usize)>,
}

impl FboPoolRegistry {
    pub const FBOS_PER_OUTPUT: usize = 2;

    pub fn ensure_output(&mut self, output_name: &str, width: u32, height: u32) {
        let entry = self.slots.entry(output_name.to_string()).or_insert((0, 0, 0));
        if entry.0 != width || entry.1 != height {
            *entry = (width, height, Self::FBOS_PER_OUTPUT);
        }
    }

    pub fn remove_output(&mut self, output_name: &str) {
        self.slots.remove(output_name);
    }

    pub fn retain_outputs(&mut self, alive: &[String]) {
        self.slots.retain(|name, _| alive.iter().any(|a| a == name));
    }

    pub fn total_entries(&self) -> u64 {
        self.slots.values().map(|v| v.2 as u64).sum()
    }
}
