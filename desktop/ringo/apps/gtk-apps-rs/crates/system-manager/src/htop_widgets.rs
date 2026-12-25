//! Graphical Cairo visualization widgets for the integrated htop activity view.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::rc::Rc;

use adw::prelude::*;

use crate::htop_core::{CpuBreakdown, CpuCoreUsage};

const HISTORY_LEN: usize = 120;

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -0.5 * PI, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, 0.5 * PI);
    cr.arc(x + r, y + h - r, r, 0.5 * PI, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

/// Palette matching system-manager's macOS Tahoe Light / Dark theme tokens.
pub struct HtopPalette {
    pub user: (f64, f64, f64),
    pub system: (f64, f64, f64),
    pub nice: (f64, f64, f64),
    pub iowait: (f64, f64, f64),
    pub irq: (f64, f64, f64),
    pub mem_used: (f64, f64, f64),
    pub mem_buf: (f64, f64, f64),
    pub mem_shared: (f64, f64, f64),
    pub mem_cache: (f64, f64, f64),
    pub swap_used: (f64, f64, f64),
    pub swap_cached: (f64, f64, f64),
    pub track: (f64, f64, f64, f64),
}

impl HtopPalette {
    pub fn current() -> Self {
        if adw::StyleManager::default().is_dark() {
            Self {
                user: (0.19, 0.82, 0.35),       // green
                system: (1.00, 0.27, 0.23),     // red
                nice: (0.04, 0.52, 1.00),       // blue
                iowait: (1.00, 0.62, 0.04),     // orange
                irq: (0.49, 0.48, 1.00),        // indigo
                mem_used: (0.25, 0.78, 0.88),   // teal
                mem_buf: (0.04, 0.52, 1.00),    // blue
                mem_shared: (0.49, 0.48, 1.00), // indigo
                mem_cache: (1.00, 0.62, 0.04),  // orange
                swap_used: (1.00, 0.62, 0.04),  // orange
                swap_cached: (0.49, 0.48, 1.00),
                track: (0.46, 0.46, 0.50, 0.26),
            }
        } else {
            Self {
                user: (0.20, 0.78, 0.35),       // green
                system: (1.00, 0.22, 0.24),     // red
                nice: (0.00, 0.53, 1.00),       // blue
                iowait: (1.00, 0.55, 0.16),     // orange
                irq: (0.35, 0.34, 0.84),        // indigo
                mem_used: (0.19, 0.69, 0.78),   // teal
                mem_buf: (0.00, 0.53, 1.00),    // blue
                mem_shared: (0.35, 0.34, 0.84), // indigo
                mem_cache: (1.00, 0.55, 0.16),  // orange
                swap_used: (1.00, 0.55, 0.16),  // orange
                swap_cached: (0.35, 0.34, 0.84),
                track: (0.46, 0.46, 0.50, 0.14),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Per-core CPU stacked bar grid with interactive tooltips
// ---------------------------------------------------------------------------

type CoreHitbox = (f64, f64, f64, f64, CpuCoreUsage);

pub struct CpuCoresCanvas {
    pub widget: gtk::DrawingArea,
    data: Rc<RefCell<CpuBreakdown>>,
    compact: bool,
}

impl CpuCoresCanvas {
    pub fn new(compact: bool) -> Self {
        let widget = gtk::DrawingArea::builder()
            .hexpand(true)
            .content_height(if compact { 60 } else { 96 })
            .has_tooltip(true)
            .build();
        let data = Rc::new(RefCell::new(CpuBreakdown::default()));
        let hitboxes: Rc<RefCell<Vec<CoreHitbox>>> = Rc::new(RefCell::new(Vec::new()));

        {
            let d = data.clone();
            let hb = hitboxes.clone();
            widget.set_draw_func(move |w, cr, width, height| {
                Self::draw(w, cr, width, height, &d.borrow(), &mut hb.borrow_mut(), compact);
            });
        }

        {
            let hb = hitboxes.clone();
            widget.connect_query_tooltip(move |_w, x, y, _kb, tooltip| {
                let xf = x as f64;
                let yf = y as f64;
                for (rx, ry, rw, rh, core) in hb.borrow().iter() {
                    if xf >= *rx && xf <= rx + rw && yf >= *ry && yf <= ry + rh {
                        let title = match core.id {
                            Some(id) => format!("CPU {id}"),
                            None => "CPU 合計".to_string(),
                        };
                        let freq = match core.freq_mhz {
                            Some(m) => format!("   {:.2} GHz", m as f64 / 1000.0),
                            None => String::new(),
                        };
                        let text = format!(
                            "{title}{freq}\n\
                             合計: {:.1}%\n\
                             ユーザー: {:.1}%  /  システム: {:.1}%\n\
                             Nice: {:.1}%  /  I/O 待機: {:.1}%  /  IRQ: {:.1}%",
                            core.active_pct,
                            core.user_pct,
                            core.system_pct,
                            core.nice_pct,
                            core.iowait_pct,
                            core.irq_pct
                        );
                        tooltip.set_text(Some(&text));
                        return true;
                    }
                }
                false
            });
        }

        Self {
            widget,
            data,
            compact,
        }
    }

    pub fn set_data(&self, breakdown: &CpuBreakdown) {
        let count = breakdown.cores.len().max(1);
        let cols = Self::column_count(count, self.compact);
        let rows = count.div_ceil(cols);
        let row_h = if self.compact { 17 } else { 20 };
        let desired = (rows as i32) * row_h + 6;
        let min_h = if self.compact { 44 } else { 64 };
        let target = desired.max(min_h).min(if self.compact { 150 } else { 240 });
        if self.widget.content_height() != target {
            self.widget.set_content_height(target);
        }
        *self.data.borrow_mut() = breakdown.clone();
        self.widget.queue_draw();
    }

    fn column_count(count: usize, compact: bool) -> usize {
        if compact {
            if count <= 4 {
                2
            } else if count <= 16 {
                4
            } else if count <= 32 {
                4
            } else {
                8
            }
        } else if count <= 2 {
            1
        } else if count <= 8 {
            2
        } else if count <= 16 {
            2
        } else if count <= 32 {
            4
        } else {
            4
        }
    }

    fn draw(
        widget: &gtk::DrawingArea,
        cr: &cairo::Context,
        width: i32,
        height: i32,
        data: &CpuBreakdown,
        hitboxes: &mut Vec<CoreHitbox>,
        compact: bool,
    ) {
        hitboxes.clear();
        let w = width as f64;
        let h = height as f64;
        if w <= 8.0 || h <= 8.0 {
            return;
        }
        let cores = &data.cores;
        if cores.is_empty() {
            return;
        }

        let pal = HtopPalette::current();
        let fg = widget.color();
        let cols = Self::column_count(cores.len(), compact);
        let rows = cores.len().div_ceil(cols);
        let col_gap = if compact { 10.0 } else { 14.0 };
        let row_gap = if compact { 4.0 } else { 6.0 };
        let cell_w = ((w - col_gap * (cols.saturating_sub(1) as f64)) / cols as f64).max(40.0);
        let cell_h = ((h - row_gap * (rows.saturating_sub(1) as f64)) / rows as f64).max(10.0);

        let label_w = if compact { 20.0 } else { 24.0 };
        let pct_w = if compact { 33.0 } else { 38.0 };
        let freq_w = if !compact && cell_w >= 210.0 { 44.0 } else { 0.0 };
        let bar_h = (cell_h - 4.0).clamp(5.0, if compact { 7.0 } else { 8.0 });

        cr.select_font_face("Fira Mono", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        let font_size = if compact { 9.5 } else { 10.0 };
        cr.set_font_size(font_size);

        for (i, core) in cores.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let x = col as f64 * (cell_w + col_gap);
            let y = row as f64 * (cell_h + row_gap);
            let cy = y + cell_h * 0.5;
            hitboxes.push((x, y, cell_w, cell_h, core.clone()));

            // Core index label
            cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.62);
            let id_text = match core.id {
                Some(id) => format!("{id:>2}"),
                None => "Σ".to_string(),
            };
            cr.move_to(x, cy + font_size * 0.35);
            let _ = cr.show_text(&id_text);

            // Track
            let bx = x + label_w;
            let bw = (cell_w - label_w - pct_w - freq_w - 6.0).max(16.0);
            let by = cy - bar_h * 0.5;
            rounded_rect(cr, bx, by, bw, bar_h, bar_h * 0.5);
            cr.set_source_rgba(pal.track.0, pal.track.1, pal.track.2, pal.track.3);
            let _ = cr.fill();

            // Stacked segments inside rounded clip
            cr.save().ok();
            rounded_rect(cr, bx, by, bw, bar_h, bar_h * 0.5);
            cr.clip();
            let mut cursor = bx;
            for (pct, rgb) in [
                (core.user_pct, pal.user),
                (core.system_pct, pal.system),
                (core.nice_pct, pal.nice),
                (core.iowait_pct, pal.iowait),
                (core.irq_pct, pal.irq),
            ] {
                if pct <= 0.05 {
                    continue;
                }
                let seg_w = ((pct / 100.0) * bw).max(1.2).min(bx + bw - cursor);
                if seg_w <= 0.0 {
                    continue;
                }
                cr.set_source_rgba(rgb.0, rgb.1, rgb.2, 0.92);
                cr.rectangle(cursor, by, seg_w, bar_h);
                let _ = cr.fill();
                cursor += seg_w;
            }
            cr.restore().ok();

            // Percentage
            let pct_txt = format!("{:4.0}%", core.active_pct.clamp(0.0, 100.0));
            let px = bx + bw + 4.0;
            if core.active_pct >= 85.0 {
                cr.set_source_rgba(pal.system.0, pal.system.1, pal.system.2, 0.95);
            } else if core.active_pct >= 60.0 {
                cr.set_source_rgba(pal.iowait.0, pal.iowait.1, pal.iowait.2, 0.95);
            } else {
                cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.85);
            }
            cr.move_to(px, cy + font_size * 0.35);
            let _ = cr.show_text(&pct_txt);

            // Optional GHz frequency
            if freq_w > 0.0 {
                if let Some(mhz) = core.freq_mhz {
                    cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.48);
                    cr.move_to(px + pct_w, cy + font_size * 0.35);
                    let _ = cr.show_text(&format!("{:.1}G", mhz as f64 / 1000.0));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reusable rounded pill stacked bar (Memory / Swap)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct BarSegment {
    pub frac: f64,
    pub rgb: (f64, f64, f64),
}

pub struct StackedBarCanvas {
    pub widget: gtk::DrawingArea,
    segments: Rc<RefCell<Vec<BarSegment>>>,
}

impl StackedBarCanvas {
    pub fn new(height_px: i32) -> Self {
        let widget = gtk::DrawingArea::builder()
            .hexpand(true)
            .content_height(height_px)
            .build();
        let segments: Rc<RefCell<Vec<BarSegment>>> = Rc::new(RefCell::new(Vec::new()));
        let segs_c = segments.clone();
        widget.set_draw_func(move |_w, cr, width, height| {
            Self::draw(cr, width, height, &segs_c.borrow());
        });
        Self { widget, segments }
    }

    pub fn set_segments(&self, segs: Vec<BarSegment>) {
        *self.segments.borrow_mut() = segs;
        self.widget.queue_draw();
    }

    fn draw(cr: &cairo::Context, width: i32, height: i32, segs: &[BarSegment]) {
        let w = width as f64;
        let h = height as f64;
        if w <= 2.0 || h <= 2.0 {
            return;
        }
        let pal = HtopPalette::current();
        let r = h * 0.5;
        rounded_rect(cr, 0.0, 0.0, w, h, r);
        cr.set_source_rgba(pal.track.0, pal.track.1, pal.track.2, pal.track.3);
        let _ = cr.fill();

        cr.save().ok();
        rounded_rect(cr, 0.0, 0.0, w, h, r);
        cr.clip();
        let mut cursor = 0.0;
        for seg in segs {
            let f = seg.frac.clamp(0.0, 1.0);
            if f <= 0.001 {
                continue;
            }
            let sw = (f * w).min(w - cursor);
            if sw <= 0.0 {
                continue;
            }
            cr.set_source_rgba(seg.rgb.0, seg.rgb.1, seg.rgb.2, 0.92);
            cr.rectangle(cursor, 0.0, sw, h);
            let _ = cr.fill();
            cursor += sw;
        }
        cr.restore().ok();
    }
}

// ---------------------------------------------------------------------------
// 120-sample CPU / Memory / Swap history graph
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct HistorySample {
    pub cpu_total: f64,
    pub cpu_system: f64,
    pub mem_pct: f64,
    pub swap_pct: f64,
}

pub struct ResourceHistoryGraph {
    pub widget: gtk::DrawingArea,
    history: Rc<RefCell<VecDeque<HistorySample>>>,
}

impl ResourceHistoryGraph {
    pub fn new() -> Self {
        let widget = gtk::DrawingArea::builder()
            .content_height(155)
            .hexpand(true)
            .build();
        let history: Rc<RefCell<VecDeque<HistorySample>>> =
            Rc::new(RefCell::new(VecDeque::with_capacity(HISTORY_LEN)));
        let h_c = history.clone();
        widget.set_draw_func(move |w, cr, width, height| {
            Self::draw(w, cr, width, height, &h_c.borrow());
        });
        Self { widget, history }
    }

    pub fn push(&self, sample: HistorySample) {
        let mut h = self.history.borrow_mut();
        if h.len() >= HISTORY_LEN {
            h.pop_front();
        }
        h.push_back(sample);
        self.widget.queue_draw();
    }

    fn draw(
        widget: &gtk::DrawingArea,
        cr: &cairo::Context,
        width: i32,
        height: i32,
        values: &VecDeque<HistorySample>,
    ) {
        let w = width as f64;
        let h = height as f64;
        let pad_l = 36.0;
        let pad_r = 10.0;
        let top = 12.0;
        let bottom = h - 20.0;
        let plot_w = (w - pad_l - pad_r).max(1.0);
        let plot_h = (bottom - top).max(1.0);

        let fg = widget.color();
        let pal = HtopPalette::current();

        // Grid lines + Y labels (0 / 25 / 50 / 75 / 100%)
        cr.select_font_face("Geist", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_font_size(10.0);
        cr.set_line_width(1.0);
        for pct in [0, 25, 50, 75, 100] {
            let y = bottom - (pct as f64 / 100.0) * plot_h;
            cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.09);
            cr.move_to(pad_l, y);
            cr.line_to(w - pad_r, y);
            let _ = cr.stroke();

            cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.52);
            let txt = format!("{pct}%");
            cr.move_to(4.0, y + 3.5);
            let _ = cr.show_text(&txt);
        }

        // X labels
        cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.50);
        cr.move_to(pad_l, h - 3.0);
        let _ = cr.show_text("過去 120 サンプル");
        cr.move_to((w - pad_r - 26.0).max(pad_l), h - 3.0);
        let _ = cr.show_text("現在");

        if values.is_empty() {
            return;
        }

        let len = values.len();
        let x_for = |i: usize| -> f64 {
            let offset = HISTORY_LEN.saturating_sub(len) + i;
            pad_l + (offset as f64 / (HISTORY_LEN - 1) as f64) * plot_w
        };
        let y_for = |pct: f64| -> f64 { bottom - (pct.clamp(0.0, 100.0) / 100.0) * plot_h };

        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);

        let draw_area_line = |extractor: fn(&HistorySample) -> f64,
                              rgb: (f64, f64, f64),
                              fill_alpha: f64,
                              line_width: f64| {
            let pts: Vec<(f64, f64)> = values
                .iter()
                .enumerate()
                .map(|(i, s)| (x_for(i), y_for(extractor(s))))
                .collect();
            if pts.len() >= 2 && fill_alpha > 0.0 {
                let grad = cairo::LinearGradient::new(0.0, top, 0.0, bottom);
                grad.add_color_stop_rgba(0.0, rgb.0, rgb.1, rgb.2, fill_alpha);
                grad.add_color_stop_rgba(1.0, rgb.0, rgb.1, rgb.2, 0.01);
                cr.move_to(pts[0].0, bottom);
                for &(x, y) in &pts {
                    cr.line_to(x, y);
                }
                cr.line_to(pts.last().unwrap().0, bottom);
                cr.close_path();
                let _ = cr.set_source(&grad);
                let _ = cr.fill();
            }
            cr.set_source_rgba(rgb.0, rgb.1, rgb.2, 0.94);
            cr.set_line_width(line_width);
            if pts.len() == 1 {
                cr.arc(pts[0].0, pts[0].1, 2.2, 0.0, 2.0 * PI);
                let _ = cr.fill();
            } else {
                cr.move_to(pts[0].0, pts[0].1);
                for &(x, y) in &pts[1..] {
                    cr.line_to(x, y);
                }
                let _ = cr.stroke();
            }
        };

        // Memory %
        draw_area_line(|s| s.mem_pct, pal.mem_used, 0.16, 1.8);
        // CPU Total %
        draw_area_line(|s| s.cpu_total, pal.user, 0.22, 2.0);
        // CPU System % (sub-area)
        draw_area_line(|s| s.cpu_system, pal.system, 0.20, 1.3);

        // Swap % (dashed orange line only if any sample > 0)
        if values.iter().any(|s| s.swap_pct > 0.05) {
            cr.set_dash(&[5.0, 4.0], 0.0);
            cr.set_source_rgba(pal.swap_used.0, pal.swap_used.1, pal.swap_used.2, 0.92);
            cr.set_line_width(1.5);
            for (i, s) in values.iter().enumerate() {
                let x = x_for(i);
                let y = y_for(s.swap_pct);
                if i == 0 {
                    cr.move_to(x, y);
                } else {
                    cr.line_to(x, y);
                }
            }
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
    }
}
