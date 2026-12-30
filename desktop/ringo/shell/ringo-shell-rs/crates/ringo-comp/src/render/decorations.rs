//! Compositor-native macOS 27 Server-Side Decorations (SSD) for undecorated X11/XWayland windows
//! and Wayland `xdg_toplevel` clients that negotiate `zxdg_toplevel_decoration_v1::Mode::ServerSide`.
//!
//! Layout matches `desktop/ringo/ui/theme-assets.nix` (`headerbar { min-height: 38px; }`) and
//! `org.gnome.desktop.wm.preferences button-layout = 'close,minimize,maximize:'`:
//! - Left-aligned 13px circular traffic lights (`close`, `minimize`, `maximize`) with 7px gap
//! - Vector `×` / `−` / `+` glyphs revealed when hovering the traffic-light cluster
//! - Muted gray buttons when unfocused (unless hovered)
//! - Centered, truncated window title using `cosmic-text`
//! - Exterior 6px resize border so client interior scrollbars/buttons are never stolen

use cosmic_text::{Attrs, Buffer, Color as TextColor, FontSystem, Metrics, Shaping, SwashCache};
use ringo_ipc::{AppearanceMode, RectI32};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::input::pointer::CursorIcon;
use smithay::utils::{Logical, Point, Transform as SmithayTransform};
use std::collections::{HashMap, HashSet};
use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub const SSD_TITLEBAR_HEIGHT: i32 = 38;
pub const SSD_RESIZE_BORDER: f64 = 6.0;
pub const SSD_CORNER_RADIUS: f32 = 14.0;

const LIGHT_RADIUS: f32 = 6.5;
const LIGHT_CENTER_Y: f64 = 19.0;
const CLOSE_CENTER_X: f64 = 20.5;
const MINIMIZE_CENTER_X: f64 = 40.5;
const MAXIMIZE_CENTER_X: f64 = 60.5;
const BUTTON_HIT_RADIUS: f64 = 8.5;
const CLUSTER_MIN_X: f64 = 10.0;
const CLUSTER_MAX_X: f64 = 72.0;
const CLUSTER_MIN_Y: f64 = 8.0;
const CLUSTER_MAX_Y: f64 = 30.0;
const CORNER_GRAB_SPAN: f64 = 12.0;
const TITLE_LEFT_MARGIN: f32 = 84.0;
const TITLE_RIGHT_MARGIN: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SsdButton {
    Close,
    Minimize,
    Maximize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsdHit {
    Button(SsdButton),
    Titlebar,
    Resize {
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitlebarKey {
    pub width: i32,
    pub scale_int: i32,
    pub title: String,
    pub focused: bool,
    pub appearance: AppearanceMode,
    pub cluster_hovered: bool,
    pub hovered_button: Option<SsdButton>,
    pub square_top: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitlebarKeyRef<'a> {
    pub width: i32,
    pub scale_int: i32,
    pub title: &'a str,
    pub focused: bool,
    pub appearance: AppearanceMode,
    pub cluster_hovered: bool,
    pub hovered_button: Option<SsdButton>,
    pub square_top: bool,
}

impl<'a> TitlebarKeyRef<'a> {
    fn matches(&self, owned: &TitlebarKey) -> bool {
        owned.width == self.width
            && owned.scale_int == self.scale_int
            && owned.focused == self.focused
            && owned.appearance == self.appearance
            && owned.cluster_hovered == self.cluster_hovered
            && owned.hovered_button == self.hovered_button
            && owned.square_top == self.square_top
            && owned.title == self.title
    }

    fn to_owned(&self) -> TitlebarKey {
        TitlebarKey {
            width: self.width,
            scale_int: self.scale_int,
            title: self.title.to_string(),
            focused: self.focused,
            appearance: self.appearance,
            cluster_hovered: self.cluster_hovered,
            hovered_button: self.hovered_button,
            square_top: self.square_top,
        }
    }
}

/// Strictly bounded per-window cache of rasterized SSD titlebar `MemoryRenderBuffer`s.
#[derive(Default)]
pub struct DecorationCache {
    entries: HashMap<u64, (TitlebarKey, MemoryRenderBuffer)>,
}

impl DecorationCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn get_or_rasterize(
        &mut self,
        window_id: u64,
        key: TitlebarKey,
        font_sys: &mut FontSystem,
        swash: &mut SwashCache,
    ) -> Option<&MemoryRenderBuffer> {
        let key_ref = TitlebarKeyRef {
            width: key.width,
            scale_int: key.scale_int,
            title: &key.title,
            focused: key.focused,
            appearance: key.appearance,
            cluster_hovered: key.cluster_hovered,
            hovered_button: key.hovered_button,
            square_top: key.square_top,
        };
        self.get_or_rasterize_ref(window_id, key_ref, font_sys, swash)
    }

    /// Zero-allocation cache hit path using a borrowed window title slice.
    pub fn get_or_rasterize_ref(
        &mut self,
        window_id: u64,
        key: TitlebarKeyRef<'_>,
        font_sys: &mut FontSystem,
        swash: &mut SwashCache,
    ) -> Option<&MemoryRenderBuffer> {
        let needs_rebuild = self
            .entries
            .get(&window_id)
            .is_none_or(|(existing, _)| !key.matches(existing));
        if needs_rebuild {
            let owned = key.to_owned();
            let scale_int = owned.scale_int.clamp(1, 3);
            let pixmap = rasterize_ssd_titlebar(&owned, font_sys, swash)?;
            let buf = MemoryRenderBuffer::from_slice(
                pixmap.data(),
                Fourcc::Abgr8888,
                (pixmap.width() as i32, pixmap.height() as i32),
                scale_int,
                SmithayTransform::Normal,
                None,
            );
            self.entries.insert(window_id, (owned, buf));
        }
        self.entries.get(&window_id).map(|(_, buf)| buf)
    }

    pub fn retain_windows(&mut self, alive_ids: &HashSet<u64>) {
        self.entries.retain(|id, _| alive_ids.contains(id));
    }
}

pub fn is_in_traffic_light_cluster(outer: RectI32, pos: Point<f64, Logical>) -> bool {
    let lx = pos.x - outer.x as f64;
    let ly = pos.y - outer.y as f64;
    (CLUSTER_MIN_X..=CLUSTER_MAX_X).contains(&lx) && (CLUSTER_MIN_Y..=CLUSTER_MAX_Y).contains(&ly)
}

pub fn hit_test_ssd(
    outer: RectI32,
    pos: Point<f64, Logical>,
    is_maximized: bool,
) -> Option<SsdHit> {
    let ox = outer.x as f64;
    let oy = outer.y as f64;
    let ow = outer.width.max(1) as f64;
    let oh = outer.height.max(1) as f64;

    let pad = if is_maximized { 0.0 } else { SSD_RESIZE_BORDER };
    if pos.x < ox - pad || pos.x > ox + ow + pad || pos.y < oy - pad || pos.y > oy + oh + pad {
        return None;
    }

    // Check traffic-light buttons first so clicks near the top-left corner remain easy to hit.
    let lx = pos.x - ox;
    let ly = pos.y - oy;
    if (lx - CLOSE_CENTER_X).hypot(ly - LIGHT_CENTER_Y) <= BUTTON_HIT_RADIUS {
        return Some(SsdHit::Button(SsdButton::Close));
    }
    if (lx - MINIMIZE_CENTER_X).hypot(ly - LIGHT_CENTER_Y) <= BUTTON_HIT_RADIUS {
        return Some(SsdHit::Button(SsdButton::Minimize));
    }
    if (lx - MAXIMIZE_CENTER_X).hypot(ly - LIGHT_CENTER_Y) <= BUTTON_HIT_RADIUS {
        return Some(SsdHit::Button(SsdButton::Maximize));
    }

    // Exterior resize strips (only for non-maximized windows; never steals client interior).
    if !is_maximized {
        let top_strip = pos.y >= oy - SSD_RESIZE_BORDER && pos.y < oy + 4.0;
        let bottom_strip = pos.y > oy + oh - 1.0 && pos.y <= oy + oh + SSD_RESIZE_BORDER;
        let left_strip = pos.x >= ox - SSD_RESIZE_BORDER && pos.x < ox + 1.0;
        let right_strip = pos.x > ox + ow - 1.0 && pos.x <= ox + ow + SSD_RESIZE_BORDER;
        if top_strip || bottom_strip || left_strip || right_strip {
            let mut left = left_strip;
            let mut right = right_strip;
            let mut top = top_strip;
            let mut bottom = bottom_strip;
            if pos.x < ox + CORNER_GRAB_SPAN {
                left = true;
            } else if pos.x > ox + ow - CORNER_GRAB_SPAN {
                right = true;
            }
            if pos.y < oy + CORNER_GRAB_SPAN {
                top = true;
            } else if pos.y > oy + oh - CORNER_GRAB_SPAN {
                bottom = true;
            }
            return Some(SsdHit::Resize {
                left,
                right,
                top,
                bottom,
            });
        }
    }

    if pos.x >= ox && pos.x <= ox + ow && pos.y >= oy && pos.y < oy + SSD_TITLEBAR_HEIGHT as f64 {
        return Some(SsdHit::Titlebar);
    }

    None
}

pub fn ssd_hit_cursor(hit: SsdHit) -> CursorIcon {
    match hit {
        SsdHit::Button(_) | SsdHit::Titlebar => CursorIcon::Default,
        SsdHit::Resize {
            left,
            right,
            top,
            bottom,
        } => match (left, right, top, bottom) {
            (true, false, true, false) => CursorIcon::NwResize,
            (false, true, true, false) => CursorIcon::NeResize,
            (true, false, false, true) => CursorIcon::SwResize,
            (false, true, false, true) => CursorIcon::SeResize,
            (_, _, true, false) => CursorIcon::NResize,
            (_, _, false, true) => CursorIcon::SResize,
            (true, false, _, _) => CursorIcon::WResize,
            (false, true, _, _) => CursorIcon::EResize,
            _ => CursorIcon::Default,
        },
    }
}

fn fill_top_rounded_rect_path(w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w * 0.5).min(h).max(0.0);
    let mut pb = PathBuilder::new();
    let k = 0.5522848 * r;
    if r > 0.01 {
        pb.move_to(r, 0.0);
        pb.line_to(w - r, 0.0);
        pb.cubic_to(w - r + k, 0.0, w, r - k, w, r);
        pb.line_to(w, h);
        pb.line_to(0.0, h);
        pb.line_to(0.0, r);
        pb.cubic_to(0.0, r - k, r - k, 0.0, r, 0.0);
    } else {
        pb.move_to(0.0, 0.0);
        pb.line_to(w, 0.0);
        pb.line_to(w, h);
        pb.line_to(0.0, h);
    }
    pb.close();
    pb.finish()
}

fn stroke_top_sides_border_path(w: f32, h: f32, r: f32, inset: f32) -> Option<tiny_skia::Path> {
    let x0 = inset;
    let y0 = inset;
    let x1 = (w - inset).max(x0);
    let r = (r - inset).min((x1 - x0) * 0.5).min(h - inset).max(0.0);
    let mut pb = PathBuilder::new();
    let k = 0.5522848 * r;
    pb.move_to(x0, h);
    if r > 0.01 {
        pb.line_to(x0, y0 + r);
        pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
        pb.line_to(x1 - r, y0);
        pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    } else {
        pb.line_to(x0, y0);
        pb.line_to(x1, y0);
    }
    pb.line_to(x1, h);
    pb.finish()
}

fn draw_circle(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    fill: Color,
    stroke: (Color, f32),
) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(fill);
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        paint.set_color(stroke.0);
        let mut st = Stroke::default();
        st.width = stroke.1;
        pixmap.stroke_path(&path, &paint, &st, Transform::identity(), None);
    }
}

fn draw_button_glyph(
    pixmap: &mut Pixmap,
    button: SsdButton,
    cx: f32,
    cy: f32,
    scale: f32,
) {
    let mut pb = PathBuilder::new();
    let color = match button {
        SsdButton::Close => {
            let d = 2.7 * scale;
            pb.move_to(cx - d, cy - d);
            pb.line_to(cx + d, cy + d);
            pb.move_to(cx + d, cy - d);
            pb.line_to(cx - d, cy + d);
            Color::from_rgba8(77, 0, 0, 210)
        }
        SsdButton::Minimize => {
            let d = 3.2 * scale;
            pb.move_to(cx - d, cy);
            pb.line_to(cx + d, cy);
            Color::from_rgba8(153, 87, 0, 215)
        }
        SsdButton::Maximize => {
            let d = 3.0 * scale;
            pb.move_to(cx - d, cy);
            pb.line_to(cx + d, cy);
            pb.move_to(cx, cy - d);
            pb.line_to(cx, cy + d);
            Color::from_rgba8(0, 101, 0, 215)
        }
    };
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(color);
        let mut st = Stroke::default();
        st.width = 1.35 * scale;
        st.line_cap = LineCap::Round;
        pixmap.stroke_path(&path, &paint, &st, Transform::identity(), None);
    }
}

fn button_colors(
    button: SsdButton,
    active: bool,
    hovered: bool,
    appearance: AppearanceMode,
) -> (Color, Color) {
    if !active {
        return match appearance {
            AppearanceMode::Light => (
                Color::from_rgba8(212, 212, 216, 255),
                Color::from_rgba8(189, 189, 194, 255),
            ),
            AppearanceMode::Dark => (
                Color::from_rgba8(85, 88, 99, 255),
                Color::from_rgba8(100, 104, 117, 255),
            ),
        };
    }
    match (button, hovered) {
        (SsdButton::Close, false) => (
            Color::from_rgba8(255, 95, 87, 255),
            Color::from_rgba8(224, 68, 62, 255),
        ),
        (SsdButton::Close, true) => (
            Color::from_rgba8(240, 74, 66, 255),
            Color::from_rgba8(204, 52, 46, 255),
        ),
        (SsdButton::Minimize, false) => (
            Color::from_rgba8(254, 188, 46, 255),
            Color::from_rgba8(216, 158, 36, 255),
        ),
        (SsdButton::Minimize, true) => (
            Color::from_rgba8(238, 172, 32, 255),
            Color::from_rgba8(198, 140, 24, 255),
        ),
        (SsdButton::Maximize, false) => (
            Color::from_rgba8(40, 200, 64, 255),
            Color::from_rgba8(26, 171, 41, 255),
        ),
        (SsdButton::Maximize, true) => (
            Color::from_rgba8(28, 182, 50, 255),
            Color::from_rgba8(18, 150, 32, 255),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_title_text(
    pixmap: &mut Pixmap,
    title: &str,
    logical_w: f32,
    scale: f32,
    color: [u8; 4],
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) {
    if title.is_empty()
        || font_sys.db().is_empty()
        || font_sys.get_font_matches(Attrs::new()).is_empty()
    {
        return;
    }
    let avail_w = (logical_w - TITLE_LEFT_MARGIN - TITLE_RIGHT_MARGIN) * scale;
    if avail_w <= 8.0 {
        return;
    }
    let font_size = 13.0 * scale;
    let metrics = Metrics::new(font_size, font_size * 1.25);

    // Single-pass shaping: shape the full title once.
    let mut buffer = Buffer::new(font_sys, metrics);
    buffer.set_size(font_sys, Some(4096.0), Some(font_size * 2.0));
    buffer.set_text(font_sys, title, Attrs::new(), Shaping::Advanced);
    buffer.shape_until_scroll(font_sys, false);

    let full_w = buffer
        .layout_runs()
        .map(|run| run.line_w)
        .fold(0.0_f32, f32::max);

    // If truncated, scan glyph advances in a single pass and re-shape once with ellipsis.
    let text_w = if full_w <= avail_w {
        full_w
    } else {
        let ellipsis_reserve = font_size * 0.95;
        let max_prefix_w = (avail_w - ellipsis_reserve).max(0.0);
        let mut cut_byte = 0usize;
        if let Some(run) = buffer.layout_runs().next() {
            for g in run.glyphs.iter() {
                if g.x + g.w > max_prefix_w {
                    break;
                }
                cut_byte = g.end.min(title.len());
            }
        }
        while cut_byte > 0 && !title.is_char_boundary(cut_byte) {
            cut_byte -= 1;
        }
        let mut fitted = String::with_capacity(cut_byte + 4);
        fitted.push_str(&title[..cut_byte]);
        fitted.push('…');
        buffer.set_text(font_sys, &fitted, Attrs::new(), Shaping::Advanced);
        buffer.shape_until_scroll(font_sys, false);
        buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0_f32, f32::max)
    };

    let min_x = (TITLE_LEFT_MARGIN * scale).round() as i32;
    let max_x = ((logical_w - 20.0) * scale).round() as i32;
    let ideal_x = ((logical_w * scale - text_w) * 0.5).round() as i32;
    let draw_x = ideal_x.clamp(min_x, (max_x - text_w.round() as i32).max(min_x));
    let draw_y = (((SSD_TITLEBAR_HEIGHT as f32 * scale) - font_size * 1.25) * 0.5).round() as i32;

    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let tc = TextColor::rgba(color[0], color[1], color[2], color[3]);
    let clip_right = max_x.min(pw);

    buffer.draw(font_sys, swash, tc, |gx, gy, _gw, _gh, col| {
        let px = gx + draw_x;
        let py = gy + draw_y;
        if px < min_x || px >= clip_right || py < 0 || py >= ph {
            return;
        }
        let a = col.a() as f32 / 255.0;
        let idx = ((py * pw + px) * 4) as usize;
        if idx + 3 < data.len() {
            let inv = 1.0 - a;
            data[idx] = (col.r() as f32 * a + data[idx] as f32 * inv) as u8;
            data[idx + 1] = (col.g() as f32 * a + data[idx + 1] as f32 * inv) as u8;
            data[idx + 2] = (col.b() as f32 * a + data[idx + 2] as f32 * inv) as u8;
            data[idx + 3] = (255.0 * (a + (data[idx + 3] as f32 / 255.0) * inv)).min(255.0) as u8;
        }
    });
}

/// Renders a macOS 27 SSD titlebar into a premultiplied RGBA `Pixmap` (`tiny_skia`).
/// Clamps dimensions to safe bounds and returns `None` on allocation failure (never panics).
pub fn rasterize_ssd_titlebar(
    key: &TitlebarKey,
    font_sys: &mut FontSystem,
    swash: &mut SwashCache,
) -> Option<Pixmap> {
    let scale_int = key.scale_int.clamp(1, 3);
    let scale = scale_int as f32;
    let clamped_w = key.width.clamp(64, 8192);
    let logical_w = clamped_w as f32;
    let pw = (clamped_w.saturating_mul(scale_int) as u32).clamp(1, 8192);
    let ph = (SSD_TITLEBAR_HEIGHT.saturating_mul(scale_int) as u32).clamp(1, 256);
    let w = pw as f32;
    let h = ph as f32;
    let corner_r = if key.square_top {
        0.0
    } else {
        SSD_CORNER_RADIUS * scale
    };

    let mut pixmap = Pixmap::new(pw, ph)?;

    let (bg, top_highlight, border, separator, title_color) = match key.appearance {
        AppearanceMode::Light => {
            let bg = if key.focused {
                Color::from_rgba8(242, 242, 245, 255)
            } else {
                Color::from_rgba8(232, 232, 236, 255)
            };
            let title_c = if key.focused {
                [0, 0, 0, 217]
            } else {
                [0, 0, 0, 122]
            };
            (
                bg,
                Color::from_rgba8(255, 255, 255, 178),
                Color::from_rgba8(0, 0, 0, 26),
                Color::from_rgba8(0, 0, 0, 28),
                title_c,
            )
        }
        AppearanceMode::Dark => {
            let bg = if key.focused {
                Color::from_rgba8(42, 45, 54, 255)
            } else {
                Color::from_rgba8(34, 37, 45, 255)
            };
            let title_c = if key.focused {
                [255, 255, 255, 230]
            } else {
                [255, 255, 255, 122]
            };
            (
                bg,
                Color::from_rgba8(255, 255, 255, 22),
                Color::from_rgba8(255, 255, 255, 51),
                Color::from_rgba8(255, 255, 255, 28),
                title_c,
            )
        }
    };

    // Base fill with rounded top corners and square bottom joining flush with client content.
    if let Some(bg_path) = fill_top_rounded_rect_path(w, h, corner_r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(bg);
        pixmap.fill_path(&bg_path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    // Subtle inner top specular highlight.
    if let Some(hi_path) = stroke_top_sides_border_path(w, h, corner_r, 1.5 * scale) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(top_highlight);
        let mut st = Stroke::default();
        st.width = 1.0 * scale;
        pixmap.stroke_path(&hi_path, &paint, &st, Transform::identity(), None);
    }

    // Outer 1px top/left/right border matching `tokens.json` `windowBorder`.
    if let Some(border_path) = stroke_top_sides_border_path(w, h, corner_r, 0.5 * scale) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(border);
        let mut st = Stroke::default();
        st.width = 1.0 * scale;
        pixmap.stroke_path(&border_path, &paint, &st, Transform::identity(), None);
    }

    // 1px bottom divider separating the SSD titlebar from client content.
    let mut sep_pb = PathBuilder::new();
    let sep_y = h - 0.5 * scale;
    sep_pb.move_to(0.0, sep_y);
    sep_pb.line_to(w, sep_y);
    if let Some(sep_path) = sep_pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = false;
        paint.set_color(separator);
        let mut st = Stroke::default();
        st.width = 1.0 * scale;
        pixmap.stroke_path(&sep_path, &paint, &st, Transform::identity(), None);
    }

    // macOS traffic-light buttons (left side: Close, Minimize, Maximize).
    let active_lights = key.focused || key.cluster_hovered;
    let buttons = [
        (SsdButton::Close, CLOSE_CENTER_X as f32),
        (SsdButton::Minimize, MINIMIZE_CENTER_X as f32),
        (SsdButton::Maximize, MAXIMIZE_CENTER_X as f32),
    ];
    for (btn, cx_log) in buttons {
        let cx = cx_log * scale;
        let cy = (LIGHT_CENTER_Y as f32) * scale;
        let hovered = key.hovered_button == Some(btn);
        let (fill, stroke_c) = button_colors(btn, active_lights, hovered, key.appearance);
        draw_circle(&mut pixmap, cx, cy, LIGHT_RADIUS * scale, fill, (stroke_c, 0.75 * scale));
        if key.cluster_hovered {
            draw_button_glyph(&mut pixmap, btn, cx, cy, scale);
        }
    }

    // Centered, truncated window title.
    draw_title_text(
        &mut pixmap,
        &key.title,
        logical_w,
        scale,
        title_color,
        font_sys,
        swash,
    );

    Some(pixmap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_traffic_lights_and_cluster_hover() {
        let outer = RectI32::new(100, 200, 800, 600);

        assert_eq!(
            hit_test_ssd(outer, (120.5, 219.0).into(), false),
            Some(SsdHit::Button(SsdButton::Close))
        );
        assert_eq!(
            hit_test_ssd(outer, (140.5, 219.0).into(), false),
            Some(SsdHit::Button(SsdButton::Minimize))
        );
        assert_eq!(
            hit_test_ssd(outer, (160.5, 219.0).into(), false),
            Some(SsdHit::Button(SsdButton::Maximize))
        );

        assert!(is_in_traffic_light_cluster(outer, (110.0, 219.0).into()));
        assert!(is_in_traffic_light_cluster(outer, (172.0, 219.0).into()));
        assert!(!is_in_traffic_light_cluster(outer, (180.0, 219.0).into()));
        assert!(!is_in_traffic_light_cluster(outer, (120.5, 236.0).into()));
    }

    #[test]
    fn hit_test_titlebar_and_client_interior() {
        let outer = RectI32::new(100, 200, 800, 600);
        assert_eq!(
            hit_test_ssd(outer, (400.0, 219.0).into(), false),
            Some(SsdHit::Titlebar)
        );
        // Inside client area passes through (`None`) so scrollbars/buttons remain clickable.
        assert_eq!(hit_test_ssd(outer, (400.0, 240.0).into(), false), None);
        assert_eq!(hit_test_ssd(outer, (897.0, 500.0).into(), false), None);
        assert_eq!(hit_test_ssd(outer, (103.0, 500.0).into(), false), None);
        assert_eq!(hit_test_ssd(outer, (400.0, 797.0).into(), false), None);
    }

    #[test]
    fn hit_test_exterior_resize_edges_and_maximized_disables_resize() {
        let outer = RectI32::new(100, 200, 800, 600);
        assert_eq!(
            hit_test_ssd(outer, (500.0, 197.0).into(), false),
            Some(SsdHit::Resize {
                left: false,
                right: false,
                top: true,
                bottom: false,
            })
        );
        assert_eq!(
            hit_test_ssd(outer, (500.0, 803.0).into(), false),
            Some(SsdHit::Resize {
                left: false,
                right: false,
                top: false,
                bottom: true,
            })
        );
        assert_eq!(
            hit_test_ssd(outer, (97.0, 500.0).into(), false),
            Some(SsdHit::Resize {
                left: true,
                right: false,
                top: false,
                bottom: false,
            })
        );
        assert_eq!(
            hit_test_ssd(outer, (903.0, 500.0).into(), false),
            Some(SsdHit::Resize {
                left: false,
                right: true,
                top: false,
                bottom: false,
            })
        );
        assert_eq!(
            hit_test_ssd(outer, (97.0, 197.0).into(), false),
            Some(SsdHit::Resize {
                left: true,
                right: false,
                top: true,
                bottom: false,
            })
        );
        assert_eq!(
            hit_test_ssd(outer, (903.0, 803.0).into(), false),
            Some(SsdHit::Resize {
                left: false,
                right: true,
                top: false,
                bottom: true,
            })
        );
        assert_eq!(
            hit_test_ssd(outer, (97.0, 803.0).into(), false),
            Some(SsdHit::Resize {
                left: true,
                right: false,
                top: false,
                bottom: true,
            })
        );
        assert_eq!(
            hit_test_ssd(outer, (903.0, 197.0).into(), false),
            Some(SsdHit::Resize {
                left: false,
                right: true,
                top: true,
                bottom: false,
            })
        );

        // Maximized disables exterior resize strips while preserving titlebar & buttons.
        assert_eq!(hit_test_ssd(outer, (500.0, 197.0).into(), true), None);
        assert_eq!(hit_test_ssd(outer, (500.0, 201.0).into(), true), Some(SsdHit::Titlebar));
        assert_eq!(
            hit_test_ssd(outer, (120.5, 219.0).into(), true),
            Some(SsdHit::Button(SsdButton::Close))
        );
    }

    #[test]
    fn rasterizer_draws_colored_traffic_lights_in_light_and_dark_modes() {
        let mut font_sys = FontSystem::new();
        let mut swash = SwashCache::new();

        for appearance in [AppearanceMode::Light, AppearanceMode::Dark] {
            let key = TitlebarKey {
                width: 640,
                scale_int: 1,
                title: "Blender".into(),
                focused: true,
                appearance,
                cluster_hovered: false,
                hovered_button: None,
                square_top: false,
            };
            let pixmap = rasterize_ssd_titlebar(&key, &mut font_sys, &mut swash).expect("titlebar pixmap");
            assert_eq!((pixmap.width(), pixmap.height()), (640, SSD_TITLEBAR_HEIGHT as u32));
            let px = |x: u32, y: u32| -> [u8; 4] {
                let i = ((y * pixmap.width() + x) * 4) as usize;
                let d = pixmap.data();
                [d[i], d[i + 1], d[i + 2], d[i + 3]]
            };

            let close = px(20, 19);
            assert_eq!(close[3], 255);
            assert!(close[0] > close[1] && close[0] > close[2], "close must be red: {close:?}");

            let minimize = px(40, 19);
            assert_eq!(minimize[3], 255);
            assert!(
                minimize[0] > minimize[2] && minimize[1] > minimize[2],
                "minimize must be yellow: {minimize:?}"
            );

            let maximize = px(60, 19);
            assert_eq!(maximize[3], 255);
            assert!(
                maximize[1] > maximize[0] && maximize[1] > maximize[2],
                "maximize must be green: {maximize:?}"
            );
        }
    }
}
