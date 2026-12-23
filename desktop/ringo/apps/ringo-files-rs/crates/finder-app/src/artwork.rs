use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::Path;
use std::rc::Rc;

use gdk::prelude::*;
use gtk::prelude::*;

use finder_model::{user_dirs, user_trash_files_dir, FileEntry, FileKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn hex(v: u32) -> Self {
        Self {
            r: ((v >> 16) & 0xFF) as u8,
            g: ((v >> 8) & 0xFF) as u8,
            b: (v & 0xFF) as u8,
            a: 255,
        }
    }

    pub fn from_hex_str(s: &str) -> Option<Self> {
        let hex = s.trim().trim_start_matches('#');
        if hex.len() == 6 {
            u32::from_str_radix(hex, 16).ok().map(Self::hex)
        } else {
            None
        }
    }

    pub const fn with_alpha(self, alpha: f64) -> Self {
        let a = (alpha * 255.0) as i32;
        let clamped = if a < 0 {
            0
        } else if a > 255 {
            255
        } else {
            a as u8
        };
        Self { a: clamped, ..self }
    }

    pub fn mix(self, other: Self, t: f64) -> Self {
        let k = t.clamp(0.0, 1.0);
        let inv = 1.0 - k;
        Self {
            r: ((self.r as f64) * inv + (other.r as f64) * k).round() as u8,
            g: ((self.g as f64) * inv + (other.g as f64) * k).round() as u8,
            b: ((self.b as f64) * inv + (other.b as f64) * k).round() as u8,
            a: ((self.a as f64) * inv + (other.a as f64) * k).round() as u8,
        }
    }

    pub fn to_u32(self) -> u32 {
        ((self.r as u32) << 24) | ((self.g as u32) << 16) | ((self.b as u32) << 8) | (self.a as u32)
    }

    fn set_source(self, cr: &cairo::Context) {
        cr.set_source_rgba(
            self.r as f64 / 255.0,
            self.g as f64 / 255.0,
            self.b as f64 / 255.0,
            self.a as f64 / 255.0,
        );
    }

    fn tuple(self) -> (f64, f64, f64, f64) {
        (
            self.r as f64 / 255.0,
            self.g as f64 / 255.0,
            self.b as f64 / 255.0,
            self.a as f64 / 255.0,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VectorIcon {
    None,
    Folder,
    House,
    Clock,
    Display,
    Document,
    ArrowDownCircle,
    Photo,
    MusicNote,
    Film,
    Share,
    HardDrive,
    UsbDrive,
    Trash,
    Globe,
    Plus,
    Eject,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronDown,
    Grid,
    List,
    Columns,
    Ellipsis,
    Magnifier,
    Xmark,
    Terminal,
    Pencil,
    Gear,
    Info,
    Tag,
    FolderPlus,
    ArrowUpRight,
    Sidebar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FileCategoryArt {
    Image,
    Video,
    Audio,
    Pdf,
    Text,
    Code,
    Archive,
    Document,
    Spreadsheet,
    Presentation,
    DiskImage,
    Font,
    Web,
    Generic,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CachedFileKey {
    is_dir: bool,
    folder_glyph: VectorIcon,
    art: FileCategoryArt,
    ext: String,
    exec_card: bool,
    tag_hex: Option<String>,
    is_symlink: bool,
    dimmed: bool,
    size_px: u32,
    dark: bool,
    scale: i32,
    accent_rgba: u32,
}

thread_local! {
    static VECTOR_CACHE: RefCell<HashMap<(VectorIcon, u32, u32, i32), gdk::Texture>> =
        RefCell::new(HashMap::new());
    static FILE_CACHE: RefCell<HashMap<CachedFileKey, gdk::Texture>> =
        RefCell::new(HashMap::new());
}

fn surface_to_texture(mut surface: cairo::ImageSurface, scale: i32) -> gdk::Texture {
    let w = surface.width();
    let h = surface.height();
    let stride = surface.stride() as usize;
    surface.flush();
    let data = surface
        .data()
        .map(|d| d.to_vec())
        .unwrap_or_else(|_| vec![0u8; stride * (h as usize)]);
    let bytes = glib::Bytes::from_owned(data);
    let _ = scale;
    gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, stride).upcast()
}

fn create_cairo_surface(width: i32, height: i32, scale: i32) -> Option<(cairo::ImageSurface, cairo::Context)> {
    let s = scale.max(1);
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width * s, height * s).ok()?;
    let cr = cairo::Context::new(&surface).ok()?;
    cr.scale(s as f64, s as f64);
    Some((surface, cr))
}

fn rounded_rect_path_radii(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r_tl: f64, r_tr: f64, r_br: f64, r_bl: f64) {
    let max_r = (w * 0.5).min(h * 0.5).max(0.0);
    let tl = r_tl.min(max_r);
    let tr = r_tr.min(max_r);
    let br = r_br.min(max_r);
    let bl = r_bl.min(max_r);

    cr.new_sub_path();
    cr.move_to(x + tl, y);
    cr.line_to(x + w - tr, y);
    if tr > 0.0 {
        cr.arc(x + w - tr, y + tr, tr, -PI / 2.0, 0.0);
    }
    cr.line_to(x + w, y + h - br);
    if br > 0.0 {
        cr.arc(x + w - br, y + h - br, br, 0.0, PI / 2.0);
    }
    cr.line_to(x + bl, y + h);
    if bl > 0.0 {
        cr.arc(x + bl, y + h - bl, bl, PI / 2.0, PI);
    }
    cr.line_to(x, y + tl);
    if tl > 0.0 {
        cr.arc(x + tl, y + tl, tl, PI, 1.5 * PI);
    }
    cr.close_path();
}

fn rounded_rect_path(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    rounded_rect_path_radii(cr, x, y, w, h, r, r, r, r);
}

fn fill_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64, color: RgbaColor) {
    rounded_rect_path(cr, x, y, w, h, r);
    color.set_source(cr);
    let _ = cr.fill();
}

fn stroke_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64, color: RgbaColor, lw: f64) {
    rounded_rect_path(cr, x, y, w, h, r);
    color.set_source(cr);
    cr.set_line_width(lw);
    let _ = cr.stroke();
}

fn fill_vertical_gradient(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    r: f64,
    top: RgbaColor,
    bottom: RgbaColor,
) {
    let grad = cairo::LinearGradient::new(0.0, y, 0.0, y + h);
    let (tr, tg, tb, ta) = top.tuple();
    let (br, bg, bb, ba) = bottom.tuple();
    grad.add_color_stop_rgba(0.0, tr, tg, tb, ta);
    grad.add_color_stop_rgba(1.0, br, bg, bb, ba);
    rounded_rect_path(cr, x, y, w, h, r);
    let _ = cr.set_source(&grad);
    let _ = cr.fill();
}

fn draw_soft_shadow(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64, alpha: f64, dy: f64, spread: f64) {
    for step in 0..2 {
        let expand = (step as f64 + 1.0) * spread * 0.5;
        let a = alpha * (if step == 0 { 0.6 } else { 0.3 });
        fill_rounded_rect(
            cr,
            x - expand * 0.5,
            y + dy - expand * 0.25,
            w + expand,
            h + expand * 0.75,
            r + expand * 0.4,
            RgbaColor::rgba(0, 0, 0, (a * 255.0) as u8),
        );
    }
}

pub fn accent_color(dark: bool) -> RgbaColor {
    crate::glass::effective_accent_rgba(dark)
}

fn srgb_channel_to_linear(c: u8) -> f64 {
    let s = c as f64 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(c: RgbaColor) -> f64 {
    0.2126 * srgb_channel_to_linear(c.r)
        + 0.7152 * srgb_channel_to_linear(c.g)
        + 0.0722 * srgb_channel_to_linear(c.b)
}

fn white_contrast_ratio(c: RgbaColor) -> f64 {
    1.05 / (relative_luminance(c) + 0.05)
}

/// Ensure accent-colored glyphs/labels remain legible on white document pages
/// (for example, pastel Matugen dark-mode primary accents like `#ffb3ae`).
pub(crate) fn document_accent_color(accent: RgbaColor) -> RgbaColor {
    if white_contrast_ratio(accent) >= 3.5 {
        return accent;
    }
    let black = RgbaColor::hex(0x000000);
    for step in 1..=20 {
        let cand = accent.mix(black, step as f64 / 20.0);
        if white_contrast_ratio(cand) >= 3.5 {
            return cand;
        }
    }
    accent.mix(black, 0.5)
}

fn folder_palette(accent: RgbaColor, tag_color: Option<RgbaColor>) -> (RgbaColor, RgbaColor, RgbaColor, RgbaColor) {
    let black = RgbaColor::hex(0x000000);
    let white = RgbaColor::hex(0xFFFFFF);

    let mut back = accent.mix(black, 0.14);
    let mut front_top = accent.mix(white, 0.22);
    let mut front_bottom = accent;
    let mut glyph_c = accent.mix(black, 0.36);

    if let Some(tag) = tag_color {
        back = back.mix(tag, 0.65);
        front_top = front_top.mix(tag, 0.65);
        front_bottom = front_bottom.mix(tag, 0.65);
        glyph_c = glyph_c.mix(tag.mix(black, 0.36), 0.65);
    }

    (back, front_top, front_bottom, glyph_c.with_alpha(0.85))
}

pub fn draw_vector_icon(cr: &cairo::Context, icon: VectorIcon, x: f64, y: f64, size: f64, color: RgbaColor, weight: f64) {
    if icon == VectorIcon::None || size <= 0.0 {
        return;
    }
    let u = size / 20.0;
    let stroke_w = (1.7 * u * weight).max(0.85);
    let at = |gx: f64, gy: f64| -> (f64, f64) { (x + gx * u, y + gy * u) };

    let line = |x1: f64, y1: f64, x2: f64, y2: f64| {
        let (px1, py1) = at(x1, y1);
        let (px2, py2) = at(x2, y2);
        cr.move_to(px1, py1);
        cr.line_to(px2, py2);
        let _ = cr.stroke();
    };

    let poly = |pts: &[(f64, f64)], closed: bool| {
        if pts.is_empty() {
            return;
        }
        let (sx, sy) = at(pts[0].0, pts[0].1);
        cr.move_to(sx, sy);
        for &(gx, gy) in &pts[1..] {
            let (px, py) = at(gx, gy);
            cr.line_to(px, py);
        }
        if closed {
            cr.close_path();
        }
        let _ = cr.stroke();
    };

    let circle = |cx: f64, cy: f64, r: f64| {
        let (px, py) = at(cx, cy);
        cr.new_sub_path();
        cr.arc(px, py, r * u, 0.0, 2.0 * PI);
        let _ = cr.stroke();
    };

    let arc = |cx: f64, cy: f64, r: f64, start_deg: f64, sweep_deg: f64| {
        let (px, py) = at(cx, cy);
        let a0 = start_deg * PI / 180.0;
        let a1 = (start_deg + sweep_deg) * PI / 180.0;
        cr.new_sub_path();
        if sweep_deg >= 0.0 {
            cr.arc(px, py, r * u, a0, a1);
        } else {
            cr.arc_negative(px, py, r * u, a0, a1);
        }
        let _ = cr.stroke();
    };

    let dot = |cx: f64, cy: f64, r: f64| {
        let (px, py) = at(cx, cy);
        cr.new_sub_path();
        cr.arc(px, py, r * u, 0.0, 2.0 * PI);
        let _ = cr.fill();
    };

    let rrect = |rx: f64, ry: f64, rw: f64, rh: f64, r: f64| {
        stroke_rounded_rect(
            cr,
            x + rx * u - stroke_w * 0.5,
            y + ry * u - stroke_w * 0.5,
            rw * u + stroke_w,
            rh * u + stroke_w,
            r * u + stroke_w * 0.5,
            color,
            stroke_w,
        );
    };

    cr.save().ok();
    color.set_source(cr);
    cr.set_line_width(stroke_w);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);

    match icon {
        VectorIcon::None => {}
        VectorIcon::Xmark => {
            line(5.0, 5.0, 15.0, 15.0);
            line(5.0, 15.0, 15.0, 5.0);
        }
        VectorIcon::Plus => {
            line(10.0, 4.0, 10.0, 16.0);
            line(4.0, 10.0, 16.0, 10.0);
        }
        VectorIcon::Ellipsis => {
            circle(10.0, 10.0, 8.0);
            dot(6.2, 10.0, 1.15);
            dot(10.0, 10.0, 1.15);
            dot(13.8, 10.0, 1.15);
        }
        VectorIcon::ChevronLeft => poly(&[(12.5, 4.0), (6.5, 10.0), (12.5, 16.0)], false),
        VectorIcon::ChevronRight => poly(&[(7.5, 4.0), (13.5, 10.0), (7.5, 16.0)], false),
        VectorIcon::ChevronUp => poly(&[(4.0, 12.5), (10.0, 6.5), (16.0, 12.5)], false),
        VectorIcon::ChevronDown => poly(&[(4.0, 7.5), (10.0, 13.5), (16.0, 7.5)], false),
        VectorIcon::Magnifier => {
            circle(8.5, 8.5, 5.5);
            line(12.6, 12.6, 16.5, 16.5);
        }
        VectorIcon::Gear => {
            circle(10.0, 10.0, 2.6);
            circle(10.0, 10.0, 5.6);
            for i in 0..8 {
                let a = (i as f64) * PI / 4.0;
                line(10.0 + 5.8 * a.cos(), 10.0 + 5.8 * a.sin(), 10.0 + 8.0 * a.cos(), 10.0 + 8.0 * a.sin());
            }
        }
        VectorIcon::Sidebar => {
            rrect(2.5, 4.0, 15.0, 12.0, 2.5);
            line(8.0, 4.0, 8.0, 16.0);
            line(4.5, 7.0, 6.0, 7.0);
            line(4.5, 9.5, 6.0, 9.5);
        }
        VectorIcon::Info => {
            circle(10.0, 10.0, 8.0);
            line(10.0, 9.0, 10.0, 14.5);
            dot(10.0, 6.0, 1.1);
        }
        VectorIcon::Globe => {
            circle(10.0, 10.0, 8.0);
            line(2.0, 10.0, 18.0, 10.0);
            stroke_rounded_rect(cr, x + 6.2 * u, y + 2.0 * u, 7.6 * u, 16.0 * u, 3.8 * u, color, stroke_w);
        }
        VectorIcon::Display => {
            rrect(2.5, 3.5, 15.0, 10.0, 1.8);
            line(10.0, 13.5, 10.0, 16.5);
            line(6.5, 16.5, 13.5, 16.5);
        }
        VectorIcon::Folder => {
            poly(
                &[
                    (2.5, 15.5),
                    (2.5, 5.0),
                    (7.5, 5.0),
                    (9.0, 6.8),
                    (17.5, 6.8),
                    (17.5, 15.5),
                ],
                true,
            );
            line(2.5, 9.0, 17.5, 9.0);
        }
        VectorIcon::Document => {
            poly(&[(4.2, 2.2), (11.8, 2.2), (15.8, 6.2), (15.8, 17.8), (4.2, 17.8)], true);
            poly(&[(11.8, 2.2), (11.8, 6.2), (15.8, 6.2)], false);
            line(7.0, 10.2, 13.0, 10.2);
            line(7.0, 13.5, 11.2, 13.5);
        }
        VectorIcon::Trash => {
            line(3.0, 5.0, 17.0, 5.0);
            poly(&[(7.5, 5.0), (8.0, 2.8), (12.0, 2.8), (12.5, 5.0)], false);
            poly(&[(4.8, 5.0), (5.8, 17.0), (14.2, 17.0), (15.2, 5.0)], false);
            line(8.3, 8.0, 8.5, 14.0);
            line(11.7, 8.0, 11.5, 14.0);
        }
        VectorIcon::Share => {
            poly(&[(7.0, 7.5), (4.5, 7.5), (4.5, 17.5), (15.5, 17.5), (15.5, 7.5), (13.0, 7.5)], false);
            line(10.0, 2.5, 10.0, 12.0);
            poly(&[(7.0, 5.5), (10.0, 2.5), (13.0, 5.5)], false);
        }
        VectorIcon::House => {
            poly(&[(2.5, 9.5), (10.0, 3.0), (17.5, 9.5)], false);
            poly(&[(4.5, 8.0), (4.5, 17.0), (15.5, 17.0), (15.5, 8.0)], false);
            poly(&[(8.2, 17.0), (8.2, 12.0), (11.8, 12.0), (11.8, 17.0)], false);
        }
        VectorIcon::Clock => {
            circle(10.0, 10.0, 8.0);
            poly(&[(10.0, 5.0), (10.0, 10.0), (13.5, 12.0)], false);
        }
        VectorIcon::Photo => {
            rrect(2.5, 4.0, 15.0, 12.0, 2.0);
            poly(&[(2.5, 14.0), (7.5, 9.0), (11.0, 12.5), (13.0, 10.5), (17.5, 15.0)], false);
            dot(13.5, 7.5, 1.3);
        }
        VectorIcon::Grid => {
            rrect(3.0, 3.0, 5.5, 5.5, 1.4);
            rrect(11.5, 3.0, 5.5, 5.5, 1.4);
            rrect(3.0, 11.5, 5.5, 5.5, 1.4);
            rrect(11.5, 11.5, 5.5, 5.5, 1.4);
        }
        VectorIcon::List => {
            for i in 0..3 {
                let ly = 5.0 + (i as f64) * 5.0;
                dot(4.0, ly, 1.1);
                line(7.5, ly, 17.0, ly);
            }
        }
        VectorIcon::Film => {
            rrect(3.0, 2.5, 14.0, 15.0, 2.0);
            line(6.5, 2.5, 6.5, 17.5);
            line(13.5, 2.5, 13.5, 17.5);
            line(3.0, 10.0, 6.5, 10.0);
            line(13.5, 10.0, 17.0, 10.0);
            line(3.0, 6.2, 6.5, 6.2);
            line(3.0, 13.8, 6.5, 13.8);
            line(13.5, 6.2, 17.0, 6.2);
            line(13.5, 13.8, 17.0, 13.8);
        }
        VectorIcon::ArrowDownCircle => {
            circle(10.0, 10.0, 7.8);
            line(10.0, 5.6, 10.0, 14.0);
            poly(&[(6.6, 10.8), (10.0, 14.2), (13.4, 10.8)], false);
        }
        VectorIcon::MusicNote => {
            line(7.6, 14.5, 7.6, 4.8);
            line(15.4, 12.8, 15.4, 3.2);
            cr.set_line_width(stroke_w * 1.6);
            line(7.6, 4.6, 15.4, 3.0);
            cr.set_line_width(stroke_w);
            dot(5.7, 14.8, 2.25);
            dot(13.5, 13.1, 2.25);
        }
        VectorIcon::HardDrive => {
            rrect(2.5, 5.5, 15.0, 9.0, 2.2);
            line(2.5, 10.8, 17.5, 10.8);
            dot(14.6, 12.7, 0.9);
        }
        VectorIcon::UsbDrive => {
            rrect(4.0, 7.0, 12.0, 9.5, 2.0);
            poly(&[(6.8, 7.0), (6.8, 3.2), (13.2, 3.2), (13.2, 7.0)], false);
            dot(8.5, 5.2, 0.7);
            dot(11.5, 5.2, 0.7);
        }
        VectorIcon::Eject => {
            poly(&[(10.0, 4.0), (16.0, 11.0), (4.0, 11.0)], true);
            line(4.0, 15.0, 16.0, 15.0);
        }
        VectorIcon::Columns => {
            rrect(2.5, 4.0, 15.0, 12.0, 2.0);
            line(7.5, 4.0, 7.5, 16.0);
            line(12.5, 4.0, 12.5, 16.0);
        }
        VectorIcon::Tag => {
            poly(&[(3.0, 4.5), (3.0, 10.0), (10.5, 17.5), (17.5, 10.5), (10.0, 3.0), (4.5, 3.0)], true);
            dot(6.8, 6.8, 1.2);
        }
        VectorIcon::FolderPlus => {
            poly(
                &[
                    (2.5, 15.5),
                    (2.5, 5.0),
                    (7.5, 5.0),
                    (9.0, 6.8),
                    (17.5, 6.8),
                    (17.5, 15.5),
                ],
                true,
            );
            line(10.0, 9.5, 10.0, 13.5);
            line(8.0, 11.5, 12.0, 11.5);
        }
        VectorIcon::ArrowUpRight => {
            line(6.2, 13.8, 13.8, 6.2);
            poly(&[(8.0, 6.2), (13.8, 6.2), (13.8, 12.0)], false);
            let _ = arc;
        }
        VectorIcon::Terminal => {
            rrect(2.5, 3.5, 15.0, 13.0, 2.2);
            poly(&[(5.5, 8.0), (8.0, 10.0), (5.5, 12.0)], false);
            line(9.5, 12.5, 13.5, 12.5);
        }
        VectorIcon::Pencil => {
            poly(&[(13.5, 3.0), (17.0, 6.5), (7.0, 16.5), (3.0, 17.0), (3.5, 13.0)], true);
            line(11.5, 5.0, 15.0, 8.5);
        }
    }
    cr.restore().ok();
}

pub fn render_vector_icon_texture(icon: VectorIcon, color: RgbaColor, size_px: u32, scale: i32) -> gdk::Texture {
    let sz = size_px.max(8);
    let sc = scale.max(1);
    let key = (icon, color.to_u32(), sz, sc);
    if let Some(hit) = VECTOR_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }

    let Some((surface, cr)) = create_cairo_surface(sz as i32, sz as i32, sc) else {
        return gdk::MemoryTexture::new(1, 1, gdk::MemoryFormat::B8g8r8a8Premultiplied, &glib::Bytes::from_static(&[0, 0, 0, 0]), 4).upcast();
    };
    draw_vector_icon(&cr, icon, 0.0, 0.0, sz as f64, color, 1.0);
    drop(cr);
    let tex = surface_to_texture(surface, sc);
    VECTOR_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(key, tex.clone());
    });
    tex
}

pub fn folder_glyph_for_path(path: &Path) -> VectorIcon {
    let ud = user_dirs();
    let media = finder_model::media_user_dirs();
    if path == ud.home {
        VectorIcon::House
    } else if path == ud.downloads {
        VectorIcon::ArrowDownCircle
    } else if path == ud.documents {
        VectorIcon::Document
    } else if path == ud.desktop {
        VectorIcon::Display
    } else if media.pictures.as_deref() == Some(path) {
        VectorIcon::Photo
    } else if media.music.as_deref() == Some(path) {
        VectorIcon::MusicNote
    } else if media.videos.as_deref() == Some(path) {
        VectorIcon::Film
    } else {
        VectorIcon::None
    }
}

pub fn place_vector_icon_for_path(path: &Path) -> VectorIcon {
    let p_str = path.to_string_lossy();
    if p_str == "recents:" {
        return VectorIcon::Clock;
    }
    if p_str == "/" {
        return VectorIcon::HardDrive;
    }
    if path == user_trash_files_dir() {
        return VectorIcon::Trash;
    }
    let glyph = folder_glyph_for_path(path);
    if glyph != VectorIcon::None {
        glyph
    } else {
        VectorIcon::Folder
    }
}

fn category_for_entry(entry: &FileEntry, doc_accent: RgbaColor) -> (FileCategoryArt, RgbaColor, VectorIcon) {
    let ext = entry
        .extension()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = entry.mime_type.as_str();

    if mime.starts_with("image/") || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif" | "heic" | "tiff" | "tif") {
        return (FileCategoryArt::Image, RgbaColor::hex(0x00C3D0), VectorIcon::Photo);
    }
    if mime.starts_with("video/") || matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" | "flv" | "wmv") {
        return (FileCategoryArt::Video, RgbaColor::hex(0x6155F5), VectorIcon::Film);
    }
    if mime.starts_with("audio/") || matches!(ext.as_str(), "mp3" | "flac" | "wav" | "ogg" | "opus" | "m4a" | "aac") {
        return (FileCategoryArt::Audio, RgbaColor::hex(0xFF2D55), VectorIcon::MusicNote);
    }
    if mime == "application/pdf" || ext == "pdf" {
        return (FileCategoryArt::Pdf, RgbaColor::hex(0xFF383C), VectorIcon::Document);
    }
    if matches!(ext.as_str(), "zip" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" | "tbz2" | "txz" | "7z" | "rar") {
        return (FileCategoryArt::Archive, RgbaColor::hex(0xAC7F5E), VectorIcon::None);
    }
    if matches!(ext.as_str(), "iso" | "img" | "dmg") {
        return (FileCategoryArt::DiskImage, RgbaColor::hex(0x8E8E93), VectorIcon::HardDrive);
    }
    if matches!(ext.as_str(), "ttf" | "otf" | "woff" | "woff2") {
        return (FileCategoryArt::Font, RgbaColor::hex(0xCB30E0), VectorIcon::None);
    }
    if matches!(ext.as_str(), "csv" | "ods" | "xls" | "xlsx") {
        return (FileCategoryArt::Spreadsheet, RgbaColor::hex(0x34C759), VectorIcon::Grid);
    }
    if matches!(ext.as_str(), "odp" | "ppt" | "pptx" | "key") {
        return (FileCategoryArt::Presentation, RgbaColor::hex(0xFF8D28), VectorIcon::Display);
    }
    if matches!(ext.as_str(), "doc" | "docx" | "odt" | "rtf") {
        return (FileCategoryArt::Document, doc_accent, VectorIcon::Pencil);
    }
    if matches!(ext.as_str(), "html" | "htm" | "url" | "webloc") {
        return (FileCategoryArt::Web, doc_accent, VectorIcon::Globe);
    }
    if matches!(ext.as_str(), "rs" | "nix" | "py" | "c" | "cpp" | "h" | "hpp" | "js" | "ts" | "tsx" | "jsx" | "go" | "java" | "sh" | "bash" | "fish" | "zsh" | "toml" | "json" | "yaml" | "yml" | "css" | "xml" | "sql" | "code-workspace") {
        return (FileCategoryArt::Code, doc_accent, VectorIcon::Terminal);
    }
    if mime.starts_with("text/") || matches!(ext.as_str(), "txt" | "md" | "log" | "conf" | "ini" | "lock" | "cfg") {
        return (FileCategoryArt::Text, RgbaColor::hex(0x8E8E93), VectorIcon::None);
    }
    (FileCategoryArt::Generic, RgbaColor::hex(0x8E8E93), VectorIcon::None)
}

fn draw_alias_badge(cr: &cairo::Context, size: f64) {
    let badge_s = (size * 0.22).clamp(7.0, 22.0);
    let bx = size * 0.10;
    let by = size - badge_s - size * 0.06;
    let r = badge_s * 0.22;
    draw_soft_shadow(cr, bx, by, badge_s, badge_s, r, 0.25, 0.6, 1.5);
    fill_rounded_rect(cr, bx, by, badge_s, badge_s, r, RgbaColor::hex(0xFFFFFF));
    stroke_rounded_rect(cr, bx, by, badge_s, badge_s, r, RgbaColor::rgba(0, 0, 0, 42), 0.6);
    draw_vector_icon(
        cr,
        VectorIcon::ArrowUpRight,
        bx + badge_s * 0.08,
        by + badge_s * 0.08,
        badge_s * 0.84,
        RgbaColor::rgba(0, 0, 0, 215),
        1.25,
    );
}

fn draw_folder_onto(
    cr: &cairo::Context,
    size: f64,
    glyph: VectorIcon,
    accent: RgbaColor,
    tag_color: Option<RgbaColor>,
    is_symlink: bool,
    dimmed: bool,
) {
    let (back, front_top, front_bottom, glyph_c) = folder_palette(accent, tag_color);

    let radius = (size * 0.055).max(1.5);
    if dimmed {
        cr.push_group();
    }

    // Back tab + diagonal connector + back body
    let tx = size * 0.06;
    let ty = size * 0.16;
    let tw = size * 0.38;
    let th = size * 0.14;
    let bx = size * 0.06;
    let by = size * 0.22;
    let bw = size * 0.88;
    let bh = size * 0.62;

    rounded_rect_path_radii(cr, tx, ty, tw, th, radius, 0.0, 0.0, radius);
    back.set_source(cr);
    let _ = cr.fill();

    cr.move_to(tx + tw - 0.5, ty);
    cr.line_to(tx + tw + size * 0.075, by + size * 0.01);
    cr.line_to(tx + tw - 0.5, by + size * 0.01);
    cr.close_path();
    back.set_source(cr);
    let _ = cr.fill();

    fill_rounded_rect(cr, bx, by, bw, bh, radius, back);

    // Front panel
    let fx = size * 0.06;
    let fy = size * 0.30;
    let fw = size * 0.88;
    let fh = size * 0.54;
    if size >= 24.0 {
        draw_soft_shadow(cr, fx, fy, fw, fh, radius, 0.18, -size * 0.01, size * 0.03);
    }
    fill_vertical_gradient(cr, fx, fy, fw, fh, radius, front_top, front_bottom);

    if size >= 20.0 {
        let px = (size * 0.012).max(0.5);
        fill_rounded_rect(
            cr,
            fx + radius * 0.5,
            fy,
            fw - radius,
            px,
            px * 0.5,
            RgbaColor::rgba(255, 255, 255, 115),
        );
    }

    if glyph != VectorIcon::None && size >= 30.0 {
        let g = fh * 0.52;
        let gx = fx + (fw - g) * 0.5;
        let gy = fy + (fh - g) * 0.5 + size * 0.01;
        draw_vector_icon(cr, glyph, gx, gy, g, glyph_c, 1.15);
    }

    if is_symlink && size >= 14.0 {
        draw_alias_badge(cr, size);
    }

    if dimmed {
        let _ = cr.pop_group_to_source();
        let _ = cr.paint_with_alpha(0.45);
    }
}

fn page_shape(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, fold: f64, r: f64, color: RgbaColor) {
    color.set_source(cr);
    cr.new_sub_path();
    cr.move_to(x + r, y);
    cr.line_to(x + w - fold, y);
    cr.line_to(x + w, y + fold);
    cr.line_to(x + w, y + h - r);
    if r > 0.0 {
        cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    }
    cr.line_to(x + r, y + h);
    if r > 0.0 {
        cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    }
    cr.line_to(x, y + r);
    if r > 0.0 {
        cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    }
    cr.close_path();
    let _ = cr.fill();
}

fn draw_document_onto(
    cr: &cairo::Context,
    size: f64,
    art: FileCategoryArt,
    art_color: RgbaColor,
    art_glyph: VectorIcon,
    ext: &str,
    exec_card: bool,
    tag_color: Option<RgbaColor>,
    is_symlink: bool,
    dimmed: bool,
    dark: bool,
    scale: i32,
) {
    if dimmed {
        cr.push_group();
    }

    if exec_card {
        let box_x = size * 0.10;
        let box_y = size * 0.17;
        let box_w = size * 0.80;
        let box_h = size * 0.67;
        let radius = box_w * 0.12;
        draw_soft_shadow(cr, box_x, box_y, box_w, box_h, radius, 0.25, size * 0.015, size * 0.04);
        fill_vertical_gradient(
            cr,
            box_x,
            box_y,
            box_w,
            box_h,
            radius,
            RgbaColor::hex(0x3A3A3C),
            RgbaColor::hex(0x1C1C1E),
        );
        stroke_rounded_rect(cr, box_x, box_y, box_w, box_h, radius, RgbaColor::rgba(255, 255, 255, 32), 0.6);
        if size >= 22.0 {
            cr.save().ok();
            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size(box_w * 0.22);
            RgbaColor::hex(0x32D74B).set_source(cr);
            cr.move_to(box_x + box_w * 0.14, box_y + box_h * 0.36);
            let _ = cr.show_text("exec");
            cr.restore().ok();
        }
    } else {
        let h = size * 0.92;
        let w = h * 0.77;
        let px = (size - w) * 0.5;
        let py = (size - h) * 0.5;
        let fold = w * 0.26;
        let radius = (w * 0.06).max(1.0);
        let one_px = 1.0 / (scale.max(1) as f64);

        if size >= 24.0 {
            draw_soft_shadow(cr, px + w * 0.04, py, w * 0.92, h, radius, 0.22, size * 0.012, size * 0.03);
        }
        let outline_col = RgbaColor::rgba(0, 0, 0, if dark { 90 } else { 42 });
        page_shape(cr, px - one_px, py - one_px, w + one_px * 2.0, h + one_px * 2.0, fold + one_px, radius + one_px, outline_col);
        page_shape(cr, px, py, w, h, fold, radius, RgbaColor::hex(0xFFFFFF));

        // Folded corner flap
        cr.move_to(px + w - fold, py);
        cr.line_to(px + w - fold, py + fold);
        cr.line_to(px + w, py + fold);
        cr.close_path();
        RgbaColor::hex(0xD9D9DE).set_source(cr);
        let _ = cr.fill();

        let cx = px + w * 0.13;
        let cy = py + fold + h * 0.04;
        let cw = w - w * 0.26;
        let ch = h - (fold + h * 0.14);

        if art == FileCategoryArt::Text && size >= 26.0 {
            let line_h = (h * 0.045).max(1.4);
            let gap = line_h * 0.8;
            let mut ty = py + h * 0.12;
            let widths = [0.68, 0.92, 0.85, 0.56, 0.95, 0.72, 0.45];
            for (idx, frac) in widths.iter().enumerate() {
                let avail = if ty < py + fold + gap { cw - fold * 0.9 } else { cw };
                if ty + line_h > py + h - h * 0.22 {
                    break;
                }
                let lw = (cw * frac).min(avail);
                if lw > 0.5 {
                    fill_rounded_rect(
                        cr,
                        cx,
                        ty,
                        lw,
                        line_h,
                        line_h * 0.5,
                        RgbaColor::rgba(0, 0, 0, if idx % 3 == 0 { 42 } else { 32 }),
                    );
                }
                ty += line_h + gap;
            }
        } else if art == FileCategoryArt::Archive && size >= 20.0 {
            let zx = px + w * 0.5;
            let step = (h * 0.055).max(1.8);
            let mut zy = py + step * 0.5;
            let mut left = true;
            while zy < py + h * 0.55 {
                let rx = if left { zx - step * 0.9 } else { zx };
                RgbaColor::hex(0x8E8E93).set_source(cr);
                cr.rectangle(rx, zy, step * 0.9, step * 0.5);
                let _ = cr.fill();
                left = !left;
                zy += step;
            }
            fill_rounded_rect(
                cr,
                zx - step * 0.7,
                py + h * 0.55,
                step * 1.4,
                step * 2.2,
                step * 0.3,
                RgbaColor::hex(0x8E8E93),
            );
        } else if art == FileCategoryArt::Font && size >= 20.0 {
            cr.save().ok();
            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
            cr.set_font_size(h * 0.30);
            art_color.set_source(cr);
            if let Ok(extents) = cr.text_extents("Aa") {
                cr.move_to(cx + (cw - extents.width()) * 0.5 - extents.x_bearing(), cy + ch * 0.48);
                let _ = cr.show_text("Aa");
            }
            cr.restore().ok();
        } else if art_glyph != VectorIcon::None && size >= 15.0 {
            let g = cw.min(ch) * 0.72;
            let gx = cx + (cw - g) * 0.5;
            let gy = cy + ch * 0.36 - g * 0.5;
            draw_vector_icon(cr, art_glyph, gx, gy, g, art_color, 1.15);
        }

        if !ext.is_empty() && size >= 40.0 {
            let label: String = ext.chars().take(5).collect::<String>().to_ascii_uppercase();
            cr.save().ok();
            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size((h * 0.125).max(7.0));
            art_color.mix(RgbaColor::hex(0x000000), 0.12).set_source(cr);
            if let Ok(extents) = cr.text_extents(&label) {
                let tx = px + (w - extents.width()) * 0.5 - extents.x_bearing();
                let ty = py + h - h * 0.10;
                cr.move_to(tx, ty);
                let _ = cr.show_text(&label);
            }
            cr.restore().ok();
        }
    }

    if let Some(tag) = tag_color {
        if size >= 16.0 {
            let dot_r = (size * 0.075).max(2.5);
            let dcx = size - dot_r - size * 0.04;
            let dcy = dot_r + size * 0.04;
            tag.set_source(cr);
            cr.new_sub_path();
            cr.arc(dcx, dcy, dot_r, 0.0, 2.0 * PI);
            let _ = cr.fill();
            RgbaColor::rgba(255, 255, 255, 220).set_source(cr);
            cr.set_line_width(1.0);
            cr.new_sub_path();
            cr.arc(dcx, dcy, dot_r, 0.0, 2.0 * PI);
            let _ = cr.stroke();
        }
    }

    if is_symlink && size >= 14.0 {
        draw_alias_badge(cr, size);
    }

    if dimmed {
        let _ = cr.pop_group_to_source();
        let _ = cr.paint_with_alpha(0.45);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_folder_icon_with_accent(
    path: &Path,
    tag_hex: Option<&str>,
    is_symlink: bool,
    dimmed: bool,
    size_px: u32,
    dark: bool,
    scale: i32,
    accent: RgbaColor,
) -> gdk::Texture {
    let sz = size_px.max(12);
    let sc = scale.max(1);
    let glyph = folder_glyph_for_path(path);
    let key = CachedFileKey {
        is_dir: true,
        folder_glyph: glyph,
        art: FileCategoryArt::Generic,
        ext: String::new(),
        exec_card: false,
        tag_hex: tag_hex.map(ToOwned::to_owned),
        is_symlink,
        dimmed,
        size_px: sz,
        dark,
        scale: sc,
        accent_rgba: accent.to_u32(),
    };
    if let Some(hit) = FILE_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }

    let Some((surface, cr)) = create_cairo_surface(sz as i32, sz as i32, sc) else {
        return render_vector_icon_texture(VectorIcon::Folder, accent, sz, sc);
    };
    let tag_color = tag_hex.and_then(RgbaColor::from_hex_str);
    draw_folder_onto(&cr, sz as f64, glyph, accent, tag_color, is_symlink, dimmed);
    drop(cr);
    let tex = surface_to_texture(surface, sc);
    FILE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(key, tex.clone());
    });
    tex
}

pub fn render_folder_icon(
    path: &Path,
    tag_hex: Option<&str>,
    is_symlink: bool,
    dimmed: bool,
    size_px: u32,
    dark: bool,
    scale: i32,
) -> gdk::Texture {
    render_folder_icon_with_accent(
        path,
        tag_hex,
        is_symlink,
        dimmed,
        size_px,
        dark,
        scale,
        accent_color(dark),
    )
}

pub fn render_thumbnail_texture(
    png_bytes: &[u8],
    tag_hex: Option<&str>,
    is_symlink: bool,
    dimmed: bool,
    size_px: u32,
    dark: bool,
    scale: i32,
) -> Option<gdk::Texture> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    loader.write(png_bytes).ok()?;
    loader.close().ok()?;
    let pixbuf = loader.pixbuf()?;
    let iw = pixbuf.width().max(1) as f64;
    let ih = pixbuf.height().max(1) as f64;

    let sz = size_px.max(16);
    let sc = scale.max(1);
    let s = sz as f64;
    let box_s = s * 0.92;
    let k = (box_s / iw).min(box_s / ih);
    let pw = iw * k;
    let ph = ih * k;
    let px = (s - pw) * 0.5;
    let py = (s - ph) * 0.5;

    let (surface, cr) = create_cairo_surface(sz as i32, sz as i32, sc)?;
    if dimmed {
        cr.push_group();
    }

    let border = if sz >= 48 { (s * 0.025).max(1.5) } else { 0.0 };
    let fx = px - border;
    let fy = py - border;
    let fw = pw + border * 2.0;
    let fh = ph + border * 2.0;
    draw_soft_shadow(&cr, fx, fy, fw, fh, 1.5, if dark { 0.38 } else { 0.24 }, s * 0.012, (s * 0.035).max(1.5));
    if border > 0.0 {
        fill_rounded_rect(&cr, fx, fy, fw, fh, 1.0, RgbaColor::hex(0xFFFFFF));
    }

    cr.save().ok();
    cr.translate(px, py);
    cr.scale(pw / iw, ph / ih);
    gdk::prelude::GdkCairoContextExt::set_source_pixbuf(&cr, &pixbuf, 0.0, 0.0);
    cr.rectangle(0.0, 0.0, iw, ih);
    let _ = cr.fill();
    cr.restore().ok();

    if border <= 0.0 {
        stroke_rounded_rect(&cr, px, py, pw, ph, 0.0, RgbaColor::rgba(0, 0, 0, 32), 0.5);
    }

    if let Some(tag) = tag_hex.and_then(RgbaColor::from_hex_str) {
        if sz >= 16 {
            let dot_r = (s * 0.075).max(2.5);
            let dcx = s - dot_r - s * 0.04;
            let dcy = dot_r + s * 0.04;
            tag.set_source(&cr);
            cr.new_sub_path();
            cr.arc(dcx, dcy, dot_r, 0.0, 2.0 * PI);
            let _ = cr.fill();
            RgbaColor::rgba(255, 255, 255, 220).set_source(&cr);
            cr.set_line_width(1.0);
            cr.new_sub_path();
            cr.arc(dcx, dcy, dot_r, 0.0, 2.0 * PI);
            let _ = cr.stroke();
        }
    }

    if is_symlink && sz >= 14 {
        draw_alias_badge(&cr, s);
    }

    if dimmed {
        let _ = cr.pop_group_to_source();
        let _ = cr.paint_with_alpha(0.45);
    }

    drop(cr);
    Some(surface_to_texture(surface, sc))
}

#[allow(clippy::too_many_arguments)]
fn render_file_icon_with_accent(
    entry: &FileEntry,
    thumb_png: Option<&[u8]>,
    tag_hex: Option<&str>,
    dimmed: bool,
    size_px: u32,
    dark: bool,
    scale: i32,
    accent: RgbaColor,
) -> gdk::Texture {
    let eff_dimmed = dimmed || entry.is_hidden;
    if entry.is_dir {
        return render_folder_icon_with_accent(
            &entry.path,
            tag_hex,
            entry.is_symlink,
            eff_dimmed,
            size_px,
            dark,
            scale,
            accent,
        );
    }

    if let Some(png) = thumb_png {
        if let Some(tex) = render_thumbnail_texture(png, tag_hex, entry.is_symlink, eff_dimmed, size_px, dark, scale) {
            return tex;
        }
    }

    let sz = size_px.max(12);
    let sc = scale.max(1);
    let ext = entry.extension().unwrap_or("").to_ascii_lowercase();
    let exec_card = entry.is_executable && ext.is_empty() && entry.kind == FileKind::Regular;
    let doc_accent = document_accent_color(accent);
    let (art, art_color, art_glyph) = category_for_entry(entry, doc_accent);
    let accent_rgba = if matches!(art, FileCategoryArt::Document | FileCategoryArt::Web | FileCategoryArt::Code) {
        doc_accent.to_u32()
    } else {
        0
    };

    let key = CachedFileKey {
        is_dir: false,
        folder_glyph: VectorIcon::None,
        art,
        ext: if sz >= 40 { ext.clone() } else { String::new() },
        exec_card,
        tag_hex: tag_hex.map(ToOwned::to_owned),
        is_symlink: entry.is_symlink,
        dimmed: eff_dimmed,
        size_px: sz,
        dark,
        scale: sc,
        accent_rgba,
    };
    if let Some(hit) = FILE_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }

    let Some((surface, cr)) = create_cairo_surface(sz as i32, sz as i32, sc) else {
        return render_vector_icon_texture(VectorIcon::Document, RgbaColor::hex(0x8E8E93), sz, sc);
    };
    let tag_color = tag_hex.and_then(RgbaColor::from_hex_str);
    draw_document_onto(
        &cr,
        sz as f64,
        art,
        art_color,
        art_glyph,
        &ext,
        exec_card,
        tag_color,
        entry.is_symlink,
        eff_dimmed,
        dark,
        sc,
    );
    drop(cr);
    let tex = surface_to_texture(surface, sc);
    FILE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(key, tex.clone());
    });
    tex
}

pub fn render_file_icon(
    entry: &FileEntry,
    thumb_png: Option<&[u8]>,
    tag_hex: Option<&str>,
    dimmed: bool,
    size_px: u32,
    dark: bool,
    scale: i32,
) -> gdk::Texture {
    render_file_icon_with_accent(
        entry,
        thumb_png,
        tag_hex,
        dimmed,
        size_px,
        dark,
        scale,
        accent_color(dark),
    )
}

pub fn build_traffic_lights(window: &gtk::Window) -> gtk::Widget {
    let area = gtk::DrawingArea::new();
    area.set_content_width(72);
    area.set_content_height(24);
    area.set_valign(gtk::Align::Center);
    area.set_halign(gtk::Align::Start);
    area.add_css_class("finder-traffic-lights");

    let hovered = Rc::new(Cell::new(false));
    let pressed = Rc::new(Cell::new(-1i32));

    let light_center_x = |i: i32| -> f64 { 10.0 + (i as f64) * 24.0 };
    let light_radius = 6.5;
    let light_center_y = 12.0;

    let hit_index = move |x: f64, y: f64| -> i32 {
        for i in 0..3 {
            let dx = x - light_center_x(i);
            let dy = y - light_center_y;
            if dx * dx + dy * dy <= (light_radius + 3.0) * (light_radius + 3.0) {
                return i;
            }
        }
        -1
    };

    {
        let area_weak = area.downgrade();
        let win_weak = window.downgrade();
        let hov = Rc::clone(&hovered);
        area.set_draw_func(move |_da, cr, _w, _h| {
            let active = win_weak
                .upgrade()
                .map(|w| w.is_active())
                .unwrap_or(true);
            let dark = crate::glass::read_theme_state().dark;
            let show_glyphs = hov.get();
            let colors = if active {
                [
                    RgbaColor::hex(0xFF5F57),
                    RgbaColor::hex(0xFEBC2E),
                    RgbaColor::hex(0x28C840),
                ]
            } else if dark {
                [RgbaColor::hex(0x525256); 3]
            } else {
                [RgbaColor::hex(0xCECED2); 3]
            };
            let glyph_colors = [
                RgbaColor::rgba(77, 0, 0, 215),
                RgbaColor::rgba(153, 87, 0, 215),
                RgbaColor::rgba(0, 101, 0, 215),
            ];
            let border = if dark {
                RgbaColor::rgba(0, 0, 0, 75)
            } else {
                RgbaColor::rgba(0, 0, 0, 38)
            };

            for i in 0..3 {
                let cx = light_center_x(i as i32);
                let cy = light_center_y;
                cr.new_sub_path();
                cr.arc(cx, cy, light_radius, 0.0, 2.0 * PI);
                colors[i].set_source(cr);
                let _ = cr.fill_preserve();
                border.set_source(cr);
                cr.set_line_width(0.75);
                let _ = cr.stroke();

                if show_glyphs {
                    glyph_colors[i].set_source(cr);
                    cr.set_line_width(1.15);
                    cr.set_line_cap(cairo::LineCap::Round);
                    let k = light_radius * 0.42;
                    match i {
                        0 => {
                            cr.move_to(cx - k, cy - k);
                            cr.line_to(cx + k, cy + k);
                            cr.move_to(cx - k, cy + k);
                            cr.line_to(cx + k, cy - k);
                            let _ = cr.stroke();
                        }
                        1 => {
                            cr.move_to(cx - k * 1.25, cy);
                            cr.line_to(cx + k * 1.25, cy);
                            let _ = cr.stroke();
                        }
                        _ => {
                            cr.move_to(cx - k * 1.15, cy);
                            cr.line_to(cx + k * 1.15, cy);
                            cr.move_to(cx, cy - k * 1.15);
                            cr.line_to(cx, cy + k * 1.15);
                            let _ = cr.stroke();
                        }
                    }
                }
            }
            let _ = &area_weak;
        });
    }

    {
        let area_weak = area.downgrade();
        window.connect_is_active_notify(move |_| {
            if let Some(a) = area_weak.upgrade() {
                a.queue_draw();
            }
        });
    }

    {
        let motion = gtk::EventControllerMotion::new();
        let hov = Rc::clone(&hovered);
        let area_weak = area.downgrade();
        motion.connect_enter(move |_, _, _| {
            hov.set(true);
            if let Some(a) = area_weak.upgrade() {
                a.queue_draw();
            }
        });
        let hov_leave = Rc::clone(&hovered);
        let area_weak_leave = area.downgrade();
        motion.connect_leave(move |_| {
            hov_leave.set(false);
            if let Some(a) = area_weak_leave.upgrade() {
                a.queue_draw();
            }
        });
        area.add_controller(motion);
    }

    {
        let click = gtk::GestureClick::new();
        click.set_button(1);
        let prs = Rc::clone(&pressed);
        click.connect_pressed(move |_, _, x, y| {
            prs.set(hit_index(x, y));
        });
        let prs_rel = Rc::clone(&pressed);
        let win_weak = window.downgrade();
        click.connect_released(move |g, _, x, y| {
            let idx = hit_index(x, y);
            let started = prs_rel.replace(-1);
            if idx < 0 || idx != started {
                return;
            }
            g.set_state(gtk::EventSequenceState::Claimed);
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            match idx {
                0 => win.close(),
                1 => win.minimize(),
                _ => {
                    if win.is_maximized() {
                        win.unmaximize();
                    } else {
                        win.maximize();
                    }
                }
            }
        });
        area.add_controller(click);
    }

    area.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_entry(name: &str, is_dir: bool, is_symlink: bool, is_executable: bool, mime: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(format!("/tmp/{name}")),
            kind: if is_dir { FileKind::Directory } else { FileKind::Regular },
            is_dir,
            is_symlink,
            is_hidden: name.starts_with('.'),
            is_executable,
            is_writable: true,
            size: 1024,
            modified_secs: 0,
            created_secs: 0,
            accessed_secs: 0,
            mime_type: mime.to_string(),
            kind_label: "Document".to_string(),
            icon_name: "text-x-generic".to_string(),
            tags: Vec::new(),
            children_count: None,
            symlink_target: None,
        }
    }

    fn download_rgba(tex: &gdk::Texture) -> (Vec<u8>, usize) {
        let mut dl = gdk::TextureDownloader::new(tex);
        dl.set_format(gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = dl.download_bytes();
        (bytes.to_vec(), stride)
    }

    #[test]
    fn folder_icon_renders_blue_bgra_pixels_not_swapped() {
        let tex = render_folder_icon_with_accent(
            Path::new("/tmp/some-folder"),
            None,
            false,
            false,
            64,
            true,
            1,
            RgbaColor::hex(0x0091FF),
        );
        assert_eq!(tex.width(), 64);
        assert_eq!(tex.height(), 64);
        let (bytes, stride) = download_rgba(&tex);
        // Sample center of folder front panel (approx row 38, col 32)
        let off = 38 * stride + 32 * 4;
        let r = bytes[off];
        let g = bytes[off + 1];
        let b = bytes[off + 2];
        let a = bytes[off + 3];
        assert_eq!(a, 255);
        assert!(b > r && b > 180, "expected blue folder center pixel, got rgba({r},{g},{b},{a})");
    }

    #[test]
    fn folder_icon_follows_accent_color_and_cache_key() {
        let red_tex = render_folder_icon_with_accent(
            Path::new("/tmp/some-folder"),
            None,
            false,
            false,
            64,
            true,
            1,
            RgbaColor::hex(0xE62D42),
        );
        let (red_bytes, red_stride) = download_rgba(&red_tex);
        let off = 38 * red_stride + 32 * 4;
        let (rr, rg, rb, ra) = (red_bytes[off], red_bytes[off + 1], red_bytes[off + 2], red_bytes[off + 3]);
        assert_eq!(ra, 255);
        assert!(rr > rb && rr > 180, "expected red folder center pixel, got rgba({rr},{rg},{rb},{ra})");

        let green_tex = render_folder_icon_with_accent(
            Path::new("/tmp/some-folder"),
            None,
            false,
            false,
            64,
            true,
            1,
            RgbaColor::hex(0x3A944A),
        );
        let (green_bytes, green_stride) = download_rgba(&green_tex);
        let off_g = 38 * green_stride + 32 * 4;
        let (gr, gg, gb, ga) = (
            green_bytes[off_g],
            green_bytes[off_g + 1],
            green_bytes[off_g + 2],
            green_bytes[off_g + 3],
        );
        assert_eq!(ga, 255);
        assert!(gg > gr && gg > gb, "expected green folder center pixel, got rgba({gr},{gg},{gb},{ga})");
    }

    #[test]
    fn document_accent_categories_follow_accent_and_preserve_contrast() {
        let pastel = RgbaColor::hex(0xFFB3AE);
        let readable = document_accent_color(pastel);
        assert!(white_contrast_ratio(readable) >= 3.5);
        assert!(readable.r > readable.g && readable.r > readable.b);

        let code = sample_entry("main.rs", false, false, false, "text/rust");
        let code_red = render_file_icon_with_accent(&code, None, None, false, 64, true, 1, RgbaColor::hex(0xE62D42));
        let code_green = render_file_icon_with_accent(&code, None, None, false, 64, true, 1, RgbaColor::hex(0x3A944A));
        assert_ne!(download_rgba(&code_red).0, download_rgba(&code_green).0);

        let pdf = sample_entry("spec.pdf", false, false, false, "application/pdf");
        let pdf_red = render_file_icon_with_accent(&pdf, None, None, false, 64, true, 1, RgbaColor::hex(0xE62D42));
        let pdf_green = render_file_icon_with_accent(&pdf, None, None, false, 64, true, 1, RgbaColor::hex(0x3A944A));
        assert_eq!(download_rgba(&pdf_red).0, download_rgba(&pdf_green).0);
    }

    #[test]
    fn file_document_executable_and_vector_icons_render_nonempty() {
        let md = sample_entry("README.md", false, true, false, "text/markdown");
        let tex_md = render_file_icon(&md, None, Some("#FF3B30"), false, 64, true, 1);
        assert_eq!(tex_md.width(), 64);

        let exe = sample_entry("my-tool", false, false, true, "application/x-executable");
        let tex_exe = render_file_icon(&exe, None, None, false, 64, false, 1);
        assert_eq!(tex_exe.width(), 64);

        let vec_tex = render_vector_icon_texture(VectorIcon::House, accent_color(true), 16, 2);
        assert_eq!(vec_tex.width(), 32);
        assert_eq!(vec_tex.height(), 32);
    }
}
