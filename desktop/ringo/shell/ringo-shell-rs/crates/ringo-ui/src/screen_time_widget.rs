//! Real-time graphical Screen Time desktop widget (`kind = "screen-time"`).
//!
//! Renders today's per-app usage donut chart, 24-hour stacked bar chart, and
//! live-ticking ranked app bars across `small` (168×168), `medium` (352×168),
//! and `large` (352×352) sizes in both Liquid Glass and 16-bit Pixel Art styles.

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike, Local, Timelike};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use ringo_common::screen_time::{
    date_key_from_ymd, format_duration_compact_ja, format_duration_ja, format_duration_live_ja,
    AppUsageEntry, ScreenTimeStore, StackedBarSlot,
};
use ringo_ipc::AppearanceMode;

use crate::pixel_widgets::{self, WidgetRenderStyle};
use crate::{app_resolver, screen_time, sysinfo};

const ACTIVE_FRESH_SECS: i64 = 15;

#[derive(Debug, Clone)]
pub(crate) struct ScreenTimeWidgetData {
    pub total_secs: u64,
    pub active_app_id: Option<String>,
    pub active_display_name: Option<String>,
    pub active_session_secs: u64,
    pub ranked_apps: Vec<AppUsageEntry>,
    pub hourly_slots: Vec<StackedBarSlot>,
    pub donut: Vec<(String, [u8; 3], u64)>,
    pub current_hour: usize,
}

impl Default for ScreenTimeWidgetData {
    fn default() -> Self {
        Self {
            total_secs: 0,
            active_app_id: None,
            active_display_name: None,
            active_session_secs: 0,
            ranked_apps: Vec::new(),
            hourly_slots: Vec::new(),
            donut: Vec::new(),
            current_hour: 0,
        }
    }
}

pub(crate) fn compute_widget_data(store: &ScreenTimeStore) -> ScreenTimeWidgetData {
    let now = Local::now();
    let today_key = date_key_from_ymd(now.year(), now.month(), now.day());
    let current_hour = now.hour().min(23) as usize;
    let now_unix = now.timestamp();

    let ranked_apps = store.ranked_apps_for_dates(&[today_key.clone()]);
    let total_secs: u64 = ranked_apps.iter().map(|a| a.seconds).sum();
    let hourly_slots = store.hourly_stacked_slots(&today_key, &ranked_apps, 5);
    let donut = ScreenTimeStore::donut_segments(&ranked_apps, 5);

    let live_act = store
        .active
        .as_ref()
        .filter(|a| (now_unix - a.updated_at_unix).abs() <= ACTIVE_FRESH_SECS);
    let (active_app_id, active_display_name, active_session_secs) = match live_act {
        Some(a) => (
            Some(a.app_id.clone()),
            Some(a.display_name.clone()),
            a.session_secs,
        ),
        None => (None, None, 0),
    };

    ScreenTimeWidgetData {
        total_secs,
        active_app_id,
        active_display_name,
        active_session_secs,
        ranked_apps,
        hourly_slots,
        donut,
        current_hour,
    }
}

/// Opens System Settings directly to the Applications (Screen Time) tab.
pub(crate) fn open_screen_time_settings() {
    sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "applications"]);
}

mod st_gpu_imp {
    use super::*;

    #[inline]
    fn rgba_u8(c: [u8; 3], a: f32) -> gdk::RGBA {
        gdk::RGBA::new(
            f32::from(c[0]) / 255.0,
            f32::from(c[1]) / 255.0,
            f32::from(c[2]) / 255.0,
            a,
        )
    }

    #[derive(Default)]
    pub struct GpuStDotWidgetPriv {
        pub(super) rgb: Cell<[u8; 3]>,
        pub(super) render_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuStDotWidgetPriv {
        const NAME: &'static str = "RingoGpuStDotWidget";
        type Type = super::GpuStDotWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuStDotWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_valign(gtk::Align::Center);
        }
    }

    impl WidgetImpl for GpuStDotWidgetPriv {
        fn measure(&self, _o: gtk::Orientation, _f: i32) -> (i32, i32, i32, i32) {
            (6, 6, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (wi, hi) = (obj.width(), obj.height());
            if wi <= 0 || hi <= 0 {
                return;
            }
            let pixel_art = self
                .render_style
                .borrow()
                .as_ref()
                .is_some_and(|r| r.get().pixel_art);
            let rgba = rgba_u8(self.rgb.get(), 1.0);
            let (wf, hf) = (wi as f32, hi as f32);
            if pixel_art {
                snapshot.append_color(&rgba, &gtk::graphene::Rect::new(0.0, 0.0, wf, hf));
            } else {
                let pb = gtk::gsk::PathBuilder::new();
                pb.add_circle(&gtk::graphene::Point::new(wf * 0.5, hf * 0.5), wf.min(hf) * 0.5);
                snapshot.append_fill(&pb.to_path(), gtk::gsk::FillRule::Winding, &rgba);
            }
        }
    }

    #[derive(Default)]
    pub struct GpuStUsageBarPriv {
        pub(super) frac: RefCell<Option<Rc<Cell<f64>>>>,
        pub(super) rgb: Cell<[u8; 3]>,
        pub(super) bar_h: Cell<i32>,
        pub(super) render_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuStUsageBarPriv {
        const NAME: &'static str = "RingoGpuStUsageBar";
        type Type = super::GpuStUsageBar;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuStUsageBarPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_hexpand(true);
        }
    }

    impl WidgetImpl for GpuStUsageBarPriv {
        fn measure(&self, o: gtk::Orientation, _f: i32) -> (i32, i32, i32, i32) {
            match o {
                gtk::Orientation::Vertical => {
                    let h = self.bar_h.get().max(4);
                    (h, h, -1, -1)
                }
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (wi, hi) = (obj.width(), obj.height());
            if wi <= 2 || hi <= 2 {
                return;
            }
            let Some(style) = self.render_style.borrow().as_ref().map(|r| r.get()) else {
                return;
            };
            let f = self.frac.borrow().as_ref().map(|c| c.get()).unwrap_or(0.0).clamp(0.0, 1.0);
            let rgb = self.rgb.get();
            let (w, h) = (wi as f64, hi as f64);
            let is_light = style.mode == AppearanceMode::Light;

            if style.pixel_art {
                let pal = pixel_widgets::macos9_palette(style);
                let frac = f;
                pixel_widgets::snapshot_mac9_fluted_bar(
                    snapshot,
                    0.0,
                    0.0,
                    w,
                    h,
                    frac,
                    if frac > 0.0 { rgb } else { pal.accent },
                    style,
                );
                return;
            }

            let wf = w as f32;
            let hf = h as f32;
            let r = (hf * 0.5).min(wf * 0.5);
            let track_r = gtk::graphene::Rect::new(0.0, 0.0, wf, hf);
            let track_rr = gtk::gsk::RoundedRect::from_rect(track_r, r);
            let track_bg = if is_light {
                gdk::RGBA::new(0.0, 0.0, 0.0, 0.09)
            } else {
                gdk::RGBA::new(1.0, 1.0, 1.0, 0.12)
            };
            snapshot.push_rounded_clip(&track_rr);
            snapshot.append_color(&track_bg, &track_r);
            snapshot.pop();

            if f > 0.0 {
                let fw = ((w * f).max(h.min(w))) as f32;
                let fr = (hf * 0.5).min(fw * 0.5);
                let fill_r = gtk::graphene::Rect::new(0.0, 0.0, fw, hf);
                let fill_rr = gtk::gsk::RoundedRect::from_rect(fill_r, fr);
                snapshot.push_rounded_clip(&fill_rr);
                snapshot.append_color(&rgba_u8(rgb, 0.95), &fill_r);
                snapshot.pop();
            }
        }
    }

    #[derive(Default)]
    pub struct GpuStDonutChartPriv {
        pub(super) data: RefCell<Option<Rc<RefCell<super::ScreenTimeWidgetData>>>>,
        pub(super) render_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
        pub(super) dim: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuStDonutChartPriv {
        const NAME: &'static str = "RingoGpuStDonutChart";
        type Type = super::GpuStDonutChart;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuStDonutChartPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_valign(gtk::Align::Center);
        }
    }

    impl WidgetImpl for GpuStDonutChartPriv {
        fn measure(&self, _o: gtk::Orientation, _f: i32) -> (i32, i32, i32, i32) {
            let d = self.dim.get().max(50);
            (d, d, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (wi, hi) = (obj.width(), obj.height());
            if wi <= 8 || hi <= 8 {
                return;
            }
            let (Some(d_rc), Some(rs_rc)) = (
                self.data.borrow().as_ref().cloned(),
                self.render_style.borrow().as_ref().cloned(),
            ) else {
                return;
            };
            let data = d_rc.borrow();
            let style = rs_rc.get();
            let (w, h) = (wi as f64, hi as f64);
            let cx = w * 0.5;
            let cy = h * 0.5;
            let is_light = style.mode == AppearanceMode::Light;
            let total: u64 = data.donut.iter().map(|(_, _, s)| *s).sum();

            if style.pixel_art {
                let pal = pixel_widgets::macos9_palette(style);
                let p = pixel_widgets::PIXEL_STEP;
                let outer_r = (w.min(h) * 0.5 - 3.0).max(10.0);
                let inner_r = (outer_r - 8.0).max(4.0);
                let rim_rgba = rgba_u8(pal.ink, 0.85);
                let track_rgba = rgba_u8(pal.chrome_shade, 0.34);
                let sh_rgba = rgba_u8(pal.ink, 0.24);
                let steps = ((outer_r * 2.0 * PI) / p).ceil().max(24.0) as usize;
                let pf = p as f32;

                // Hard Mac OS 9 drop shadow beneath donut
                for i in 0..steps {
                    let a = (i as f64 / steps as f64) * 2.0 * PI - 0.5 * PI;
                    for dr in [-2.0_f64, 0.0, 2.0] {
                        let r = ((outer_r + inner_r) * 0.5 + dr).clamp(inner_r, outer_r);
                        let px = (((cx + r * a.cos()) / p).round() * p) as f32;
                        let py = (((cy + r * a.sin()) / p).round() * p) as f32;
                        snapshot.append_color(&sh_rgba, &gtk::graphene::Rect::new(px, py, pf, pf));
                    }
                }

                // Crisp dark ink outer/inner rings + Platinum track
                for i in 0..steps {
                    let a = (i as f64 / steps as f64) * 2.0 * PI - 0.5 * PI;
                    for (r, rgba) in [
                        (outer_r + 1.0, &rim_rgba),
                        ((inner_r - 1.0).max(2.0), &rim_rgba),
                        ((outer_r + inner_r) * 0.5, &track_rgba),
                    ] {
                        let px = (((cx + r * a.cos()) / p).round() * p - 1.0) as f32;
                        let py = (((cy + r * a.sin()) / p).round() * p - 1.0) as f32;
                        snapshot.append_color(rgba, &gtk::graphene::Rect::new(px, py, pf, pf));
                    }
                }

                if total > 0 {
                    let mut cursor = 0usize;
                    for (idx, (_, rgb, secs)) in data.donut.iter().enumerate() {
                        let frac = *secs as f64 / total as f64;
                        let seg_steps = if idx + 1 == data.donut.len() {
                            steps.saturating_sub(cursor)
                        } else {
                            ((frac * steps as f64).round() as usize).max(1)
                        };
                        let end = (cursor + seg_steps).min(steps);
                        let seg_rgba = rgba_u8(*rgb, 1.0);
                        let seg_hi = rgba_u8(pixel_widgets::mix_u8(*rgb, [255, 255, 255], 0.42), 1.0);
                        for i in cursor..end {
                            let a = (i as f64 / steps as f64) * 2.0 * PI - 0.5 * PI;
                            let mid_r = (outer_r + inner_r) * 0.5;
                            for dr in [-2.0_f64, 0.0, 2.0] {
                                let r = (mid_r + dr).clamp(inner_r, outer_r);
                                let px = (((cx + r * a.cos()) / p).round() * p - 1.0) as f32;
                                let py = (((cy + r * a.sin()) / p).round() * p - 1.0) as f32;
                                let c_use = if dr < 0.0 && a.sin() < 0.0 { &seg_hi } else { &seg_rgba };
                                snapshot.append_color(c_use, &gtk::graphene::Rect::new(px, py, pf, pf));
                            }
                        }
                        cursor = end;
                    }
                }
                return;
            }

            let stroke_w = if w >= 54.0 { 7.5_f32 } else { 6.0_f32 };
            let radius = (w.min(h) * 0.5 - f64::from(stroke_w) * 0.5 - 2.0).max(8.0);
            let rf = radius as f32;
            let cxf = cx as f32;
            let cyf = cy as f32;
            let center = gtk::graphene::Point::new(cxf, cyf);
            let stroke = gtk::gsk::Stroke::new(stroke_w);
            stroke.set_line_cap(gtk::gsk::LineCap::Butt);

            let bg_pb = gtk::gsk::PathBuilder::new();
            bg_pb.add_circle(&center, rf);
            let track_rgba = if is_light {
                gdk::RGBA::new(0.0, 0.0, 0.0, 0.09)
            } else {
                gdk::RGBA::new(1.0, 1.0, 1.0, 0.12)
            };
            snapshot.append_stroke(&bg_pb.to_path(), &stroke, &track_rgba);

            if total > 0 {
                let gap = if data.donut.len() > 1 { 0.04 } else { 0.0 };
                let mut angle = -0.5 * PI;
                for (_, rgb, secs) in &data.donut {
                    let full = (*secs as f64 / total as f64) * 2.0 * PI;
                    let draw = (full - gap).max(0.03);
                    let rgba = rgba_u8(*rgb, 0.96);
                    let pb = gtk::gsk::PathBuilder::new();
                    if draw >= 2.0 * PI - 0.005 {
                        pb.add_circle(&center, rf);
                    } else {
                        let a0 = angle;
                        let a1 = angle + draw;
                        let large_arc = draw > PI;
                        pb.move_to((cx + radius * a0.cos()) as f32, (cy + radius * a0.sin()) as f32);
                        pb.svg_arc_to(
                            rf,
                            rf,
                            0.0,
                            large_arc,
                            true,
                            (cx + radius * a1.cos()) as f32,
                            (cy + radius * a1.sin()) as f32,
                        );
                    }
                    snapshot.append_stroke(&pb.to_path(), &stroke, &rgba);
                    angle += full;
                }
            }
        }
    }

    #[derive(Default)]
    pub struct GpuStHourlyChartPriv {
        pub(super) data: RefCell<Option<Rc<RefCell<super::ScreenTimeWidgetData>>>>,
        pub(super) render_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
        pub(super) size_dims: Cell<(i32, i32)>,
        pub(super) show_axis_labels: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuStHourlyChartPriv {
        const NAME: &'static str = "RingoGpuStHourlyChart";
        type Type = super::GpuStHourlyChart;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuStHourlyChartPriv {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_can_target(false);
        }
    }

    impl WidgetImpl for GpuStHourlyChartPriv {
        fn measure(&self, o: gtk::Orientation, _f: i32) -> (i32, i32, i32, i32) {
            let (dw, dh) = self.size_dims.get();
            match o {
                gtk::Orientation::Horizontal => (dw.max(40), dw.max(40), -1, -1),
                gtk::Orientation::Vertical => (dh.max(20), dh.max(20), -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (wi, hi) = (obj.width(), obj.height());
            let (w, h) = (wi as f64, hi as f64);
            if w < 40.0 || h < 20.0 {
                return;
            }
            let (Some(d_rc), Some(rs_rc)) = (
                self.data.borrow().as_ref().cloned(),
                self.render_style.borrow().as_ref().cloned(),
            ) else {
                return;
            };
            let data = d_rc.borrow();
            let style = rs_rc.get();
            let show_axis_labels = self.show_axis_labels.get();
            let is_light = style.mode == AppearanceMode::Light;
            let bottom_pad = if show_axis_labels { 14.0 } else { 2.0 };
            let top_pad = 3.0;
            let plot_h = (h - top_pad - bottom_pad).max(6.0);
            let y_bot = top_pad + plot_h;
            let count = data.hourly_slots.len().max(1);
            let slot_w = w / count as f64;
            let max_secs = data
                .hourly_slots
                .iter()
                .map(|s| s.total_secs)
                .max()
                .unwrap_or(0)
                .max(60);

            if style.pixel_art {
                let pal = pixel_widgets::macos9_palette(style);
                let p = pixel_widgets::PIXEL_STEP;
                let base_c = if is_light { pal.ink } else { pal.fg };
                let by = (y_bot / p).floor() * p;
                // Sunken Mac OS 9 chart frame + horizontal dotted grid line
                pixel_widgets::snapshot_mac9_outline(
                    snapshot,
                    0.0,
                    top_pad - 1.0,
                    w,
                    (by - top_pad + 3.0).max(4.0),
                    1.0,
                    &rgba_u8(pal.chrome_dark, 0.35),
                );
                let mid_y = (((top_pad + by) * 0.5) / p).floor() * p;
                let mut gx = 2.0;
                while gx < w - 2.0 {
                    snapshot.append_color(
                        &rgba_u8(base_c, 0.14),
                        &gtk::graphene::Rect::new(gx as f32, mid_y as f32, p as f32, 1.0),
                    );
                    gx += 6.0;
                }
                snapshot.append_color(
                    &rgba_u8(base_c, 0.35),
                    &gtk::graphene::Rect::new(0.0, by as f32, w as f32, p as f32),
                );
                let bar_w = ((slot_w - 2.0).max(p) / p).floor().max(1.0) * p;
                for (idx, slot) in data.hourly_slots.iter().enumerate() {
                    let bx = ((idx as f64 * slot_w + (slot_w - bar_w) * 0.5) / p).round() * p;
                    if idx == data.current_hour {
                        snapshot.append_color(
                            &rgba_u8(pal.accent, 0.14),
                            &gtk::graphene::Rect::new(
                                bx as f32,
                                top_pad as f32,
                                bar_w as f32,
                                (by - top_pad).max(0.0) as f32,
                            ),
                        );
                    }
                    if slot.total_secs == 0 {
                        continue;
                    }
                    let total_h = ((((slot.total_secs as f64 / max_secs as f64) * (by - top_pad)) / p)
                        .round()
                        * p)
                        .clamp(p, (by - top_pad).max(p));
                    let y_top = by - total_h;
                    let mut cur_y = by;
                    for (sidx, (_, rgb, seg_secs)) in slot.segments.iter().enumerate() {
                        if *seg_secs == 0 {
                            continue;
                        }
                        let seg_h = if sidx + 1 == slot.segments.len() {
                            (cur_y - y_top).max(0.0)
                        } else {
                            (((*seg_secs as f64 / slot.total_secs as f64) * total_h) / p)
                                .round()
                                .max(1.0)
                                * p
                        };
                        let ny = (cur_y - seg_h).max(y_top);
                        let sh = (cur_y - ny).max(0.0);
                        if sh > 0.0 {
                            snapshot.append_color(
                                &rgba_u8(*rgb, 1.0),
                                &gtk::graphene::Rect::new(
                                    bx as f32,
                                    ny as f32,
                                    bar_w as f32,
                                    sh as f32,
                                ),
                            );
                            if bar_w >= 4.0 && sh >= 4.0 {
                                let hi = pixel_widgets::mix_u8(*rgb, [255, 255, 255], 0.42);
                                snapshot.append_color(
                                    &rgba_u8(hi, 1.0),
                                    &gtk::graphene::Rect::new(bx as f32, ny as f32, bar_w as f32, 1.0),
                                );
                            }
                        }
                        cur_y = ny;
                    }
                }
            } else {
                let base_rgba = if is_light {
                    gdk::RGBA::new(0.0, 0.0, 0.0, 0.10)
                } else {
                    gdk::RGBA::new(1.0, 1.0, 1.0, 0.12)
                };
                snapshot.append_color(
                    &base_rgba,
                    &gtk::graphene::Rect::new(0.0, (y_bot - 0.5) as f32, w as f32, 1.0),
                );
                let gap = (slot_w * 0.28).clamp(1.2, 4.0);
                let bar_w = (slot_w - gap).max(2.0);
                for (idx, slot) in data.hourly_slots.iter().enumerate() {
                    let bx = idx as f64 * slot_w + (slot_w - bar_w) * 0.5;
                    if idx == data.current_hour {
                        let cur_rgba = if is_light {
                            gdk::RGBA::new(0.0, 0.0, 0.0, 0.06)
                        } else {
                            gdk::RGBA::new(1.0, 1.0, 1.0, 0.08)
                        };
                        snapshot.append_color(
                            &cur_rgba,
                            &gtk::graphene::Rect::new(
                                (idx as f64 * slot_w + 0.5) as f32,
                                top_pad as f32,
                                (slot_w - 1.0).max(1.0) as f32,
                                plot_h as f32,
                            ),
                        );
                    }
                    if slot.total_secs == 0 || slot.segments.is_empty() {
                        continue;
                    }
                    let total_h =
                        ((slot.total_secs as f64 / max_secs as f64) * plot_h).clamp(2.0, plot_h);
                    let y_top = y_bot - total_h;
                    let r = (bar_w * 0.35).min(2.5).min(total_h * 0.5) as f32;
                    let bar_rect = gtk::graphene::Rect::new(
                        bx as f32,
                        y_top as f32,
                        bar_w as f32,
                        total_h as f32,
                    );
                    let top_sz = gtk::graphene::Size::new(r, r);
                    let zero_sz = gtk::graphene::Size::zero();
                    let rr = gtk::gsk::RoundedRect::new(bar_rect, top_sz, top_sz, zero_sz, zero_sz);
                    snapshot.push_rounded_clip(&rr);

                    let mut cur_y = y_bot;
                    for (sidx, (_, rgb, seg_secs)) in slot.segments.iter().enumerate() {
                        if *seg_secs == 0 {
                            continue;
                        }
                        let seg_h = if sidx + 1 == slot.segments.len() {
                            (cur_y - y_top).max(0.0)
                        } else {
                            ((*seg_secs as f64 / slot.total_secs as f64) * total_h).max(1.0)
                        };
                        let ny = (cur_y - seg_h).max(y_top);
                        let sh = (cur_y - ny).max(0.0);
                        if sh > 0.0 {
                            snapshot.append_color(
                                &rgba_u8(*rgb, 0.95),
                                &gtk::graphene::Rect::new(
                                    bx as f32,
                                    ny as f32,
                                    bar_w as f32,
                                    sh as f32,
                                ),
                            );
                        }
                        cur_y = ny;
                    }
                    snapshot.pop();
                }
            }

            if show_axis_labels {
                let lbl_rgba = if is_light {
                    gdk::RGBA::new(0.18, 0.20, 0.24, 0.70)
                } else {
                    gdk::RGBA::new(0.92, 0.93, 0.96, 0.65)
                };
                let mut fd = pango::FontDescription::new();
                fd.set_family("Sans");
                fd.set_absolute_size(8.5 * f64::from(pango::SCALE));
                for &(hour, lbl) in &[(0usize, "0時"), (6, "6時"), (12, "12時"), (18, "18時"), (23, "24時")]
                {
                    let layout = obj.create_pango_layout(Some(lbl));
                    layout.set_font_description(Some(&fd));
                    let (lw, lh) = layout.pixel_size();
                    let raw_x = if hour == 23 {
                        w - lw as f64
                    } else {
                        hour as f64 * slot_w
                    };
                    let tx = raw_x.clamp(0.0, (w - lw as f64).max(0.0));
                    let ty = (h - lh as f64 - 1.0).max(0.0);
                    snapshot.save();
                    snapshot.translate(&gtk::graphene::Point::new(tx as f32, ty as f32));
                    snapshot.append_layout(&layout, &lbl_rgba);
                    snapshot.restore();
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct GpuStDotWidget(ObjectSubclass<st_gpu_imp::GpuStDotWidgetPriv>)
        @extends gtk::Widget;
}

impl GpuStDotWidget {
    fn new(rgb: [u8; 3], render_style: Rc<Cell<WidgetRenderStyle>>) -> Self {
        let w: Self = glib::Object::new();
        w.imp().rgb.set(rgb);
        *w.imp().render_style.borrow_mut() = Some(render_style);
        w.set_size_request(6, 6);
        w
    }
}

glib::wrapper! {
    pub struct GpuStUsageBar(ObjectSubclass<st_gpu_imp::GpuStUsageBarPriv>)
        @extends gtk::Widget;
}

impl GpuStUsageBar {
    fn new(
        bar_h: i32,
        frac: Rc<Cell<f64>>,
        rgb: [u8; 3],
        render_style: Rc<Cell<WidgetRenderStyle>>,
    ) -> Self {
        let w: Self = glib::Object::new();
        w.imp().bar_h.set(bar_h);
        *w.imp().frac.borrow_mut() = Some(frac);
        w.imp().rgb.set(rgb);
        *w.imp().render_style.borrow_mut() = Some(render_style);
        w.set_size_request(-1, bar_h);
        w
    }
}

glib::wrapper! {
    pub struct GpuStDonutChart(ObjectSubclass<st_gpu_imp::GpuStDonutChartPriv>)
        @extends gtk::Widget;
}

impl GpuStDonutChart {
    fn new(
        dim: i32,
        data: Rc<RefCell<ScreenTimeWidgetData>>,
        render_style: Rc<Cell<WidgetRenderStyle>>,
    ) -> Self {
        let w: Self = glib::Object::new();
        w.imp().dim.set(dim);
        *w.imp().data.borrow_mut() = Some(data);
        *w.imp().render_style.borrow_mut() = Some(render_style);
        w.set_size_request(dim, dim);
        w
    }
}

glib::wrapper! {
    pub struct GpuStHourlyChart(ObjectSubclass<st_gpu_imp::GpuStHourlyChartPriv>)
        @extends gtk::Widget;
}

impl GpuStHourlyChart {
    fn new(
        w_req: i32,
        h_req: i32,
        data: Rc<RefCell<ScreenTimeWidgetData>>,
        render_style: Rc<Cell<WidgetRenderStyle>>,
        show_axis_labels: bool,
        hexpand: bool,
    ) -> Self {
        let w: Self = glib::Object::new();
        w.imp().size_dims.set((w_req, h_req));
        w.imp().show_axis_labels.set(show_axis_labels);
        *w.imp().data.borrow_mut() = Some(data);
        *w.imp().render_style.borrow_mut() = Some(render_style);
        w.set_size_request(w_req, h_req);
        w.set_hexpand(hexpand);
        w
    }
}

#[derive(Clone)]
struct WidgetAppRowHandle {
    time_lbl: gtk::Label,
    bar_frac: Rc<Cell<f64>>,
    bar_area: Option<GpuStUsageBar>,
}

fn rebuild_widget_app_rows(
    container: &gtk::Box,
    cache: &RefCell<Vec<WidgetAppRowHandle>>,
    last_sig: &RefCell<Option<(bool, Vec<(String, String, bool, [u8; 3])>)>>,
    data: &ScreenTimeWidgetData,
    size: &str,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
    force_bar_redraw: bool,
) {
    let max_rows = match size {
        "large" => 5,
        "medium" => 3,
        _ => 2,
    };
    let is_pixel = render_style.get().pixel_art;
    let visible: Vec<&AppUsageEntry> = data.ranked_apps.iter().take(max_rows).collect();
    let sig_entries: Vec<(String, String, bool, [u8; 3])> = visible
        .iter()
        .map(|a| (a.app_id.clone(), a.display_name.clone(), a.is_active, a.color_rgb))
        .collect();
    let sig = (is_pixel, sig_entries);
    let max_secs = data.ranked_apps.iter().map(|a| a.seconds).max().unwrap_or(0);

    let format_row_time = |app: &AppUsageEntry| -> String {
        match size {
            "large" => {
                let dur = if app.is_active {
                    format_duration_live_ja(app.seconds)
                } else {
                    format_duration_ja(app.seconds)
                };
                let pct = (app.share * 100.0).clamp(0.0, 100.0);
                format!("{dur} · {pct:.0}%")
            }
            "medium" => {
                if app.is_active {
                    format_duration_live_ja(app.seconds)
                } else {
                    format_duration_compact_ja(app.seconds)
                }
            }
            _ => format_duration_compact_ja(app.seconds),
        }
    };

    if last_sig.borrow().as_ref() == Some(&sig) && !visible.is_empty() {
        let guard = cache.borrow();
        if guard.len() == visible.len() {
            for (h, app) in guard.iter().zip(visible.iter()) {
                let row_txt = format_row_time(app);
                if h.time_lbl.text().as_str() != row_txt {
                    h.time_lbl.set_text(&row_txt);
                }
                let frac = if max_secs > 0 {
                    (app.seconds as f64 / max_secs as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if (h.bar_frac.get() - frac).abs() > 1e-4 {
                    h.bar_frac.set(frac);
                    if let Some(ref ba) = h.bar_area {
                        ba.queue_draw();
                    }
                } else if force_bar_redraw {
                    if let Some(ref ba) = h.bar_area {
                        ba.queue_draw();
                    }
                }
            }
            return;
        }
    }

    *last_sig.borrow_mut() = Some(sig);
    cache.borrow_mut().clear();
    while let Some(c) = container.first_child() {
        container.remove(&c);
    }

    if visible.is_empty() {
        let msg = if size == "small" {
            "操作で自動計測"
        } else {
            "アプリ操作でリアルタイム計測します"
        };
        let empty = gtk::Label::new(Some(msg));
        empty.add_css_class("ringo-widget-caption");
        empty.add_css_class("ringo-st-empty");
        empty.set_xalign(0.0);
        empty.set_ellipsize(pango::EllipsizeMode::End);
        empty.set_max_width_chars(if size == "small" { 14 } else { 24 });
        container.append(&empty);
        return;
    }

    for app in visible {
        let dot = GpuStDotWidget::new(app.color_rgb, Rc::clone(render_style));

        let name_lbl = gtk::Label::new(Some(&app.display_name));
        name_lbl.add_css_class("ringo-st-app-name");
        name_lbl.set_xalign(0.0);
        name_lbl.set_hexpand(true);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        name_lbl.set_max_width_chars(match size {
            "small" => 7,
            "medium" => 9,
            _ => 14,
        });

        let time_lbl = gtk::Label::new(Some(&format_row_time(app)));
        time_lbl.add_css_class("ringo-st-app-time");
        if app.is_active {
            time_lbl.add_css_class("is-active");
        }
        time_lbl.set_xalign(1.0);
        time_lbl.set_ellipsize(pango::EllipsizeMode::End);

        let bar_frac = Rc::new(Cell::new(if max_secs > 0 {
            (app.seconds as f64 / max_secs as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }));

        if size == "small" {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row.add_css_class("ringo-st-app-row");
            row.append(&dot);
            row.append(&name_lbl);
            row.append(&time_lbl);
            container.append(&row);
            cache.borrow_mut().push(WidgetAppRowHandle {
                time_lbl,
                bar_frac,
                bar_area: None,
            });
        } else {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
            row.add_css_class("ringo-st-app-row");

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let icon_px = if size == "large" { 15 } else { 13 };
            let icon_img = app_resolver::build_desktop_icon_image(&app.app_id, icon_px);
            icon_img.set_valign(gtk::Align::Center);
            top.append(&icon_img);
            top.append(&dot);
            top.append(&name_lbl);
            top.append(&time_lbl);

            let bar_h = if size == "large" { 5 } else { 4 };
            let bar_area = GpuStUsageBar::new(
                bar_h,
                Rc::clone(&bar_frac),
                app.color_rgb,
                Rc::clone(render_style),
            );

            row.append(&top);
            row.append(&bar_area);
            container.append(&row);
            cache.borrow_mut().push(WidgetAppRowHandle {
                time_lbl,
                bar_frac,
                bar_area: Some(bar_area),
            });
        }
    }
}

fn sample_screen_time_data() -> ScreenTimeWidgetData {
    let palette = ringo_common::screen_time::PALETTE_RGB;
    let total_secs = 3 * 3600 + 24 * 60;
    let ranked_apps = vec![
        AppUsageEntry {
            app_id: "firefox".to_string(),
            display_name: "Firefox".to_string(),
            icon: None,
            seconds: 2 * 3600 + 10 * 60,
            share: 0.637,
            activations: 12,
            is_active: true,
            color_rgb: palette[0],
        },
        AppUsageEntry {
            app_id: "org.ringo.Terminal".to_string(),
            display_name: "Terminal".to_string(),
            icon: None,
            seconds: 54 * 60,
            share: 0.265,
            activations: 7,
            is_active: false,
            color_rgb: palette[1],
        },
        AppUsageEntry {
            app_id: "code".to_string(),
            display_name: "Editor".to_string(),
            icon: None,
            seconds: 20 * 60,
            share: 0.098,
            activations: 4,
            is_active: false,
            color_rgb: palette[2],
        },
    ];
    let current_hour = Local::now().hour().min(23) as usize;
    let hourly_slots: Vec<StackedBarSlot> = (0..24usize)
        .map(|h| {
            if h < 8 || h > current_hour.max(12) {
                StackedBarSlot {
                    label: format!("{h}"),
                    date_key: None,
                    total_secs: 0,
                    segments: Vec::new(),
                }
            } else {
                let s0 = ((h * 317 + 420) % 1800) as u64 + 300;
                let s1 = ((h * 193 + 180) % 1200) as u64 + 120;
                let s2 = ((h * 97 + 60) % 600) as u64;
                StackedBarSlot {
                    label: format!("{h}"),
                    date_key: None,
                    total_secs: s0 + s1 + s2,
                    segments: vec![
                        ("firefox".to_string(), palette[0], s0),
                        ("org.ringo.Terminal".to_string(), palette[1], s1),
                        ("code".to_string(), palette[2], s2),
                    ],
                }
            }
        })
        .collect();
    let donut = ScreenTimeStore::donut_segments(&ranked_apps, 5);
    ScreenTimeWidgetData {
        total_secs,
        active_app_id: Some("firefox".to_string()),
        active_display_name: Some("Firefox".to_string()),
        active_session_secs: 18 * 60 + 42,
        ranked_apps,
        hourly_slots,
        donut,
        current_hour,
    }
}

/// Populates a static, timer-free `screen-time` preview card matching real `small` / `medium` / `large` layouts.
pub(crate) fn populate_screen_time_preview_card(
    card: &gtk::Box,
    size: &str,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-screen-time");
    card.add_css_class(match size {
        "large" => "st-large",
        "medium" => "st-medium",
        _ => "st-small",
    });
    card.set_spacing(if size == "large" { 6 } else { 4 });

    let live = compute_widget_data(&screen_time::snapshot());
    let data = if live.total_secs > 0 && !live.ranked_apps.is_empty() {
        live
    } else {
        sample_screen_time_data()
    };
    let data_rc = Rc::new(RefCell::new(data));

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    header.add_css_class("ringo-st-header");

    let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    live_dot.add_css_class("ringo-st-live-dot");
    live_dot.add_css_class(if data_rc.borrow().active_app_id.is_some() {
        "active"
    } else {
        "idle"
    });
    live_dot.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(Some(if size == "small" {
        "スクリーン"
    } else {
        "スクリーンタイム"
    }));
    title.add_css_class("ringo-widget-title");
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(pango::EllipsizeMode::End);

    let open_btn = gtk::Button::with_label(if size == "small" { "↗" } else { "詳細 ↗" });
    open_btn.add_css_class("ringo-st-open-btn");
    open_btn.set_has_frame(false);
    open_btn.set_valign(gtk::Align::Center);

    header.append(&live_dot);
    header.append(&title);
    header.append(&open_btn);
    card.append(&header);

    let total_lbl = gtk::Label::new(None);
    total_lbl.set_xalign(0.0);
    total_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let active_lbl = gtk::Label::new(None);
    active_lbl.add_css_class("ringo-st-active-lbl");
    active_lbl.set_xalign(0.0);
    active_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let rows_box = gtk::Box::new(gtk::Orientation::Vertical, if size == "large" { 4 } else { 3 });

    match size {
        "small" => {
            total_lbl.add_css_class("ringo-st-total-sm");
            total_lbl.set_max_width_chars(9);
            active_lbl.set_max_width_chars(9);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            hero.set_vexpand(true);
            hero.set_valign(gtk::Align::Center);

            let da = GpuStDonutChart::new(50, Rc::clone(&data_rc), Rc::clone(&render_style));

            let right = gtk::Box::new(gtk::Orientation::Vertical, 1);
            right.set_valign(gtk::Align::Center);
            right.set_hexpand(true);
            let cap = gtk::Label::new(Some("今日の合計"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            cap.set_ellipsize(pango::EllipsizeMode::End);
            right.append(&cap);
            right.append(&total_lbl);
            right.append(&active_lbl);

            hero.append(&da);
            hero.append(&right);
            card.append(&hero);
            card.append(&rows_box);
        }
        "medium" => {
            total_lbl.add_css_class("ringo-st-total-med");
            total_lbl.set_max_width_chars(11);
            active_lbl.set_max_width_chars(15);

            let body = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            body.set_vexpand(true);

            let left = gtk::Box::new(gtk::Orientation::Vertical, 3);
            left.set_size_request(124, -1);
            left.set_valign(gtk::Align::Center);

            let ch = GpuStHourlyChart::new(
                120,
                42,
                Rc::clone(&data_rc),
                Rc::clone(&render_style),
                false,
                false,
            );

            left.append(&total_lbl);
            left.append(&ch);
            left.append(&active_lbl);

            rows_box.set_hexpand(true);
            rows_box.set_valign(gtk::Align::Center);

            body.append(&left);
            body.append(&rows_box);
            card.append(&body);
        }
        _ => {
            total_lbl.add_css_class("ringo-st-total-lg");
            total_lbl.set_max_width_chars(14);
            active_lbl.set_max_width_chars(24);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let hero_left = gtk::Box::new(gtk::Orientation::Vertical, 1);
            hero_left.set_hexpand(true);
            hero_left.set_valign(gtk::Align::Center);
            let cap = gtk::Label::new(Some("今日のスクリーンタイム"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            hero_left.append(&cap);
            hero_left.append(&total_lbl);
            hero_left.append(&active_lbl);

            let da = GpuStDonutChart::new(54, Rc::clone(&data_rc), Rc::clone(&render_style));
            hero.append(&hero_left);
            hero.append(&da);
            card.append(&hero);

            let ch = GpuStHourlyChart::new(
                290,
                68,
                Rc::clone(&data_rc),
                Rc::clone(&render_style),
                true,
                true,
            );
            card.append(&ch);

            rows_box.set_vexpand(true);
            rows_box.set_valign(gtk::Align::Start);
            card.append(&rows_box);
        }
    }

    let d_snap = data_rc.borrow();
    let total_txt = if size == "small" {
        format_duration_ja(d_snap.total_secs)
    } else {
        format_duration_live_ja(d_snap.total_secs)
    };
    total_lbl.set_text(&total_txt);

    let act_txt = match d_snap.active_display_name.as_deref() {
        Some(name) if size == "large" => format!(
            "計測中: {name} ({})",
            format_duration_live_ja(d_snap.active_session_secs)
        ),
        Some(name) if size == "medium" => format!("計測中: {name}"),
        Some(_) => "計測中".to_string(),
        None => "待機中".to_string(),
    };
    active_lbl.set_text(&act_txt);

    let rows_cache = RefCell::new(Vec::new());
    let last_sig = RefCell::new(None);
    rebuild_widget_app_rows(
        &rows_box,
        &rows_cache,
        &last_sig,
        &d_snap,
        size,
        &render_style,
        false,
    );
}

/// Populates a `screen-time` desktop widget card (`small`, `medium`, or `large`).
pub fn populate_screen_time_widget_card(
    card: &gtk::Box,
    size: &str,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-screen-time");
    card.add_css_class(match size {
        "large" => "st-large",
        "medium" => "st-medium",
        _ => "st-small",
    });
    if size == "large" {
        card.set_spacing(6);
    } else {
        card.set_spacing(4);
    }

    let data_rc = Rc::new(RefCell::new(compute_widget_data(&screen_time::snapshot())));

    // Header
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    header.add_css_class("ringo-st-header");

    let live_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    live_dot.add_css_class("ringo-st-live-dot");
    live_dot.set_valign(gtk::Align::Center);

    let title_str = if size == "small" {
        "スクリーン"
    } else {
        "スクリーンタイム"
    };
    let title = gtk::Label::new(Some(title_str));
    title.add_css_class("ringo-widget-title");
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(pango::EllipsizeMode::End);

    let open_btn = gtk::Button::with_label(if size == "small" { "↗" } else { "詳細 ↗" });
    open_btn.add_css_class("ringo-st-open-btn");
    open_btn.set_has_frame(false);
    open_btn.set_valign(gtk::Align::Center);
    open_btn.set_cursor_from_name(Some("pointer"));
    open_btn.set_tooltip_text(Some("システム設定 → アプリケーションを開く"));
    open_btn.connect_clicked(|_| {
        open_screen_time_settings();
    });

    header.append(&live_dot);
    header.append(&title);
    header.append(&open_btn);
    card.append(&header);

    // Body widgets per size
    let total_lbl = gtk::Label::new(None);
    total_lbl.set_xalign(0.0);
    total_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let active_lbl = gtk::Label::new(None);
    active_lbl.add_css_class("ringo-st-active-lbl");
    active_lbl.set_xalign(0.0);
    active_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let mut donut_area: Option<GpuStDonutChart> = None;
    let mut chart_area: Option<GpuStHourlyChart> = None;
    let rows_box = gtk::Box::new(gtk::Orientation::Vertical, if size == "large" { 4 } else { 3 });

    match size {
        "small" => {
            total_lbl.add_css_class("ringo-st-total-sm");
            total_lbl.set_max_width_chars(9);
            active_lbl.set_max_width_chars(9);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            hero.set_vexpand(true);
            hero.set_valign(gtk::Align::Center);

            let da = GpuStDonutChart::new(50, Rc::clone(&data_rc), Rc::clone(&render_style));

            let right = gtk::Box::new(gtk::Orientation::Vertical, 1);
            right.set_valign(gtk::Align::Center);
            right.set_hexpand(true);
            let cap = gtk::Label::new(Some("今日の合計"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            cap.set_ellipsize(pango::EllipsizeMode::End);
            right.append(&cap);
            right.append(&total_lbl);
            right.append(&active_lbl);

            hero.append(&da);
            hero.append(&right);
            card.append(&hero);
            card.append(&rows_box);
            donut_area = Some(da);
        }
        "medium" => {
            total_lbl.add_css_class("ringo-st-total-med");
            total_lbl.set_max_width_chars(11);
            active_lbl.set_max_width_chars(15);

            let body = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            body.set_vexpand(true);

            let left = gtk::Box::new(gtk::Orientation::Vertical, 3);
            left.set_size_request(124, -1);
            left.set_valign(gtk::Align::Center);

            let ch = GpuStHourlyChart::new(
                120,
                42,
                Rc::clone(&data_rc),
                Rc::clone(&render_style),
                false,
                false,
            );

            left.append(&total_lbl);
            left.append(&ch);
            left.append(&active_lbl);

            rows_box.set_hexpand(true);
            rows_box.set_valign(gtk::Align::Center);

            body.append(&left);
            body.append(&rows_box);
            card.append(&body);
            chart_area = Some(ch);
        }
        _ => {
            total_lbl.add_css_class("ringo-st-total-lg");
            total_lbl.set_max_width_chars(14);
            active_lbl.set_max_width_chars(24);

            let hero = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let hero_left = gtk::Box::new(gtk::Orientation::Vertical, 1);
            hero_left.set_hexpand(true);
            hero_left.set_valign(gtk::Align::Center);
            let cap = gtk::Label::new(Some("今日のスクリーンタイム"));
            cap.add_css_class("ringo-widget-caption");
            cap.set_xalign(0.0);
            hero_left.append(&cap);
            hero_left.append(&total_lbl);
            hero_left.append(&active_lbl);

            let da = GpuStDonutChart::new(54, Rc::clone(&data_rc), Rc::clone(&render_style));
            hero.append(&hero_left);
            hero.append(&da);
            card.append(&hero);

            let ch = GpuStHourlyChart::new(
                290,
                68,
                Rc::clone(&data_rc),
                Rc::clone(&render_style),
                true,
                true,
            );
            card.append(&ch);

            rows_box.set_vexpand(true);
            rows_box.set_valign(gtk::Align::Start);
            card.append(&rows_box);

            donut_area = Some(da);
            chart_area = Some(ch);
        }
    }

    let rows_cache: Rc<RefCell<Vec<WidgetAppRowHandle>>> = Rc::new(RefCell::new(Vec::new()));
    let last_sig: Rc<RefCell<Option<(bool, Vec<(String, String, bool, [u8; 3])>)>>> =
        Rc::new(RefCell::new(None));

    let last_chart_draw: Rc<Cell<Option<std::time::Instant>>> = Rc::new(Cell::new(None));
    let last_chart_style: Rc<Cell<WidgetRenderStyle>> = Rc::new(Cell::new(render_style.get()));

    let apply_snapshot = {
        let data_c = Rc::clone(&data_rc);
        let dot_c = live_dot.clone();
        let total_c = total_lbl.clone();
        let act_c = active_lbl.clone();
        let rows_c = rows_box.clone();
        let cache_c = Rc::clone(&rows_cache);
        let sig_c = Rc::clone(&last_sig);
        let rs_c = Rc::clone(&render_style);
        let donut_c = donut_area.clone();
        let chart_c = chart_area.clone();
        let chart_draw_c = Rc::clone(&last_chart_draw);
        let chart_style_c = Rc::clone(&last_chart_style);
        let sz = size.to_string();
        move |snap: &ScreenTimeStore| {
            let next = compute_widget_data(snap);
            if next.active_app_id.is_some() {
                if dot_c.has_css_class("idle") {
                    dot_c.remove_css_class("idle");
                }
                if !dot_c.has_css_class("active") {
                    dot_c.add_css_class("active");
                }
            } else {
                if dot_c.has_css_class("active") {
                    dot_c.remove_css_class("active");
                }
                if !dot_c.has_css_class("idle") {
                    dot_c.add_css_class("idle");
                }
            }

            let total_txt = if sz == "small" {
                format_duration_ja(next.total_secs)
            } else {
                format_duration_live_ja(next.total_secs)
            };
            if total_c.text().as_str() != total_txt {
                total_c.set_text(&total_txt);
            }

            let act_txt = match next.active_display_name.as_deref() {
                Some(name) if sz == "large" => format!(
                    "計測中: {name} ({})",
                    format_duration_live_ja(next.active_session_secs)
                ),
                Some(name) if sz == "medium" => format!("計測中: {name}"),
                Some(_) => "計測中".to_string(),
                None => "待機中".to_string(),
            };
            if act_c.text().as_str() != act_txt {
                act_c.set_text(&act_txt);
            }

            let rs_now = rs_c.get();
            let style_changed = rs_now != chart_style_c.get();
            rebuild_widget_app_rows(
                &rows_c,
                &cache_c,
                &sig_c,
                &next,
                &sz,
                &rs_c,
                style_changed,
            );
            let top_sig_changed = {
                let prev = data_c.borrow();
                prev.active_app_id != next.active_app_id
                    || prev.ranked_apps.len().min(5) != next.ranked_apps.len().min(5)
                    || prev
                        .ranked_apps
                        .iter()
                        .take(5)
                        .zip(next.ranked_apps.iter().take(5))
                        .any(|(a, b)| {
                            a.app_id != b.app_id
                                || a.is_active != b.is_active
                                || a.color_rgb != b.color_rgb
                                || (a.share * 100.0).round() as i32
                                    != (b.share * 100.0).round() as i32
                        })
            };
            let time_due = chart_draw_c
                .get()
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
            *data_c.borrow_mut() = next;
            if style_changed || top_sig_changed || time_due {
                chart_style_c.set(rs_now);
                chart_draw_c.set(Some(std::time::Instant::now()));
                if let Some(ref d) = donut_c {
                    d.queue_draw();
                }
                if let Some(ref c) = chart_c {
                    c.queue_draw();
                }
            }
        }
    };

    apply_snapshot(&screen_time::snapshot());

    let mut last_rev = screen_time::revision();
    let mut last_style = render_style.get();
    let card_w = card.downgrade();
    let rs_poll = Rc::clone(&render_style);
    glib::timeout_add_local(Duration::from_millis(500), move || {
        let Some(card_c) = card_w.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if !card_c.is_mapped() {
            return glib::ControlFlow::Continue;
        }
        let rev = screen_time::revision();
        let st = rs_poll.get();
        if rev != last_rev || st != last_style {
            last_rev = rev;
            last_style = st;
            apply_snapshot(&screen_time::snapshot());
        }
        glib::ControlFlow::Continue
    });
}
