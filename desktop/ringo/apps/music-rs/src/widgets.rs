//! ミュージックのデザインの部品 (見た目は assets/style/base.css)。
//!
//! カスタム描画ウィジェット:
//! - Artwork: 角丸・影・枠線 (--m-art-edge)・非同期読み込み
//! - PlayingIndicator: 再生中の行の上下する赤い棒
//! - SidebarGlyph: サイドバー表示トグルのアイコン
//! - ProgressLine: 再生バーの細い再生位置の線 (ホバーで太くなり、ドラッグでシーク)
//! - EqFader: イコライザの垂直フェーダー (0dB 中央基準の塗り、color は CSS --m-key に追従)

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::pango;
use gtk::subclass::prelude::*;
use sha1::{Digest, Sha1};

use crate::artwork::{ArtSubject, ArtworkLoader, Handle};
use crate::protocol::{format_time, format_total, relative_time, Track};

pub fn format_count(n: usize) -> String {
    format!("{n} 曲")
}

pub fn format_total_duration(secs: f64) -> String {
    format_total(secs)
}

const PALETTE: &[(&str, &str)] = &[
    ("#f2536b", "#b3183f"),
    ("#f5874f", "#c24a14"),
    ("#e8b53a", "#a86f06"),
    ("#4fc27a", "#1c7d45"),
    ("#2fb5ac", "#11706d"),
    ("#4a9ff0", "#1c5cb5"),
    ("#7b7ce0", "#4135a8"),
    ("#b067c9", "#6a2c91"),
    ("#ea5f9d", "#a3246b"),
    ("#8193a6", "#46566a"),
];

pub fn color_pair_for(key: &str) -> (&'static str, &'static str) {
    let mut h = Sha1::new();
    h.update(key.as_bytes());
    let digest = h.finalize();
    PALETTE[(digest[0] as usize) % PALETTE.len()]
}

pub fn parse_rgba(spec: &str) -> gdk::RGBA {
    gdk::RGBA::parse(spec).unwrap_or_else(|_| gdk::RGBA::new(0.5, 0.5, 0.5, 1.0))
}

pub fn rounded_rect(width: f32, height: f32, radius: f32) -> gsk::RoundedRect {
    let rect = graphene::Rect::new(0.0, 0.0, width, height);
    let r = radius.clamp(0.0, (width / 2.0).min(height / 2.0));
    gsk::RoundedRect::from_rect(rect, r)
}

pub fn glyph_px(size: i32) -> i32 {
    ((size as f64) * 0.47).round().max(12.0) as i32
}

pub fn is_text_input(mut widget: Option<gtk::Widget>) -> bool {
    while let Some(w) = widget {
        if w.is::<gtk::Editable>() || w.is::<gtk::Text>() || w.is::<gtk::TextView>() {
            return true;
        }
        widget = w.parent();
    }
    false
}

pub fn inside_popover(mut widget: Option<gtk::Widget>) -> bool {
    while let Some(w) = widget {
        if w.is::<gtk::Popover>() {
            return true;
        }
        widget = w.parent();
    }
    false
}

pub fn make_label(text: &str, classes: &[&str], xalign: f32, ellipsize: bool) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(xalign);
    if ellipsize {
        label.set_ellipsize(pango::EllipsizeMode::End);
        label.set_max_width_chars(1);
        label.set_width_chars(1);
    }
    for cls in classes {
        label.add_css_class(cls);
    }
    label
}

pub fn make_wrapped_label(text: &str, classes: &[&str], xalign: f32, lines: i32) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(xalign);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    if lines > 0 {
        label.set_lines(lines);
        label.set_ellipsize(pango::EllipsizeMode::End);
    }
    for cls in classes {
        label.add_css_class(cls);
    }
    label
}

// ---------------------------------------------------------------------------
// Artwork カスタムウィジェット

mod artwork_imp {
    use super::*;

    pub struct ArtworkInner {
        pub width: Cell<i32>,
        pub height: Cell<i32>,
        pub radius: Cell<f32>,
        pub shadow: Cell<bool>,
        pub outline: Cell<bool>,
        pub texture: RefCell<Option<gdk::Texture>>,
        pub handle: RefCell<Option<Handle>>,
        pub token: Cell<u64>,
    }

    impl Default for ArtworkInner {
        fn default() -> Self {
            Self {
                width: Cell::new(40),
                height: Cell::new(40),
                radius: Cell::new(4.0),
                shadow: Cell::new(false),
                outline: Cell::new(true),
                texture: RefCell::new(None),
                handle: RefCell::new(None),
                token: Cell::new(0),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ArtworkInner {
        const NAME: &'static str = "CliampMusicArtworkRs";
        type Type = super::Artwork;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for ArtworkInner {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().add_css_class("music-artwork");
        }

        fn dispose(&self) {
            if let Some(h) = self.handle.borrow_mut().take() {
                h.cancel();
            }
        }
    }

    impl WidgetImpl for ArtworkInner {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let s = if orientation == gtk::Orientation::Horizontal {
                self.width.get()
            } else {
                self.height.get()
            };
            (s, s, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let width = obj.width() as f32;
            let height = obj.height() as f32;
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let radius = self.radius.get();
            let rounded = rounded_rect(width, height, radius);
            if self.shadow.get() {
                let blur = (radius - 1.0).clamp(2.0, 14.0);
                snapshot.append_outset_shadow(
                    &rounded,
                    &parse_rgba("rgba(0,0,0,0.34)"),
                    0.0,
                    blur * 0.55,
                    0.0,
                    blur,
                );
            }
            snapshot.push_rounded_clip(&rounded);
            if let Some(ref tex) = *self.texture.borrow() {
                let tw = tex.width() as f32;
                let th = tex.height() as f32;
                if tw > 0.0 && th > 0.0 {
                    let scale = (width / tw).max(height / th);
                    let dw = tw * scale;
                    let dh = th * scale;
                    let rect = graphene::Rect::new((width - dw) / 2.0, (height - dh) / 2.0, dw, dh);
                    snapshot.append_scaled_texture(tex, gsk::ScalingFilter::Trilinear, &rect);
                }
            } else {
                snapshot.append_color(
                    &parse_rgba("rgba(118,118,128,0.24)"),
                    &graphene::Rect::new(0.0, 0.0, width, height),
                );
            }
            snapshot.pop();
            if self.outline.get() {
                let color = obj.color();
                snapshot.append_border(&rounded, &[1.0; 4], &[color; 4]);
            }
        }
    }
}

glib::wrapper! {
    pub struct Artwork(ObjectSubclass<artwork_imp::ArtworkInner>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Artwork {
    pub fn new(width: i32, height: i32, radius: f32, shadow: bool, outline: bool) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.width.set(width);
        imp.height.set(height);
        imp.radius.set(radius);
        imp.shadow.set(shadow);
        imp.outline.set(outline);
        obj
    }

    pub fn set_size(&self, width: i32, height: i32) {
        let imp = self.imp();
        imp.width.set(width);
        imp.height.set(height);
        self.queue_resize();
    }

    pub fn set_texture(&self, texture: Option<gdk::Texture>) {
        let imp = self.imp();
        if let Some(h) = imp.handle.borrow_mut().take() {
            h.cancel();
        }
        imp.token.set(imp.token.get() + 1);
        *imp.texture.borrow_mut() = texture;
        self.queue_draw();
    }

    pub fn clear(&self) {
        self.set_texture(None);
    }

    pub fn set_subject(&self, loader: &ArtworkLoader, subject: ArtSubject, placeholder_key: &str, kind: &str) {
        let imp = self.imp();
        if let Some(h) = imp.handle.borrow_mut().take() {
            h.cancel();
        }
        let next_token = imp.token.get() + 1;
        imp.token.set(next_token);

        let scale = self.scale_factor().max(1);
        let px = imp.width.get().max(imp.height.get()).max(1) * scale;
        let ph = loader.placeholder(placeholder_key, px, kind);
        *imp.texture.borrow_mut() = Some(ph);
        self.queue_draw();

        let weak = self.downgrade();
        let handle = loader.request(subject, px, move |tex| {
            let Some(art) = weak.upgrade() else { return };
            if art.imp().token.get() != next_token {
                return;
            }
            *art.imp().texture.borrow_mut() = Some(tex);
            art.queue_draw();
        });
        *imp.handle.borrow_mut() = Some(handle);
    }
}

// ---------------------------------------------------------------------------
// PlayingIndicator カスタムウィジェット

mod indicator_imp {
    use super::*;

    const WAVES: [(f64, f64, f64, f64); 4] = [
        (5.3, 0.0, 8.9, 1.3),
        (6.7, 2.1, 4.3, 0.4),
        (4.1, 4.0, 7.7, 2.6),
        (7.9, 1.2, 5.1, 3.7),
    ];
    const PAUSED: [f64; 4] = [0.42, 0.78, 0.56, 0.30];

    pub struct IndicatorInner {
        pub size: Cell<i32>,
        pub bars: Cell<usize>,
        pub playing: Cell<bool>,
        pub time: Cell<f64>,
        pub tick_id: RefCell<Option<gtk::TickCallbackId>>,
    }

    impl Default for IndicatorInner {
        fn default() -> Self {
            Self {
                size: Cell::new(14),
                bars: Cell::new(4),
                playing: Cell::new(false),
                time: Cell::new(0.0),
                tick_id: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for IndicatorInner {
        const NAME: &'static str = "CliampMusicPlayingIndicatorRs";
        type Type = super::PlayingIndicator;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for IndicatorInner {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.add_css_class("music-playing-indicator");
            obj.set_can_target(false);
            obj.connect_map(|w| w.update_ticking());
            obj.connect_unmap(|w| w.update_ticking());
        }

        fn dispose(&self) {
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
        }
    }

    impl WidgetImpl for IndicatorInner {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let s = self.size.get();
            (s, s, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let width = obj.width() as f32;
            let height = obj.height() as f32;
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let size = width.min(height);
            let x0 = (width - size) / 2.0;
            let y0 = (height - size) / 2.0;
            let bars = self.bars.get();
            let gap = (size / 9.0).max(1.0);
            let bar = (size - gap * ((bars - 1) as f32)) / (bars as f32);
            let color = obj.color();
            let active = self.playing.get() && self.tick_id.borrow().is_some();
            let t = self.time.get();
            for i in 0..bars {
                let level = if active {
                    let (f1, p1, f2, p2) = WAVES[i];
                    (0.5 + 0.32 * (t * f1 + p1).sin() + 0.18 * (t * f2 + p2).sin())
                        .clamp(0.18, 1.0) as f32
                } else {
                    PAUSED[i] as f32
                };
                let h = (size * level).max(bar);
                let rect = graphene::Rect::new(x0 + (i as f32) * (bar + gap), y0 + size - h, bar, h);
                let rr = gsk::RoundedRect::from_rect(rect, (bar / 2.0).min(1.0));
                snapshot.push_rounded_clip(&rr);
                snapshot.append_color(&color, &rect);
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct PlayingIndicator(ObjectSubclass<indicator_imp::IndicatorInner>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PlayingIndicator {
    pub fn new(size: i32, bars: usize) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().size.set(size);
        obj.imp().bars.set(bars.clamp(3, 4));
        obj
    }

    pub fn set_playing(&self, playing: bool) {
        if self.imp().playing.get() == playing {
            return;
        }
        self.imp().playing.set(playing);
        self.update_ticking();
        self.queue_draw();
    }

    fn update_ticking(&self) {
        let want = self.imp().playing.get() && self.is_mapped();
        let has = self.imp().tick_id.borrow().is_some();
        if want && !has {
            let id = self.add_tick_callback(|w, clock| {
                w.imp().time.set((clock.frame_time() as f64) / 1_000_000.0);
                w.queue_draw();
                glib::ControlFlow::Continue
            });
            *self.imp().tick_id.borrow_mut() = Some(id);
        } else if !want && has {
            if let Some(id) = self.imp().tick_id.borrow_mut().take() {
                id.remove();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SidebarGlyph カスタムウィジェット

mod sidebar_glyph_imp {
    use super::*;

    pub struct SidebarGlyphInner {
        pub size: Cell<i32>,
    }

    impl Default for SidebarGlyphInner {
        fn default() -> Self {
            Self { size: Cell::new(16) }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SidebarGlyphInner {
        const NAME: &'static str = "CliampMusicSidebarGlyphRs";
        type Type = super::SidebarGlyph;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for SidebarGlyphInner {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_can_target(false);
        }
    }

    impl WidgetImpl for SidebarGlyphInner {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let s = self.size.get();
            (s, s, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let width = obj.width() as f32;
            let height = obj.height() as f32;
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let color = obj.color();
            let sz = self.size.get() as f32;
            let w = sz * 0.94;
            let h = sz * 0.78;
            let x = (width - w) / 2.0;
            let y = (height - h) / 2.0;
            let outer = gsk::RoundedRect::from_rect(graphene::Rect::new(x, y, w, h), 3.0);
            let line = 1.6_f32;
            snapshot.append_border(&outer, &[line; 4], &[color; 4]);
            let bar = graphene::Rect::new(
                x + line + 1.2,
                y + line + 1.2,
                w * 0.28,
                h - 2.0 * (line + 1.2),
            );
            let rr = gsk::RoundedRect::from_rect(bar, 1.0);
            snapshot.push_rounded_clip(&rr);
            snapshot.append_color(&color, &bar);
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct SidebarGlyph(ObjectSubclass<sidebar_glyph_imp::SidebarGlyphInner>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl SidebarGlyph {
    pub fn new(size: i32) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().size.set(size);
        obj
    }
}

// ---------------------------------------------------------------------------
// ProgressLine カスタムウィジェット

mod progress_imp {
    use super::*;

    pub const HIT_HEIGHT: i32 = 10;
    pub const THIN: f32 = 3.0;
    pub const THICK: f32 = 5.0;
    pub const KNOB: f32 = 11.0;

    pub struct ProgressInner {
        pub position: Cell<f64>,
        pub duration: Cell<f64>,
        pub seekable: Cell<bool>,
        pub hover: Cell<bool>,
        pub dragging: Cell<bool>,
        pub drag_fraction: Cell<f64>,
        pub drag_start_x: Cell<f64>,
        pub drawn_px: Cell<i32>,
        pub thickness: Cell<f32>,
        pub on_seek: RefCell<Option<Box<dyn Fn(f64)>>>,
        pub on_preview: RefCell<Option<Box<dyn Fn(f64)>>>,
        pub on_hover: RefCell<Option<Box<dyn Fn(bool)>>>,
    }

    impl Default for ProgressInner {
        fn default() -> Self {
            Self {
                position: Cell::new(0.0),
                duration: Cell::new(0.0),
                seekable: Cell::new(false),
                hover: Cell::new(false),
                dragging: Cell::new(false),
                drag_fraction: Cell::new(0.0),
                drag_start_x: Cell::new(0.0),
                drawn_px: Cell::new(-1),
                thickness: Cell::new(THIN),
                on_seek: RefCell::new(None),
                on_preview: RefCell::new(None),
                on_hover: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ProgressInner {
        const NAME: &'static str = "CliampMusicProgressLineRs";
        type Type = super::ProgressLine;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for ProgressInner {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.add_css_class("music-progress");
            obj.set_focusable(false);

            let motion = gtk::EventControllerMotion::new();
            let weak_e = obj.downgrade();
            motion.connect_enter(move |_, _, _| {
                if let Some(w) = weak_e.upgrade() {
                    w.imp().hover.set(true);
                    let thick = if w.imp().seekable.get() { THICK } else { THIN };
                    w.imp().thickness.set(thick);
                    w.queue_draw();
                    if let Some(ref cb) = *w.imp().on_hover.borrow() {
                        cb(true);
                    }
                }
            });
            let weak_l = obj.downgrade();
            motion.connect_leave(move |_| {
                if let Some(w) = weak_l.upgrade() {
                    w.imp().hover.set(false);
                    if !w.imp().dragging.get() {
                        w.imp().thickness.set(THIN);
                    }
                    w.queue_draw();
                    if let Some(ref cb) = *w.imp().on_hover.borrow() {
                        cb(false);
                    }
                }
            });
            obj.add_controller(motion);

            let drag = gtk::GestureDrag::new();
            let weak_b = obj.downgrade();
            drag.connect_drag_begin(move |g, x, _| {
                let Some(w) = weak_b.upgrade() else { return };
                let imp = w.imp();
                if !imp.seekable.get() || imp.duration.get() <= 0.0 {
                    g.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                g.set_state(gtk::EventSequenceState::Claimed);
                imp.dragging.set(true);
                imp.drag_start_x.set(x);
                let frac = w.fraction_at(x);
                imp.drag_fraction.set(frac);
                imp.thickness.set(THICK);
                w.queue_draw();
                let dur = imp.duration.get();
                if let Some(ref cb) = *imp.on_preview.borrow() {
                    cb(frac * dur);
                };
            });
            let weak_u = obj.downgrade();
            drag.connect_drag_update(move |_, dx, _| {
                let Some(w) = weak_u.upgrade() else { return };
                let imp = w.imp();
                if !imp.dragging.get() {
                    return;
                }
                let frac = w.fraction_at(imp.drag_start_x.get() + dx);
                imp.drag_fraction.set(frac);
                w.queue_draw();
                let dur = imp.duration.get();
                if let Some(ref cb) = *imp.on_preview.borrow() {
                    cb(frac * dur);
                };
            });
            let weak_end = obj.downgrade();
            drag.connect_drag_end(move |_, dx, _| {
                let Some(w) = weak_end.upgrade() else { return };
                let imp = w.imp();
                if !imp.dragging.get() {
                    return;
                }
                let frac = w.fraction_at(imp.drag_start_x.get() + dx);
                let target = frac * imp.duration.get();
                imp.dragging.set(false);
                imp.position.set(target);
                if !imp.hover.get() {
                    imp.thickness.set(THIN);
                }
                w.queue_draw();
                if let Some(ref cb) = *imp.on_preview.borrow() {
                    cb(-1.0);
                };
                if let Some(ref cb) = *imp.on_seek.borrow() {
                    cb(target);
                };
            });
            obj.add_controller(drag);
        }
    }

    impl WidgetImpl for ProgressInner {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                (24, 24, -1, -1)
            } else {
                (HIT_HEIGHT, HIT_HEIGHT, -1, -1)
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let width = obj.width() as f32;
            let height = obj.height() as f32;
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let color = obj.color();
            let track = gdk::RGBA::new(color.red(), color.green(), color.blue(), color.alpha() * 0.26);
            let thickness = self.thickness.get();
            let y = (height - thickness) / 2.0;
            let radius = thickness / 2.0;
            let whole = graphene::Rect::new(0.0, y, width, thickness);
            let rr = gsk::RoundedRect::from_rect(whole, radius);
            snapshot.push_rounded_clip(&rr);
            snapshot.append_color(&track, &whole);
            let fill_w = (obj.fraction() as f32) * width;
            if fill_w > 0.0 {
                snapshot.append_color(&color, &graphene::Rect::new(0.0, y, fill_w, thickness));
            }
            snapshot.pop();
            self.drawn_px.set(obj.fill_px());
            if (self.hover.get() || self.dragging.get()) && self.seekable.get() {
                let knob = KNOB;
                let cx = fill_w.clamp(knob / 2.0, (width - knob / 2.0).max(knob / 2.0));
                let rect = graphene::Rect::new(cx - knob / 2.0, height / 2.0 - knob / 2.0, knob, knob);
                let circle = gsk::RoundedRect::from_rect(rect, knob / 2.0);
                snapshot.append_outset_shadow(
                    &circle,
                    &parse_rgba("rgba(0,0,0,0.35)"),
                    0.0,
                    1.0,
                    0.0,
                    2.0,
                );
                snapshot.push_rounded_clip(&circle);
                snapshot.append_color(&parse_rgba("#ffffff"), &rect);
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct ProgressLine(ObjectSubclass<progress_imp::ProgressInner>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl ProgressLine {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_seekable(&self, seekable: bool) {
        self.imp().seekable.set(seekable);
        self.set_cursor_from_name(if seekable { Some("pointer") } else { None });
    }

    pub fn set_position(&self, position: f64, duration: f64) {
        let imp = self.imp();
        imp.position.set(position.max(0.0));
        imp.duration.set(duration.max(0.0));
        if imp.dragging.get() {
            return;
        }
        let px = self.fill_px();
        if px != imp.drawn_px.get() {
            self.queue_draw();
        }
    }

    pub fn fraction(&self) -> f64 {
        let imp = self.imp();
        if imp.dragging.get() {
            return imp.drag_fraction.get();
        }
        let dur = imp.duration.get();
        if dur <= 0.0 {
            0.0
        } else {
            (imp.position.get() / dur).clamp(0.0, 1.0)
        }
    }

    fn fill_px(&self) -> i32 {
        let scale = self.scale_factor().max(1) as f64;
        (self.fraction() * (self.width().max(0) as f64) * scale).round() as i32
    }

    fn fraction_at(&self, x: f64) -> f64 {
        let w = self.width() as f64;
        if w > 0.0 {
            (x / w).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn connect_seek<F: Fn(f64) + 'static>(&self, f: F) {
        *self.imp().on_seek.borrow_mut() = Some(Box::new(f));
    }

    pub fn connect_preview<F: Fn(f64) + 'static>(&self, f: F) {
        *self.imp().on_preview.borrow_mut() = Some(Box::new(f));
    }

    pub fn connect_hover<F: Fn(bool) + 'static>(&self, f: F) {
        *self.imp().on_hover.borrow_mut() = Some(Box::new(f));
    }
}

// ---------------------------------------------------------------------------
// EqFader カスタムウィジェット (イコライザの垂直フェーダー、0dB 基準の塗り)

mod eq_fader_imp {
    use super::*;

    pub struct EqFaderInner {
        pub index: Cell<usize>,
    }

    impl Default for EqFaderInner {
        fn default() -> Self {
            Self { index: Cell::new(0) }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EqFaderInner {
        const NAME: &'static str = "CliampMusicEqFaderRs";
        type Type = super::EqFader;
        type ParentType = gtk::Scale;
    }

    impl ObjectImpl for EqFaderInner {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk::Orientation::Vertical);
            obj.set_inverted(true);
            obj.set_draw_value(false);
            obj.set_has_origin(false);
            obj.add_css_class("music-eq-fader");
            let adj = gtk::Adjustment::new(0.0, -12.0, 12.0, 0.5, 2.0, 0.0);
            obj.set_adjustment(&adj);
        }
    }

    impl WidgetImpl for EqFaderInner {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let width = obj.width() as f32;
            let height = obj.height() as f32;
            if width > 0.0 && height > 0.0 {
                let value = obj.value() as f32;
                let pad = 8.0_f32;
                let track_h = (height - 2.0 * pad).max(1.0);
                let cx = width / 2.0;
                let mid = pad + track_h / 2.0;
                let pos = pad + track_h * (12.0 - value) / 24.0;
                let (y0, y1) = if pos < mid { (pos, mid) } else { (mid, pos) };
                let track_w = 3.0_f32;
                if y1 - y0 > 0.5 {
                    let rect = graphene::Rect::new(cx - track_w / 2.0, y0, track_w, y1 - y0);
                    let rr = gsk::RoundedRect::from_rect(rect, 1.0);
                    snapshot.push_rounded_clip(&rr);
                    let mut color = obj.color();
                    if !obj.is_sensitive() {
                        color = gdk::RGBA::new(
                            color.red(),
                            color.green(),
                            color.blue(),
                            color.alpha() * 0.35,
                        );
                    }
                    snapshot.append_color(&color, &rect);
                    snapshot.pop();
                }
            }
            self.parent_snapshot(snapshot);
        }
    }
    impl RangeImpl for EqFaderInner {}
    impl ScaleImpl for EqFaderInner {}
}

glib::wrapper! {
    pub struct EqFader(ObjectSubclass<eq_fader_imp::EqFaderInner>)
        @extends gtk::Scale, gtk::Range, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl EqFader {
    pub fn new(index: usize, label: &str) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().index.set(index);
        obj.set_tooltip_text(Some(&format!("{label} Hz")));
        obj
    }

    pub fn band_index(&self) -> usize {
        self.imp().index.get()
    }
}

// ---------------------------------------------------------------------------
// ボタン・見出し・空状態・カード・トラック行ヘルパー

pub fn circle_button(icon_name: &str, tooltip: &str, size: i32, flat: bool) -> (gtk::Button, gtk::Image) {
    let btn = gtk::Button::new();
    btn.add_css_class("music-circle");
    if flat {
        btn.add_css_class("flat");
    }
    btn.set_size_request(size, size);
    btn.set_tooltip_text(Some(tooltip));
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(glyph_px(size));
    btn.set_child(Some(&img));
    (btn, img)
}

pub fn toggle_circle(icon_name: &str, tooltip: &str, size: i32) -> (gtk::ToggleButton, gtk::Image) {
    let btn = gtk::ToggleButton::new();
    btn.add_css_class("music-toggle-circle");
    btn.set_size_request(size, size);
    btn.set_tooltip_text(Some(tooltip));
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(glyph_px(size));
    btn.set_child(Some(&img));
    (btn, img)
}

pub fn capsule_button(label: &str, icon_name: Option<&str>, filled: bool) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("music-capsule");
    if filled {
        btn.add_css_class("filled");
    }
    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    inner.set_halign(gtk::Align::Center);
    if let Some(icon) = icon_name {
        let img = gtk::Image::from_icon_name(icon);
        img.set_pixel_size(14);
        inner.append(&img);
    }
    let lbl = gtk::Label::new(Some(label));
    inner.append(&lbl);
    btn.set_child(Some(&inner));
    btn
}

pub fn chip_button(text: &str) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("music-chip");
    btn.add_css_class("pill");
    let lbl = make_label(text, &["music-chip-label"], 0.5, true);
    lbl.set_max_width_chars(24);
    btn.set_child(Some(&lbl));
    if text.chars().count() > 24 {
        btn.set_tooltip_text(Some(text));
    }
    btn
}

pub fn page_title(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.set_xalign(0.0);
    lbl.set_ellipsize(pango::EllipsizeMode::End);
    lbl.add_css_class("music-page-title");
    lbl
}

pub fn section_header(title: &str, action_label: Option<&str>) -> (gtk::Box, Option<gtk::Button>) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("music-section-header");
    let lbl = gtk::Label::new(Some(title));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    lbl.set_ellipsize(pango::EllipsizeMode::End);
    lbl.add_css_class("music-section-title");
    row.append(&lbl);

    let btn = action_label.map(|al| {
        let b = gtk::Button::with_label(al);
        b.add_css_class("music-section-action");
        b.set_has_frame(false);
        row.append(&b);
        b
    });
    (row, btn)
}

pub fn empty_state(
    icon_name: &str,
    title: &str,
    description: &str,
    button_label: Option<&str>,
) -> (gtk::Box, gtk::Label, Option<gtk::Button>) {
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 10);
    box_.add_css_class("music-empty");
    box_.set_halign(gtk::Align::Center);
    box_.set_valign(gtk::Align::Center);
    box_.set_vexpand(true);

    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(44);
    img.add_css_class("music-empty-icon");
    box_.append(&img);

    let title_lbl = make_wrapped_label(title, &["music-empty-title"], 0.5, 2);
    box_.append(&title_lbl);

    let desc_lbl = make_wrapped_label(description, &["music-empty-desc"], 0.5, 4);
    desc_lbl.set_max_width_chars(46);
    desc_lbl.set_visible(!description.is_empty());
    box_.append(&desc_lbl);

    let btn = button_label.map(|bl| {
        let b = capsule_button(bl, None, true);
        b.set_halign(gtk::Align::Center);
        b.set_margin_top(6);
        box_.append(&b);
        b
    });
    (box_, desc_lbl, btn)
}

pub fn loading_state(text: &str) -> gtk::Box {
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 10);
    box_.add_css_class("music-loading");
    box_.set_halign(gtk::Align::Center);
    box_.set_valign(gtk::Align::Center);
    box_.set_vexpand(true);
    let spinner = gtk::Spinner::builder().spinning(true).build();
    spinner.set_size_request(28, 28);
    box_.append(&spinner);
    if !text.is_empty() {
        let lbl = make_label(text, &["music-loading-label"], 0.5, false);
        box_.append(&lbl);
    }
    box_
}

pub fn media_card(
    loader: &ArtworkLoader,
    subject: ArtSubject,
    placeholder_key: &str,
    kind: &str,
    title: &str,
    subtitle: &str,
    size: i32,
) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("music-card");
    btn.add_css_class("music-media-card");
    btn.set_has_frame(false);
    btn.set_size_request(size, -1);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let art = Artwork::new(size, size, 8.0, false, true);
    art.set_subject(loader, subject, placeholder_key, kind);
    vbox.append(&art);

    let title_lbl = make_label(title, &["music-card-title"], 0.0, true);
    vbox.append(&title_lbl);
    if !subtitle.is_empty() {
        let sub_lbl = make_label(subtitle, &["music-card-subtitle"], 0.0, true);
        vbox.append(&sub_lbl);
    }
    btn.set_child(Some(&vbox));
    btn
}

pub fn category_tile(title: &str, key: &str) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("music-card");
    btn.add_css_class("music-category-tile");
    btn.set_has_frame(false);
    btn.set_hexpand(true);
    btn.set_halign(gtk::Align::Fill);
    btn.set_valign(gtk::Align::Start);
    btn.set_size_request(120, 92);

    let (top, bottom) = color_pair_for(key);
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&format!(
        ".music-cat-bg {{ background-image: linear-gradient(135deg, {top}, {bottom}); border-radius: 10px; }}"
    ));
    let bg = gtk::Box::new(gtk::Orientation::Vertical, 0);
    bg.add_css_class("music-cat-bg");
    #[allow(deprecated)]
    bg.style_context()
        .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    bg.set_size_request(120, 92);
    bg.set_valign(gtk::Align::Fill);
    bg.set_hexpand(true);

    let lbl = make_wrapped_label(title, &["music-category-label"], 0.0, 2);
    lbl.set_valign(gtk::Align::End);
    lbl.set_vexpand(true);
    lbl.set_margin_start(14);
    lbl.set_margin_end(14);
    lbl.set_margin_bottom(12);
    bg.append(&lbl);
    btn.set_child(Some(&bg));
    btn
}

pub fn shelf(widgets: Vec<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("music-shelf-scroller");
    scroller.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    scroller.set_vexpand(false);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.add_css_class("music-shelf-row");
    for w in widgets {
        row.append(&w);
    }
    scroller.set_child(Some(&row));
    scroller
}

/// 曲の行 (`TrackRow`) の部品一式。
pub struct TrackRowHandle {
    pub row: gtk::ListBoxRow,
    pub track: Track,
    pub index: Option<usize>,
    pub variant: &'static str,
    indicator: RefCell<Option<PlayingIndicator>>,
    lead_stack: Option<gtk::Stack>,
    lead_overlay: Option<gtk::Overlay>,
    scrim: Option<gtk::Box>,
    current: Cell<bool>,
    playing: Cell<bool>,
}

impl TrackRowHandle {
    pub fn new(
        loader: &ArtworkLoader,
        track: Track,
        variant: &'static str,
        number: Option<usize>,
        index: Option<usize>,
        show_album: bool,
        extra_text: Option<&str>,
        menu_builder: Rc<dyn Fn() -> Option<(gio::Menu, gio::SimpleActionGroup)>>,
    ) -> Rc<Self> {
        let row = gtk::ListBoxRow::new();
        row.add_css_class("music-track-row");
        row.add_css_class(variant);
        if track.unplayable {
            row.add_css_class("unplayable");
        }
        let height = match variant {
            "album" => 43,
            "list" => 52,
            _ => 48,
        };
        row.set_size_request(-1, height);

        let outer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.set_child(Some(&outer));

        let title = track.display_title();
        let subtitle = if show_album {
            track.subtitle()
        } else {
            track.artist.clone()
        };

        let mut lead_stack = None;
        let mut lead_overlay = None;
        let mut scrim = None;

        if variant == "album" {
            let gutter = gtk::Image::from_icon_name("music-star-symbolic");
            gutter.set_pixel_size(9);
            gutter.add_css_class("music-track-favorite");
            gutter.set_size_request(14, -1);
            gutter.set_opacity(if track.bookmark { 1.0 } else { 0.0 });
            outer.append(&gutter);

            let stack = gtk::Stack::new();
            stack.set_size_request(28, -1);
            stack.set_transition_type(gtk::StackTransitionType::None);
            let num_str = number
                .or_else(|| index.map(|i| i + 1))
                .map(|n| n.to_string())
                .unwrap_or_default();
            let num_lbl = make_label(&num_str, &["music-track-number"], 1.0, false);
            stack.add_named(&num_lbl, Some("number"));
            outer.append(&stack);
            lead_stack = Some(stack);
        } else {
            let art_size = if variant == "list" { 40 } else { 38 };
            let ov = gtk::Overlay::new();
            ov.set_valign(gtk::Align::Center);
            let art = Artwork::new(art_size, art_size, 4.0, false, true);
            let key = crate::protocol::track_key(Some(&track));
            let kind = if track.live { "station" } else { "track" };
            art.set_subject(loader, ArtSubject::Track(track.clone()), &key, kind);
            ov.set_child(Some(&art));
            let sc = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            sc.add_css_class("music-track-art-scrim");
            sc.set_visible(false);
            ov.add_overlay(&sc);
            outer.append(&ov);
            lead_overlay = Some(ov);
            scrim = Some(sc);
        }

        let main = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        main.add_css_class("music-track-main");
        main.set_hexpand(true);
        main.set_margin_start(12);
        outer.append(&main);

        if variant == "album" {
            let cols = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            cols.set_homogeneous(!subtitle.is_empty());
            cols.set_hexpand(true);
            let t_lbl = make_label(&title, &["music-track-title"], 0.0, true);
            t_lbl.set_hexpand(true);
            cols.append(&t_lbl);
            let s_lbl = make_label(&subtitle, &["music-track-subtitle"], 0.0, true);
            s_lbl.set_hexpand(true);
            s_lbl.set_visible(!subtitle.is_empty());
            cols.append(&s_lbl);
            main.append(&cols);
        } else {
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 1);
            texts.set_valign(gtk::Align::Center);
            texts.set_hexpand(true);
            let t_lbl = make_label(&title, &["music-track-title"], 0.0, true);
            let s_lbl = make_label(&subtitle, &["music-track-subtitle"], 0.0, true);
            s_lbl.set_visible(!subtitle.is_empty());
            texts.append(&t_lbl);
            texts.append(&s_lbl);
            main.append(&texts);
        }

        let extra_val = match extra_text {
            Some(s) => s.to_string(),
            None if variant == "list" && !track.played_at.is_empty() => {
                relative_time(&track.played_at, None)
            }
            None => String::new(),
        };
        let extra_lbl = make_label(&extra_val, &["music-track-extra"], 1.0, false);
        extra_lbl.set_visible(!extra_val.is_empty());
        main.append(&extra_lbl);

        let dur_text = if track.live {
            "ライブ".to_string()
        } else if track.duration > 0 {
            format_time(Some(track.duration as f64))
        } else {
            String::new()
        };
        let dur_lbl = make_label(&dur_text, &["music-track-duration"], 1.0, false);
        dur_lbl.set_width_chars(5);
        dur_lbl.set_visible(variant != "queue" && !dur_text.is_empty());
        main.append(&dur_lbl);

        let more = gtk::MenuButton::new();
        more.set_icon_name("music-more-symbolic");
        more.set_has_frame(false);
        more.add_css_class("music-row-more");
        more.set_valign(gtk::Align::Center);
        more.set_tooltip_text(Some("その他"));
        {
            let mb = Rc::clone(&menu_builder);
            let row_weak = row.downgrade();
            more.set_create_popup_func(move |btn| {
                let Some(r) = row_weak.upgrade() else { return };
                if let Some((model, group)) = mb() {
                    r.insert_action_group("track", Some(&group));
                    btn.set_menu_model(Some(&model));
                }
            });
        }
        main.append(&more);

        // 右クリックメニュー
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        {
            let mb = Rc::clone(&menu_builder);
            let row_weak = row.downgrade();
            click.connect_pressed(move |g, _, x, y| {
                let Some(r) = row_weak.upgrade() else { return };
                let Some((model, group)) = mb() else { return };
                r.insert_action_group("track", Some(&group));
                let pop = gtk::PopoverMenu::from_model(Some(&model));
                pop.set_parent(&r);
                pop.set_has_arrow(false);
                pop.set_position(gtk::PositionType::Bottom);
                pop.set_halign(gtk::Align::Start);
                pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                let pop_clone = pop.clone();
                pop.connect_closed(move |_| {
                    let p = pop_clone.clone();
                    glib::idle_add_local_once(move || {
                        if p.parent().is_some() {
                            p.unparent();
                        }
                    });
                });
                pop.popup();
                g.set_state(gtk::EventSequenceState::Claimed);
            });
        }
        row.add_controller(click);

        Rc::new(Self {
            row,
            track,
            index,
            variant,
            indicator: RefCell::new(None),
            lead_stack,
            lead_overlay,
            scrim,
            current: Cell::new(false),
            playing: Cell::new(false),
        })
    }

    pub fn set_current(&self, is_current: bool, playing: bool) {
        if self.current.get() == is_current && self.playing.get() == playing {
            return;
        }
        self.current.set(is_current);
        self.playing.set(playing);
        if is_current {
            self.row.add_css_class("current");
        } else {
            self.row.remove_css_class("current");
        }
        if is_current && self.indicator.borrow().is_none() {
            let ind = PlayingIndicator::new(if self.variant == "album" { 13 } else { 16 }, 4);
            ind.set_halign(if self.variant == "album" {
                gtk::Align::End
            } else {
                gtk::Align::Center
            });
            ind.set_valign(gtk::Align::Center);
            if let Some(ref st) = self.lead_stack {
                ind.set_margin_end(3);
                st.add_named(&ind, Some("indicator"));
            } else if let Some(ref ov) = self.lead_overlay {
                ov.add_overlay(&ind);
            }
            *self.indicator.borrow_mut() = Some(ind);
        }
        if let Some(ref ind) = *self.indicator.borrow() {
            ind.set_playing(is_current && playing);
            if let Some(ref st) = self.lead_stack {
                st.set_visible_child_name(if is_current { "indicator" } else { "number" });
            } else {
                ind.set_visible(is_current);
                if let Some(ref sc) = self.scrim {
                    sc.set_visible(is_current);
                }
            }
        }
    }
}
