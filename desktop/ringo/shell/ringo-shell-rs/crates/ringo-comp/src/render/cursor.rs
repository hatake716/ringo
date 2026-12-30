//! XCursor theme loader + anti-aliased `tiny-skia` vector fallback + `CursorImageAttributes`
//! hotspot resolution for hardware DRM cursor plane (`Fourcc::Argb8888`, `Kind::Cursor`) scanout.
//!
//! - Parses standard freedesktop XCursor binary files directly (zero extra crate dependencies)
//!   from the active theme (`XCURSOR_THEME` / dconf `cursor-theme` -> `Ringo-Cursor-Dark`,
//!   `Ringo-Cursor-Light`, `Adwaita`).
//! - Caches bounded `MemoryRenderBuffer`s keyed by `(CursorIcon, scale_int)` with exact hotspots
//!   so cursor moves stay on the hardware KMS cursor plane without triggering full-frame GPU
//!   recomposition.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::input::pointer::{CursorIcon, CursorImageAttributes};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Transform};
use smithay::wayland::compositor::with_states;
use ringo_ipc::BoundedLruCache;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform as SkTransform};

/// Cached cursor buffer in `Fourcc::Argb8888` (premultiplied BGRA on LE, matching DRM cursor plane)
/// together with its logical hotspot offset relative to the top-left of the cursor buffer.
pub struct CachedCursor {
    pub buffer: MemoryRenderBuffer,
    pub hotspot: Point<i32, Logical>,
}

/// Strictly bounded per-output cursor texture cache (<= 48 entries, 1 MiB LRU).
pub struct CursorCache {
    theme_dirs: Vec<PathBuf>,
    base_size: u32,
    entries: BoundedLruCache<(CursorIcon, i32), CachedCursor>,
}

impl Default for CursorCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorCache {
    pub fn new() -> Self {
        let base_size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .or_else(read_dconf_cursor_size)
            .unwrap_or(24)
            .clamp(16, 64);

        let preferred_theme = std::env::var("XCURSOR_THEME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(read_dconf_cursor_theme);

        let mut theme_names: Vec<String> = Vec::new();
        if let Some(t) = preferred_theme {
            theme_names.push(t);
        }
        for fallback in ["Ringo-Cursor-Dark", "Ringo-Cursor-Light", "Adwaita", "default"] {
            if !theme_names.iter().any(|t| t == fallback) {
                theme_names.push(fallback.to_string());
            }
        }

        let theme_dirs = discover_cursor_dirs(&theme_names);
        Self {
            theme_dirs,
            base_size,
            entries: BoundedLruCache::new(48, 1024 * 1024),
        }
    }

    pub fn entry_count(&self) -> u64 {
        self.entries.len() as u64
    }

    /// Returns (and caches) a hardware-cursor-plane-friendly `CachedCursor` for `(icon, scale_int)`.
    pub fn get_or_load(&mut self, icon: CursorIcon, scale_int: i32) -> &CachedCursor {
        let scale = scale_int.clamp(1, 3);
        let key = (icon, scale);
        if !self.entries.contains_key(&key) {
            let target_px = (self.base_size * scale as u32).clamp(16, 64);
            let loaded = self
                .load_xcursor(icon, target_px, scale)
                .unwrap_or_else(|| render_fallback_cursor(icon, target_px, scale));
            let est_bytes = (target_px as usize) * (target_px as usize) * 4;
            self.entries.insert(key, loaded, est_bytes);
        }
        self.entries.get(&key).expect("cursor inserted")
    }

    fn load_xcursor(&self, icon: CursorIcon, target_px: u32, scale: i32) -> Option<CachedCursor> {
        let candidates = xcursor_candidate_names(icon);
        for dir in &self.theme_dirs {
            for &name in candidates {
                let path = dir.join(name);
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Some(parsed) = parse_xcursor_image(&bytes, target_px) {
                        // XCursor pixel data is already premultiplied LE u32 (0xAARRGGBB = BGRA bytes),
                        // which matches `Fourcc::Argb8888` directly.
                        let buf = MemoryRenderBuffer::from_slice(
                            &parsed.bgra,
                            Fourcc::Argb8888,
                            (parsed.width as i32, parsed.height as i32),
                            scale,
                            Transform::Normal,
                            None,
                        );
                        let hot_x = (parsed.xhot as f64 / scale as f64).round() as i32;
                        let hot_y = (parsed.yhot as f64 / scale as f64).round() as i32;
                        return Some(CachedCursor {
                            buffer: buf,
                            hotspot: Point::from((hot_x, hot_y)),
                        });
                    }
                }
            }
        }
        None
    }
}

/// Reads the client-set logical hotspot from a `wl_pointer.set_cursor` surface.
pub fn surface_cursor_hotspot(surface: &WlSurface) -> Point<i32, Logical> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Mutex<CursorImageAttributes>>()
            .and_then(|m| m.lock().ok())
            .map(|attrs| attrs.hotspot)
            .unwrap_or_else(|| (0, 0).into())
    })
}

fn read_dconf_cursor_theme() -> Option<String> {
    let out = std::process::Command::new("dconf")
        .args(["read", "/org/gnome/desktop/interface/cursor-theme"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout)
        .trim()
        .trim_matches('\'')
        .trim_matches('"')
        .to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn read_dconf_cursor_size() -> Option<u32> {
    let out = std::process::Command::new("dconf")
        .args(["read", "/org/gnome/desktop/interface/cursor-size"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().ok()
}

fn discover_cursor_dirs(themes: &[String]) -> Vec<PathBuf> {
    let mut icon_roots: Vec<PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(&home);
        icon_roots.push(h.join(".icons"));
        icon_roots.push(h.join(".local/share/icons"));
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_DIRS") {
        for part in xdg.split(':').filter(|s| !s.is_empty()) {
            icon_roots.push(PathBuf::from(part).join("icons"));
        }
    }
    icon_roots.push(PathBuf::from("/run/current-system/sw/share/icons"));
    icon_roots.push(PathBuf::from("/usr/share/icons"));

    let mut dirs = Vec::new();
    for theme in themes {
        for root in &icon_roots {
            let candidate = root.join(theme).join("cursors");
            if is_dir_not_dup(&candidate, &dirs) {
                dirs.push(candidate);
            }
        }
    }
    dirs
}

fn is_dir_not_dup(path: &Path, existing: &[PathBuf]) -> bool {
    path.is_dir() && !existing.iter().any(|p| p == path)
}

fn xcursor_candidate_names(icon: CursorIcon) -> &'static [&'static str] {
    match icon {
        CursorIcon::Default => &["default", "left_ptr", "arrow"],
        CursorIcon::Pointer => &["pointer", "hand2", "hand1", "pointing_hand"],
        CursorIcon::Text => &["text", "xterm", "ibeam"],
        CursorIcon::VerticalText => &["vertical-text", "text", "xterm"],
        CursorIcon::Crosshair => &["crosshair", "cross", "tcross"],
        CursorIcon::Move | CursorIcon::AllScroll => &["move", "fleur", "all-scroll", "grabbing"],
        CursorIcon::Grab => &["grab", "openhand", "hand1"],
        CursorIcon::Grabbing => &["grabbing", "closedhand", "fleur"],
        CursorIcon::NotAllowed | CursorIcon::NoDrop => {
            &["not-allowed", "crossed_circle", "no-drop", "circle"]
        }
        CursorIcon::Wait => &["wait", "watch"],
        CursorIcon::Progress => &["progress", "left_ptr_watch", "half-busy"],
        CursorIcon::Help => &["help", "question_arrow", "whats_this"],
        CursorIcon::ContextMenu => &["context-menu", "left_ptr"],
        CursorIcon::Copy => &["copy", "plus", "left_ptr"],
        CursorIcon::Alias => &["alias", "link", "left_ptr"],
        CursorIcon::Cell => &["cell", "plus", "crosshair"],
        CursorIcon::ZoomIn => &["zoom-in", "plus", "default"],
        CursorIcon::ZoomOut => &["zoom-out", "default"],
        CursorIcon::NResize => &["n-resize", "top_side", "ns-resize", "sb_v_double_arrow"],
        CursorIcon::SResize => &["s-resize", "bottom_side", "ns-resize", "sb_v_double_arrow"],
        CursorIcon::NsResize | CursorIcon::RowResize => {
            &["ns-resize", "row-resize", "sb_v_double_arrow", "v_double_arrow"]
        }
        CursorIcon::EResize => &["e-resize", "right_side", "ew-resize", "sb_h_double_arrow"],
        CursorIcon::WResize => &["w-resize", "left_side", "ew-resize", "sb_h_double_arrow"],
        CursorIcon::EwResize | CursorIcon::ColResize => {
            &["ew-resize", "col-resize", "sb_h_double_arrow", "h_double_arrow"]
        }
        CursorIcon::NeResize => &["ne-resize", "top_right_corner", "nesw-resize", "fd_double_arrow"],
        CursorIcon::SwResize => &["sw-resize", "bottom_left_corner", "nesw-resize", "fd_double_arrow"],
        CursorIcon::NeswResize => &["nesw-resize", "fd_double_arrow", "top_right_corner"],
        CursorIcon::NwResize => &["nw-resize", "top_left_corner", "nwse-resize", "bd_double_arrow"],
        CursorIcon::SeResize => &["se-resize", "bottom_right_corner", "nwse-resize", "bd_double_arrow"],
        CursorIcon::NwseResize => &["nwse-resize", "bd_double_arrow", "top_left_corner"],
        _ => &["default", "left_ptr", "arrow"],
    }
}

pub struct ParsedXCursor {
    pub width: u32,
    pub height: u32,
    pub xhot: u32,
    pub yhot: u32,
    pub bgra: Vec<u8>,
}

const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

/// Parses a freedesktop XCursor binary file and extracts the image chunk closest to `target_px`
/// (capped at 64px so it always fits on hardware DRM cursor planes).
pub fn parse_xcursor_image(bytes: &[u8], target_px: u32) -> Option<ParsedXCursor> {
    if bytes.len() < 16 || &bytes[0..4] != b"Xcur" {
        return None;
    }
    let header_size = read_u32_le(bytes, 4)? as usize;
    let ntoc = read_u32_le(bytes, 12)? as usize;
    if header_size < 16 || ntoc == 0 || ntoc > 4096 {
        return None;
    }

    let mut best_pos: Option<(u32, usize)> = None;
    for i in 0..ntoc {
        let off = header_size.checked_add(i.checked_mul(12)?)?;
        let chunk_type = read_u32_le(bytes, off)?;
        let subtype = read_u32_le(bytes, off + 4)?;
        let pos = read_u32_le(bytes, off + 8)? as usize;
        if chunk_type != XCURSOR_IMAGE_TYPE {
            continue;
        }
        // Prefer sizes <= 64px (hardware DRM cursor plane limit) and closest to target_px.
        let dist = subtype.abs_diff(target_px) + if subtype > 64 { 1000 } else { 0 };
        if best_pos.is_none_or(|(best_d, _)| dist < best_d) {
            best_pos = Some((dist, pos));
        }
    }

    let (_, pos) = best_pos?;
    let chunk_header = read_u32_le(bytes, pos)? as usize;
    let chunk_type = read_u32_le(bytes, pos + 4)?;
    if chunk_header < 36 || chunk_type != XCURSOR_IMAGE_TYPE {
        return None;
    }
    let width = read_u32_le(bytes, pos + 16)?;
    let height = read_u32_le(bytes, pos + 20)?;
    let xhot = read_u32_le(bytes, pos + 24)?;
    let yhot = read_u32_le(bytes, pos + 28)?;
    if width == 0 || height == 0 || width > 256 || height > 256 {
        return None;
    }
    let pixel_bytes = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    let data_start = pos.checked_add(chunk_header)?;
    let data_end = data_start.checked_add(pixel_bytes)?;
    let slice = bytes.get(data_start..data_end)?;

    Some(ParsedXCursor {
        width,
        height,
        xhot: xhot.min(width.saturating_sub(1)),
        yhot: yhot.min(height.saturating_sub(1)),
        bgra: slice.to_vec(),
    })
}

/// Crisp anti-aliased `tiny-skia` vector cursor fallback (macOS dark fill + crisp white rim)
/// used whenever no XCursor theme file is installed (e.g. headless tests).
fn render_fallback_cursor(icon: CursorIcon, target_px: u32, scale: i32) -> CachedCursor {
    let sz = target_px.clamp(24, 64);
    let s = sz as f32 / 24.0;
    let mut pixmap = Pixmap::new(sz, sz).unwrap_or_else(|| Pixmap::new(24, 24).unwrap());

    let mut fill_dark = Paint::default();
    fill_dark.set_color(Color::from_rgba8(18, 18, 22, 255));
    fill_dark.anti_alias = true;

    let mut stroke_white = Paint::default();
    stroke_white.set_color(Color::from_rgba8(255, 255, 255, 255));
    stroke_white.anti_alias = true;

    let mut stroke_dark = Paint::default();
    stroke_dark.set_color(Color::from_rgba8(18, 18, 22, 255));
    stroke_dark.anti_alias = true;

    let tf = SkTransform::from_scale(s, s);
    let (hot_x, hot_y) = match icon {
        CursorIcon::Text | CursorIcon::VerticalText => {
            let mut pb = PathBuilder::new();
            pb.move_to(9.0, 4.0);
            pb.line_to(15.0, 4.0);
            pb.move_to(12.0, 4.0);
            pb.line_to(12.0, 20.0);
            pb.move_to(9.0, 20.0);
            pb.line_to(15.0, 20.0);
            if let Some(path) = pb.finish() {
                let mut outer = Stroke::default();
                outer.width = 3.2;
                pixmap.stroke_path(&path, &stroke_white, &outer, tf, None);
                let mut inner = Stroke::default();
                inner.width = 1.4;
                pixmap.stroke_path(&path, &stroke_dark, &inner, tf, None);
            }
            (12.0, 12.0)
        }
        CursorIcon::Crosshair | CursorIcon::Cell => {
            let mut pb = PathBuilder::new();
            pb.move_to(12.0, 3.0);
            pb.line_to(12.0, 21.0);
            pb.move_to(3.0, 12.0);
            pb.line_to(21.0, 12.0);
            if let Some(path) = pb.finish() {
                let mut outer = Stroke::default();
                outer.width = 3.2;
                pixmap.stroke_path(&path, &stroke_white, &outer, tf, None);
                let mut inner = Stroke::default();
                inner.width = 1.4;
                pixmap.stroke_path(&path, &stroke_dark, &inner, tf, None);
            }
            (12.0, 12.0)
        }
        CursorIcon::EwResize | CursorIcon::EResize | CursorIcon::WResize | CursorIcon::ColResize => {
            let mut pb = PathBuilder::new();
            pb.move_to(3.0, 12.0);
            pb.line_to(8.0, 7.5);
            pb.line_to(8.0, 10.5);
            pb.line_to(16.0, 10.5);
            pb.line_to(16.0, 7.5);
            pb.line_to(21.0, 12.0);
            pb.line_to(16.0, 16.5);
            pb.line_to(16.0, 13.5);
            pb.line_to(8.0, 13.5);
            pb.line_to(8.0, 16.5);
            pb.close();
            if let Some(path) = pb.finish() {
                let mut rim = Stroke::default();
                rim.width = 2.0;
                pixmap.stroke_path(&path, &stroke_white, &rim, tf, None);
                pixmap.fill_path(&path, &fill_dark, FillRule::Winding, tf, None);
            }
            (12.0, 12.0)
        }
        CursorIcon::NsResize | CursorIcon::NResize | CursorIcon::SResize | CursorIcon::RowResize => {
            let mut pb = PathBuilder::new();
            pb.move_to(12.0, 3.0);
            pb.line_to(16.5, 8.0);
            pb.line_to(13.5, 8.0);
            pb.line_to(13.5, 16.0);
            pb.line_to(16.5, 16.0);
            pb.line_to(12.0, 21.0);
            pb.line_to(7.5, 16.0);
            pb.line_to(10.5, 16.0);
            pb.line_to(10.5, 8.0);
            pb.line_to(7.5, 8.0);
            pb.close();
            if let Some(path) = pb.finish() {
                let mut rim = Stroke::default();
                rim.width = 2.0;
                pixmap.stroke_path(&path, &stroke_white, &rim, tf, None);
                pixmap.fill_path(&path, &fill_dark, FillRule::Winding, tf, None);
            }
            (12.0, 12.0)
        }
        _ => {
            // Classic macOS crisp dark arrow with white border.
            let mut pb = PathBuilder::new();
            pb.move_to(2.0, 2.0);
            pb.line_to(2.0, 19.5);
            pb.line_to(6.2, 15.6);
            pb.line_to(9.0, 21.5);
            pb.line_to(11.6, 20.3);
            pb.line_to(8.8, 14.5);
            pb.line_to(14.6, 14.5);
            pb.close();
            if let Some(path) = pb.finish() {
                let mut rim = Stroke::default();
                rim.width = 2.2;
                pixmap.stroke_path(&path, &stroke_white, &rim, tf, None);
                pixmap.fill_path(&path, &fill_dark, FillRule::Winding, tf, None);
            }
            (2.0, 2.0)
        }
    };

    // Convert tiny-skia premultiplied RGBA -> premultiplied BGRA for `Fourcc::Argb8888`.
    let mut bgra = pixmap.take();
    for chunk in bgra.chunks_exact_mut(4) {
        chunk.swap(0, 2);
    }

    let buffer = MemoryRenderBuffer::from_slice(
        &bgra,
        Fourcc::Argb8888,
        (sz as i32, sz as i32),
        scale,
        Transform::Normal,
        None,
    );
    let hx = (hot_x * s / scale as f32).round() as i32;
    let hy = (hot_y * s / scale as f32).round() as i32;
    CachedCursor {
        buffer,
        hotspot: Point::from((hx, hy)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_xcursor_binary() {
        let mut data = Vec::new();
        data.extend_from_slice(b"Xcur");
        data.extend_from_slice(&16u32.to_le_bytes()); // header size
        data.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // version
        data.extend_from_slice(&1u32.to_le_bytes()); // ntoc
        // TOC entry (12 bytes) at offset 16 -> chunk starts at offset 28
        data.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        data.extend_from_slice(&24u32.to_le_bytes()); // nominal size
        data.extend_from_slice(&28u32.to_le_bytes()); // position
        // Image chunk header (36 bytes) at offset 28
        data.extend_from_slice(&36u32.to_le_bytes()); // chunk header size
        data.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        data.extend_from_slice(&24u32.to_le_bytes()); // subtype
        data.extend_from_slice(&1u32.to_le_bytes()); // version
        data.extend_from_slice(&2u32.to_le_bytes()); // width
        data.extend_from_slice(&2u32.to_le_bytes()); // height
        data.extend_from_slice(&1u32.to_le_bytes()); // xhot
        data.extend_from_slice(&1u32.to_le_bytes()); // yhot
        data.extend_from_slice(&0u32.to_le_bytes()); // delay
        // 4 pixels (ARGB LE = [B, G, R, A])
        for _ in 0..4 {
            data.extend_from_slice(&0xff11_2233u32.to_le_bytes());
        }

        let parsed = parse_xcursor_image(&data, 24).expect("valid synthetic xcursor");
        assert_eq!(parsed.width, 2);
        assert_eq!(parsed.height, 2);
        assert_eq!(parsed.xhot, 1);
        assert_eq!(parsed.yhot, 1);
        assert_eq!(parsed.bgra.len(), 16);
        assert_eq!(&parsed.bgra[0..4], &[0x33, 0x22, 0x11, 0xff]);
    }
}
