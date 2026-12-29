//! Fan Studio Cairo Sparkline & interactive CurveEditor matching `widgets.py`.

use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;

use adw::prelude::*;
use app_common::{clear_box, make_box, make_label};

use crate::scale::scaled_i32;

#[derive(Clone)]
pub struct Sparkline {
    pub widget: gtk::DrawingArea,
    values: Rc<RefCell<Vec<Option<f64>>>>,
}

impl Sparkline {
    pub fn new() -> Self {
        let widget = gtk::DrawingArea::builder()
            .content_width(0)
            .content_height(52)
            .hexpand(true)
            .build();
        widget.add_css_class("sm-accent-canvas");
        let values: Rc<RefCell<Vec<Option<f64>>>> = Rc::new(RefCell::new(Vec::new()));
        let vals_c = values.clone();
        widget.set_draw_func(move |w, cr, width, height| {
            Self::draw(w, cr, width, height, &vals_c.borrow());
        });
        Self { widget, values }
    }

    pub fn set_scale(&self, scale: f64) {
        let target = scaled_i32(52, scale, 34);
        if self.widget.content_height() != target {
            self.widget.set_content_height(target);
        }
    }

    pub fn set_values(&self, vals: &[Option<f64>]) {
        let mut stored = self.values.borrow_mut();
        stored.clear();
        let start = vals.len().saturating_sub(120);
        for &v in &vals[start..] {
            stored.push(v.filter(|x| x.is_finite()));
        }
        self.widget.queue_draw();
    }

    fn draw(w: &gtk::DrawingArea, cr: &cairo::Context, width: i32, height: i32, vals: &[Option<f64>]) {
        if width < 10 || height < 10 || vals.is_empty() {
            return;
        }
        let mut mn = f64::INFINITY;
        let mut mx = f64::NEG_INFINITY;
        for v in vals.iter().flatten() {
            mn = mn.min(*v);
            mx = mx.max(*v);
        }
        if !mn.is_finite() {
            return;
        }
        if (mx - mn).abs() < f64::EPSILON {
            mn -= 1.0;
            mx += 1.0;
        }
        let wf = width as f64;
        let hf = height as f64;
        let pad = 3.0;
        let bottom = hf - pad;
        let x_step = if vals.len() > 1 {
            (wf - 2.0 * pad) / ((vals.len() - 1) as f64)
        } else {
            0.0
        };
        let y_scale = (hf - 2.0 * pad) / (mx - mn);

        let ac = w.color();
        let (r, g, b) = (ac.red() as f64, ac.green() as f64, ac.blue() as f64);

        let mut runs: Vec<Vec<(f64, f64)>> = Vec::new();
        let mut run: Vec<(f64, f64)> = Vec::new();
        for (i, v_opt) in vals.iter().enumerate() {
            let Some(v) = v_opt else {
                if !run.is_empty() {
                    runs.push(std::mem::take(&mut run));
                }
                continue;
            };
            let x = pad + (i as f64) * x_step;
            let y = pad + (mx - *v) * y_scale;
            run.push((x, y));
        }
        if !run.is_empty() {
            runs.push(run);
        }

        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        let grad = cairo::LinearGradient::new(0.0, pad, 0.0, bottom);
        grad.add_color_stop_rgba(0.0, r, g, b, 0.22);
        grad.add_color_stop_rgba(1.0, r, g, b, 0.0);

        for seg in &runs {
            if seg.len() >= 2 {
                cr.move_to(seg[0].0, bottom);
                for &(x, y) in seg {
                    cr.line_to(x, y);
                }
                cr.line_to(seg.last().unwrap().0, bottom);
                cr.close_path();
                let _ = cr.set_source(&grad);
                let _ = cr.fill();

                cr.set_source_rgba(r, g, b, 0.95);
                cr.set_line_width(2.0);
                cr.move_to(seg[0].0, seg[0].1);
                for &(x, y) in &seg[1..] {
                    cr.line_to(x, y);
                }
                let _ = cr.stroke();
            }
        }
        if let Some(last) = runs.last().and_then(|s| s.last()) {
            cr.set_source_rgba(r, g, b, 1.0);
            cr.arc(last.0, last.1, 2.5, 0.0, TAU);
            let _ = cr.fill();
        }
    }
}

struct SpinRow {
    temp: gtk::SpinButton,
    duty: gtk::SpinButton,
    remove_btn: gtk::Button,
}

pub struct CurveEditor {
    pub widget: gtk::Box,
    minimum_percent: f64,
    points: RefCell<Vec<[f64; 2]>>,
    rows: RefCell<Vec<SpinRow>>,
    busy: Cell<bool>,
    drag_index: Cell<Option<usize>>,
    drag_origin: Cell<(f64, f64)>,
    plot: gtk::DrawingArea,
    rows_box: gtk::Box,
    add_button: gtk::Button,
    on_change: Option<Rc<dyn Fn(Vec<[f64; 2]>)>>,
}

impl CurveEditor {
    pub fn new(points: Option<Vec<[f64; 2]>>, minimum_percent: i64) -> Rc<Self> {
        let min_p = minimum_percent as f64;
        let widget = make_box(true, 10, "");
        let plot_frame = make_box(true, 0, "sm-plot-frame");
        let plot = gtk::DrawingArea::builder()
            .content_width(0)
            .content_height(250)
            .hexpand(true)
            .build();
        plot.add_css_class("sm-accent-canvas");
        plot_frame.append(&plot);
        widget.append(&plot_frame);
        widget.append(&make_label(
            "クリックで追加・ドラッグで移動・右クリックで削除",
            "sm-caption",
            true,
            false,
            false,
        ));
        let rows_box = make_box(true, 6, "");
        widget.append(&rows_box);
        let add_button = gtk::Button::with_label("点を追加");
        add_button.set_halign(gtk::Align::Start);
        widget.append(&add_button);

        let editor = Rc::new(Self {
            widget,
            minimum_percent: min_p,
            points: RefCell::new(Vec::new()),
            rows: RefCell::new(Vec::new()),
            busy: Cell::new(false),
            drag_index: Cell::new(None),
            drag_origin: Cell::new((0.0, 0.0)),
            plot: plot.clone(),
            rows_box,
            add_button: add_button.clone(),
            on_change: None,
        });

        {
            let ed = editor.clone();
            add_button.connect_clicked(move |_| ed.add_point_btn());
        }
        {
            let ed = editor.clone();
            plot.set_draw_func(move |w, cr, width, height| ed.draw_plot(w, cr, width, height));
        }

        let gc = gtk::GestureClick::new();
        gc.set_button(0);
        {
            let ed = editor.clone();
            let g_ref = gc.clone();
            gc.connect_pressed(move |_, _n, x, y| ed.on_click(&g_ref, x, y));
        }
        plot.add_controller(gc);

        let gd = gtk::GestureDrag::new();
        gd.set_button(1);
        {
            let ed = editor.clone();
            gd.connect_drag_begin(move |_, x, y| ed.on_drag_begin(x, y));
        }
        {
            let ed = editor.clone();
            gd.connect_drag_update(move |_, dx, dy| ed.on_drag_update(dx, dy));
        }
        {
            let ed = editor.clone();
            gd.connect_drag_end(move |_, _, _| ed.drag_index.set(None));
        }
        plot.add_controller(gd);

        let default_pts = vec![[30.0, 50.0f64.max(min_p)], [80.0, 100.0]];
        let _ = editor.set_points(points.unwrap_or(default_pts));
        editor
    }

    pub fn get_points(&self) -> Vec<[f64; 2]> {
        self.points.borrow().clone()
    }

    pub fn set_points(self: &Rc<Self>, pts_in: Vec<[f64; 2]>) -> Result<(), String> {
        if !(2..=16).contains(&pts_in.len()) {
            return Err("Invalid points count".into());
        }
        for &[t, d] in &pts_in {
            if !t.is_finite() || !d.is_finite() {
                return Err("Non-finite".into());
            }
            if !(0.0..=125.0).contains(&t) {
                return Err("Temp out of range".into());
            }
            if !(self.minimum_percent..=100.0).contains(&d) {
                return Err("Duty out of range".into());
            }
        }
        let mut pts = pts_in;
        pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
        for i in 0..pts.len() - 1 {
            if pts[i + 1][0] - pts[i][0] < 1.0 {
                return Err("Delta temp < 1".into());
            }
            if pts[i + 1][1] < pts[i][1] {
                return Err("Duty decreasing".into());
            }
        }
        *self.points.borrow_mut() = pts;
        self.sync(true, false);
        Ok(())
    }

    fn sync(self: &Rc<Self>, rebuild: bool, emit: bool) {
        self.busy.set(true);
        let pts_len = self.points.borrow().len();
        let need_rebuild = rebuild || self.rows.borrow().len() != pts_len;
        if need_rebuild {
            clear_box(&self.rows_box);
            self.rows.borrow_mut().clear();
            let pts_snap = self.points.borrow().clone();
            for (i, &[t, d]) in pts_snap.iter().enumerate() {
                let row = make_box(false, 6, "");
                row.set_valign(gtk::Align::Center);
                let idx_lbl = make_label(&format!("#{}", i + 1), "sm-caption", false, false, false);
                idx_lbl.set_width_chars(3);
                row.append(&idx_lbl);

                let ts = gtk::SpinButton::with_range(0.0, 125.0, 1.0);
                ts.set_digits(1);
                ts.set_value(t);
                {
                    let ed = self.clone();
                    ts.connect_value_changed(move |w| {
                        let d_val = ed
                            .rows
                            .borrow()
                            .get(i)
                            .map(|r| r.duty.value())
                            .unwrap_or(50.0);
                        ed.move_point(i, w.value(), d_val);
                    });
                }
                row.append(&ts);
                row.append(&make_label("°C", "sm-muted", false, false, false));

                let ds = gtk::SpinButton::with_range(self.minimum_percent, 100.0, 1.0);
                ds.set_digits(1);
                ds.set_value(d);
                {
                    let ed = self.clone();
                    ds.connect_value_changed(move |w| {
                        let t_val = ed
                            .rows
                            .borrow()
                            .get(i)
                            .map(|r| r.temp.value())
                            .unwrap_or(30.0);
                        ed.move_point(i, t_val, w.value());
                    });
                }
                row.append(&ds);
                row.append(&make_label("%", "sm-muted", false, false, false));

                let rb = gtk::Button::from_icon_name("list-remove-symbolic");
                rb.add_css_class("flat");
                rb.add_css_class("circular");
                {
                    let ed = self.clone();
                    rb.connect_clicked(move |_| ed.remove_point(i));
                }
                row.append(&rb);
                self.rows_box.append(&row);
                self.rows.borrow_mut().push(SpinRow {
                    temp: ts,
                    duty: ds,
                    remove_btn: rb,
                });
            }
        }

        let pts = self.points.borrow();
        for (i, r) in self.rows.borrow().iter().enumerate() {
            if let Some(&[t, d]) = pts.get(i) {
                r.temp.set_value(t);
                r.duty.set_value(d);
                r.remove_btn.set_sensitive(pts.len() > 2);
            }
        }
        let can_add = pts.len() < 16 && pts.windows(2).any(|w| w[1][0] - w[0][0] >= 2.0);
        self.add_button.set_sensitive(can_add);
        let pts_copy = pts.clone();
        drop(pts);
        self.busy.set(false);
        self.plot.queue_draw();
        if emit {
            if let Some(ref cb) = self.on_change {
                cb(pts_copy);
            }
        }
    }

    fn move_point(self: &Rc<Self>, idx: usize, temp: f64, duty: f64) {
        if self.busy.get() {
            return;
        }
        let mut pts = self.points.borrow_mut();
        if idx >= pts.len() {
            return;
        }
        let lower = if idx > 0 { pts[idx - 1][0] + 1.0 } else { 0.0 };
        let upper = if idx + 1 < pts.len() {
            pts[idx + 1][0] - 1.0
        } else {
            125.0
        };
        let t = temp.clamp(lower, upper);
        let prev_d = if idx > 0 {
            pts[idx - 1][1]
        } else {
            self.minimum_percent
        };
        let next_d = if idx + 1 < pts.len() {
            pts[idx + 1][1]
        } else {
            100.0
        };
        let d = duty.clamp(prev_d, next_d);
        pts[idx] = [t, d];
        drop(pts);
        self.sync(false, true);
    }

    fn remove_point(self: &Rc<Self>, idx: usize) {
        let mut pts = self.points.borrow_mut();
        if pts.len() > 2 && idx < pts.len() {
            pts.remove(idx);
            drop(pts);
            self.sync(true, true);
        }
    }

    fn insert_point(self: &Rc<Self>, temp: f64, duty: f64) {
        let mut pts = self.points.borrow_mut();
        if pts.len() >= 16 {
            return;
        }
        let idx = pts.iter().position(|p| p[0] > temp).unwrap_or(pts.len());
        if idx > 0 && (pts[idx - 1][0] - temp).abs() < 1.0 {
            return;
        }
        if idx < pts.len() && (pts[idx][0] - temp).abs() < 1.0 {
            return;
        }
        let prev_d = if idx > 0 {
            pts[idx - 1][1]
        } else {
            self.minimum_percent
        };
        let next_d = if idx < pts.len() { pts[idx][1] } else { 100.0 };
        let d = duty.clamp(prev_d, next_d);
        pts.insert(idx, [temp, d]);
        drop(pts);
        self.sync(true, true);
    }

    fn add_point_btn(self: &Rc<Self>) {
        let (max_gap, mid_t, mid_d) = {
            let pts = self.points.borrow();
            if pts.len() >= 16 {
                return;
            }
            let mut max_g = -1.0;
            let mut mt = 0.0;
            let mut md = 0.0;
            for w in pts.windows(2) {
                let g = w[1][0] - w[0][0];
                if g >= 2.0 && g > max_g {
                    max_g = g;
                    mt = (w[0][0] + w[1][0]) / 2.0;
                    md = (w[0][1] + w[1][1]) / 2.0;
                }
            }
            (max_g, mt, md)
        };
        if max_gap >= 2.0 {
            self.insert_point(mid_t, mid_d);
        }
    }

    fn bounds(&self) -> (f64, f64) {
        let pts = self.points.borrow();
        if pts.is_empty() {
            return (20.0, 90.0);
        }
        let mn = pts.iter().map(|p| p[0]).fold(20.0f64, f64::min);
        let mx = pts.iter().map(|p| p[0]).fold(90.0f64, f64::max);
        (mn, mx)
    }

    fn plot_margins(w: f64, h: f64) -> (f64, f64, f64, f64) {
        if w < 360.0 || h < 200.0 {
            (36.0, 12.0, 14.0, 32.0)
        } else {
            (45.0, 16.0, 18.0, 38.0)
        }
    }

    fn xy(&self, temp: f64, duty: f64, w: f64, h: f64) -> Option<(f64, f64)> {
        let (mn, mx) = self.bounds();
        let (l, r, t, b) = Self::plot_margins(w, h);
        let pw = w - l - r;
        let ph = h - t - b;
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let x = l + (temp - mn) / (mx - mn) * pw;
        let y = t + (100.0 - duty) / 70.0 * ph;
        Some((x, y))
    }

    fn value_at(&self, x: f64, y: f64, w: f64, h: f64) -> Option<(f64, f64)> {
        let (mn, mx) = self.bounds();
        let (l, r, t, b) = Self::plot_margins(w, h);
        let pw = w - l - r;
        let ph = h - t - b;
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let temp = mn + (x - l) / pw * (mx - mn);
        let duty = 100.0 - (y - t) / ph * 70.0;
        Some((temp, duty))
    }

    fn nearest(&self, x: f64, y: f64) -> Option<usize> {
        let w = self.plot.width() as f64;
        let h = self.plot.height() as f64;
        let mut best_i = None;
        let mut best_d = 12.0;
        for (i, p) in self.points.borrow().iter().enumerate() {
            let Some((px, py)) = self.xy(p[0], p[1], w, h) else {
                continue;
            };
            let dist = (px - x).hypot(py - y);
            if dist < best_d {
                best_d = dist;
                best_i = Some(i);
            }
        }
        best_i
    }

    fn on_click(self: &Rc<Self>, gesture: &gtk::GestureClick, x: f64, y: f64) {
        let w = self.plot.width() as f64;
        let h = self.plot.height() as f64;
        let (l, r, t, b) = Self::plot_margins(w, h);
        if x < l || x > w - r || y < t || y > h - b {
            return;
        }
        let idx = self.nearest(x, y);
        let btn = gesture.current_button();
        if btn == 3 {
            if let Some(i) = idx {
                self.remove_point(i);
            }
        } else if btn == 1 && idx.is_none() {
            if let Some((temp, duty)) = self.value_at(x, y, w, h) {
                self.insert_point(temp, duty);
            }
        }
    }

    fn on_drag_begin(&self, x: f64, y: f64) {
        self.drag_index.set(self.nearest(x, y));
        self.drag_origin.set((x, y));
    }

    fn on_drag_update(self: &Rc<Self>, dx: f64, dy: f64) {
        let Some(idx) = self.drag_index.get() else {
            return;
        };
        let w = self.plot.width() as f64;
        let h = self.plot.height() as f64;
        let (l, r, t, b) = Self::plot_margins(w, h);
        let (ox, oy) = self.drag_origin.get();
        let nx = (ox + dx).clamp(l, w - r);
        let ny = (oy + dy).clamp(t, h - b);
        if let Some((t_val, d)) = self.value_at(nx, ny, w, h) {
            self.move_point(idx, t_val, d);
        }
    }

    fn draw_plot(&self, widget: &gtk::DrawingArea, cr: &cairo::Context, width: i32, height: i32) {
        if width < 10 || height < 10 {
            return;
        }
        let w = width as f64;
        let h = height as f64;
        let (mn, mx) = self.bounds();
        let (l, r, t, b) = Self::plot_margins(w, h);
        let pw = w - l - r;
        let ph = h - t - b;
        if pw <= 0.0 || ph <= 0.0 {
            return;
        }
        let fg = self.widget.color();
        let ac = widget.color();
        let (ar, ag, ab) = (ac.red() as f64, ac.green() as f64, ac.blue() as f64);

        cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.10);
        cr.set_line_width(1.0);
        for temp in (20..=90).step_by(10) {
            let x = l + (temp as f64 - mn) / (mx - mn) * pw;
            cr.move_to(x, t);
            cr.line_to(x, t + ph);
        }
        for duty in (30..=100).step_by(10) {
            let y = t + (100.0 - duty as f64) / 70.0 * ph;
            cr.move_to(l, y);
            cr.line_to(l + pw, y);
        }
        let _ = cr.stroke();

        cr.select_font_face("Geist", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        let font_size = if pw < 280.0 || ph < 150.0 { 9.5 } else { 10.5 };
        cr.set_font_size(font_size);
        cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.62);
        cr.set_line_width(1.0);
        let temp_label_step = if pw < 280.0 { 20 } else { 10 };
        let duty_label_step = if ph < 150.0 { 20 } else { 10 };
        for temp in (20..=90).step_by(10) {
            let x = l + (temp as f64 - mn) / (mx - mn) * pw;
            cr.move_to(x, t + ph);
            cr.line_to(x, t + ph + 4.0);
            if (temp - 20) % temp_label_step == 0 {
                cr.move_to(x - 7.0, t + ph + 14.0);
                let _ = cr.show_text(&temp.to_string());
            }
        }
        for duty in (30..=100).step_by(10) {
            let y = t + (100.0 - duty as f64) / 70.0 * ph;
            cr.move_to(l - 4.0, y);
            cr.line_to(l, y);
            if duty_label_step == 10 || duty % 20 == 0 {
                cr.move_to((l - 26.0).max(2.0), y + 3.5);
                let _ = cr.show_text(&duty.to_string());
            }
        }
        let _ = cr.stroke();
        cr.move_to(l + pw / 2.0 - 6.0, h - 5.0);
        let _ = cr.show_text("°C");
        cr.move_to(4.0, t + ph / 2.0 + 4.0);
        let _ = cr.show_text("%");

        let pts = self.points.borrow();
        if pts.is_empty() {
            return;
        }
        let coords: Vec<(f64, f64)> = pts
            .iter()
            .filter_map(|p| self.xy(p[0], p[1], w, h))
            .collect();
        if coords.len() >= 2 {
            let base_y = t + ph;
            let grad = cairo::LinearGradient::new(0.0, t, 0.0, base_y);
            grad.add_color_stop_rgba(0.0, ar, ag, ab, 0.22);
            grad.add_color_stop_rgba(1.0, ar, ag, ab, 0.0);
            cr.move_to(coords[0].0, base_y);
            for &(x, y) in &coords {
                cr.line_to(x, y);
            }
            cr.line_to(coords.last().unwrap().0, base_y);
            cr.close_path();
            let _ = cr.set_source(&grad);
            let _ = cr.fill();

            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_line_width(2.5);
            cr.set_source_rgba(ar, ag, ab, 0.96);
            cr.move_to(coords[0].0, coords[0].1);
            for &(x, y) in &coords[1..] {
                cr.line_to(x, y);
            }
            let _ = cr.stroke();
        }
        let active_idx = self.drag_index.get();
        let is_dark = adw::StyleManager::default().is_dark();
        let (dr, dg, db) = if is_dark {
            (0.11, 0.12, 0.15)
        } else {
            (1.0, 1.0, 1.0)
        };
        for (i, &(x, y)) in coords.iter().enumerate() {
            let outer_r = if active_idx == Some(i) { 7.0 } else { 5.5 };
            cr.set_source_rgba(ar, ag, ab, 1.0);
            cr.arc(x, y, outer_r, 0.0, TAU);
            let _ = cr.fill();

            cr.set_source_rgba(dr, dg, db, 1.0);
            cr.arc(x, y, 2.5, 0.0, TAU);
            let _ = cr.fill();
        }
    }
}
