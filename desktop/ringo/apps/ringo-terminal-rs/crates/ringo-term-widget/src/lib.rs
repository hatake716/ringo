//! Custom GTK4 widget (`RingoTerminalWidget`) with GSK GPU-accelerated rendering,
//! crisp Box Drawing/Block Element rendering, Kitty Graphics textures, Pango CJK/Nerd Font
//! layout, Fcitx5/Mozc IME, PTY reader thread, mouse/selection/search/URL hover.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use gdk::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use ringo_pty::{foreground_cwd, Pty, PtyConfig, PtySize};
use ringo_term_config::{Action, Config, CursorStyleCfg, RightClickAction, TerminalPalette};
use ringo_vt::{
    encode_focus, encode_key, encode_mouse, encode_paste, CellFlags, CursorShape, GridPoint,
    KeyCode, KeyEvent, KeyMods, MouseButton, MouseEventKind, MouseMode, PromptMarkKind, Rgb,
    SearchMatch, Selection, SelectionKind, Terminal, TerminalEvent, UnderlineStyle,
};

fn to_rgba(rgb: Rgb, alpha: f32) -> gdk::RGBA {
    let (r, g, b) = rgb.to_f32();
    gdk::RGBA::new(r, g, b, alpha.clamp(0.0, 1.0))
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> graphene::Rect {
    graphene::Rect::new(x, y, w, h)
}

#[derive(Default)]
pub struct RenderMetrics {
    pub natural_char_w: f64,
    pub bold_char_w: f64,
    pub cell_w: f64,
    pub cell_h: f64,
    pub baseline: f64,
    pub pad_x: f64,
    pub pad_y: f64,
}

const ASCII_METRICS_SAMPLE: &str =
    "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz@M";

fn baseline_y(row_y: f32, metrics_baseline: f64, layout: &pango::Layout) -> f32 {
    row_y + metrics_baseline as f32 - (layout.baseline() as f32 / pango::SCALE as f32)
}

impl RenderMetrics {
    pub fn compute(
        widget: &gtk::Widget,
        cfg: &Config,
        font_size_override: Option<f64>,
    ) -> (pango::FontDescription, Self) {
        let mut desc = pango::FontDescription::new();
        let families = if cfg.font_families.is_empty() {
            "monospace".to_string()
        } else {
            cfg.font_families.join(", ")
        };
        desc.set_family(&families);
        let size_pt = font_size_override.unwrap_or(cfg.font_size).clamp(6.0, 72.0);
        desc.set_size((size_pt * pango::SCALE as f64) as i32);
        if cfg.font_thicken {
            desc.set_weight(pango::Weight::Medium);
        }

        let ctx = widget.pango_context();
        let en_lang = pango::Language::from_string("en-US");
        let metrics = ctx.metrics(Some(&desc), Some(&en_lang));
        let ascent = metrics.ascent() as f64 / pango::SCALE as f64;
        let descent = metrics.descent() as f64 / pango::SCALE as f64;

        let sample_len = ASCII_METRICS_SAMPLE.len() as f64;
        let layout = widget.create_pango_layout(Some(ASCII_METRICS_SAMPLE));
        layout.set_font_description(Some(&desc));
        let (_, logical) = layout.extents();
        let sample_w_px = logical.width() as f64 / pango::SCALE as f64;
        let fallback_w = (metrics.approximate_digit_width() as f64 / pango::SCALE as f64)
            .max(size_pt * 0.52);
        let natural_char_w = if sample_w_px > 0.0 {
            sample_w_px / sample_len
        } else {
            fallback_w
        };

        let mut bold_desc = desc.clone();
        bold_desc.set_weight(pango::Weight::Bold);
        layout.set_font_description(Some(&bold_desc));
        let (_, bold_logical) = layout.extents();
        let bold_w_px = bold_logical.width() as f64 / pango::SCALE as f64;
        let bold_char_w = if bold_w_px > 0.0 {
            bold_w_px / sample_len
        } else {
            natural_char_w
        };

        layout.set_font_description(Some(&desc));
        let natural_line_h = (logical.height() as f64 / pango::SCALE as f64).max(ascent + descent);
        let natural_baseline = (layout.baseline() as f64 / pango::SCALE as f64).max(ascent);

        let cell_w = (natural_char_w.max(bold_char_w) + cfg.adjust_cell_width as f64)
            .ceil()
            .max(4.0);
        let cell_h = (natural_line_h + cfg.adjust_cell_height as f64)
            .ceil()
            .max(8.0);
        let baseline = natural_baseline + ((cell_h - natural_line_h) * 0.5).max(0.0);

        (
            desc,
            Self {
                natural_char_w,
                bold_char_w,
                cell_w,
                cell_h,
                baseline,
                pad_x: cfg.window_padding_x.max(0) as f64,
                pad_y: cfg.window_padding_y.max(0) as f64,
            },
        )
    }
}

pub fn self_check_metrics(cfg: &Config) -> Result<(), String> {
    let widget = RingoTerminalWidget::new();
    let (desc, metrics) = RenderMetrics::compute(widget.upcast_ref(), cfg, None);
    if !(metrics.natural_char_w > 0.0) {
        return Err(format!("invalid natural_char_w: {}", metrics.natural_char_w));
    }
    if metrics.cell_w < metrics.natural_char_w - 0.01 {
        return Err(format!(
            "cell_w ({}) < natural_char_w ({})",
            metrics.cell_w, metrics.natural_char_w
        ));
    }
    if metrics.cell_h < metrics.baseline {
        return Err(format!(
            "cell_h ({}) < baseline ({})",
            metrics.cell_h, metrics.baseline
        ));
    }
    let measure_w = |s: &str| -> f64 {
        let l = widget.create_pango_layout(Some(s));
        l.set_font_description(Some(&desc));
        let (_, log) = l.extents();
        log.width() as f64 / pango::SCALE as f64
    };
    let i_w = measure_w("i");
    let m_w = measure_w("M");
    let is_mono = (m_w - i_w).abs() <= 0.1;
    if !is_mono {
        return Err(format!(
            "terminal font is not monospace (i={i_w:.2}, M={m_w:.2})"
        ));
    }
    let at_w = measure_w("@");
    let prompt_w = measure_w("takeshi@ringo");
    let cjk_w = measure_w("あ");
    if !(at_w > 0.0 && prompt_w > 0.0 && cjk_w > 0.0) {
        return Err(format!(
            "invalid glyph advances: '@'={at_w:.2}, prompt={prompt_w:.2}, 'あ'={cjk_w:.2}"
        ));
    }
    if at_w > metrics.cell_w + 0.5 {
        return Err(format!(
            "'@' advance ({at_w:.2}) exceeds cell_w ({:.2})",
            metrics.cell_w
        ));
    }
    let max_prompt_w = metrics.cell_w * ("takeshi@ringo".len() as f64) + 0.5;
    if prompt_w > max_prompt_w {
        return Err(format!(
            "'takeshi@ringo' advance ({prompt_w:.2}) exceeds 13 * cell_w ({max_prompt_w:.2})"
        ));
    }
    let max_cjk_w = metrics.cell_w * 2.0 + 0.5;
    if cjk_w > max_cjk_w {
        return Err(format!(
            "'あ' advance ({cjk_w:.2}) exceeds 2 * cell_w ({max_cjk_w:.2})"
        ));
    }
    Ok(())
}

pub struct SurfaceState {
    pub terminal: Terminal,
    pub pty: Option<Pty>,
    pub palette: TerminalPalette,
    pub config: Config,
    pub font_desc: pango::FontDescription,
    pub font_size_override: Option<f64>,
    pub metrics: RenderMetrics,
    pub focused: bool,
    pub cursor_blink_on: bool,
    pub selection: Option<Selection>,
    pub search_matches: Vec<SearchMatch>,
    pub search_active_idx: Option<usize>,
    pub hover_url: Option<(usize, usize, usize, String)>,
    pub preedit_text: String,
    pub glass_tint: f64,
    pub textures: HashMap<(u32, u64), gdk::MemoryTexture>,
    pub title_cb: Option<Box<dyn Fn(&str)>>,
    pub cwd_cb: Option<Box<dyn Fn(&str)>>,
    pub exit_cb: Option<Box<dyn Fn(Option<i32>)>>,
    pub prompt_mark_cb: Option<Box<dyn Fn(PromptMarkKind, Option<i32>)>>,
    pub show_split_menu_items: bool,
    pub dirty_input: bool,
    pub opacity_override: Option<f64>,
}

/// Maps System Settings "透明度" (`glass-tint`, `0.0` = 透明 ..= `1.0` = 色付き)
/// to terminal canvas background alpha (`0.350` ..= `0.980`).
pub fn synced_bg_opacity(glass_tint: f64) -> f64 {
    let t = if glass_tint.is_finite() {
        glass_tint.clamp(0.0, 1.0)
    } else {
        0.5
    };
    ((0.35 + 0.63 * t) * 1000.0).round() / 1000.0
}

pub fn resolve_effective_bg_opacity(
    config: &Config,
    glass_tint: f64,
    opacity_override: Option<f64>,
) -> f64 {
    if let Some(ov) = opacity_override {
        return ov.clamp(0.1, 1.0);
    }
    if let Some(cli_ov) = config.cli_background_opacity_override {
        return cli_ov.clamp(0.1, 1.0);
    }
    if config.ringo_glass_tint_sync && config.background_opacity < 0.999 {
        synced_bg_opacity(glass_tint)
    } else {
        config.background_opacity.clamp(0.1, 1.0)
    }
}

impl SurfaceState {
    pub fn effective_bg_opacity(&self) -> f64 {
        resolve_effective_bg_opacity(&self.config, self.glass_tint, self.opacity_override)
    }

    pub fn current_cwd(&self) -> Option<PathBuf> {
        let proc_cwd = self
            .pty
            .as_ref()
            .and_then(|pty| foreground_cwd(pty.master_fd(), pty.child_pid()));
        let osc_cwd = self
            .terminal
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        match (osc_cwd, proc_cwd) {
            (Some(osc), Some(proc_p)) => {
                if paths_equal(&osc, &proc_p) {
                    Some(osc)
                } else {
                    Some(proc_p)
                }
            }
            (None, Some(proc_p)) => Some(proc_p),
            (Some(osc), None) => Some(osc),
            (None, None) => None,
        }
    }

    pub fn apply_palette(&mut self, pal: &TerminalPalette) {
        self.palette = pal.clone();
        self.terminal
            .set_base_palette(pal.foreground, pal.background, pal.cursor_color, pal.palette);
    }

    pub fn apply_config(&mut self, cfg: &Config) {
        self.config = cfg.clone();
        self.terminal.clipboard_read_allowed = cfg.clipboard_read != ringo_term_config::ClipboardPolicy::Deny;
        self.terminal.clipboard_write_allowed = cfg.clipboard_write != ringo_term_config::ClipboardPolicy::Deny;
        self.terminal.primary.scrollback_limit = cfg.scrollback_limit;
    }

    pub fn write_pty(&self, bytes: &[u8]) {
        if let Some(ref pty) = self.pty {
            let _ = pty.write_all_nonblock(bytes);
        }
    }

    pub fn is_shell_idle(&self) -> bool {
        let Some(ref pty) = self.pty else {
            return false;
        };
        if self.terminal.modes.alt_screen {
            return false;
        }
        let fg_pgid = unsafe { libc::tcgetpgrp(pty.master_fd()) };
        fg_pgid > 0 && fg_pgid == pty.child_pid()
    }

    pub fn can_inject_inline(&self) -> bool {
        self.is_shell_idle() && !self.dirty_input
    }

    pub fn send_signal(&self, sig: libc::c_int) -> bool {
        let Some(ref pty) = self.pty else {
            return false;
        };
        let pid = pty.child_pid();
        if pid <= 0 {
            return false;
        }
        unsafe { libc::kill(pid, sig) == 0 }
    }

    pub fn cell_from_xy(&self, x: f64, y: f64) -> (usize, usize) {
        let col = ((x - self.metrics.pad_x) / self.metrics.cell_w)
            .floor()
            .clamp(0.0, self.terminal.cols().saturating_sub(1) as f64) as usize;
        let row = ((y - self.metrics.pad_y) / self.metrics.cell_h)
            .floor()
            .clamp(0.0, self.terminal.rows().saturating_sub(1) as f64) as usize;
        (row, col)
    }

    pub fn cursor_rect(&self) -> gdk::Rectangle {
        let g = self.terminal.grid();
        let x = (self.metrics.pad_x + g.cursor_col as f64 * self.metrics.cell_w) as i32;
        let y = (self.metrics.pad_y + g.cursor_row as f64 * self.metrics.cell_h) as i32;
        gdk::Rectangle::new(x, y, self.metrics.cell_w.ceil() as i32, self.metrics.cell_h.ceil() as i32)
    }

    fn copy_selection(&self, widget: &gtk::Widget) {
        let Some(ref sel) = self.selection else {
            return;
        };
        let text = self.terminal.grid().extract_selection(sel);
        if !text.is_empty() {
            widget.clipboard().set_text(&text);
        }
    }

    fn paste_from_clipboard(&self, widget: &gtk::Widget) {
        let modes = self.terminal.modes.clone();
        let pty_fd = self.pty.as_ref().map(|p| p.master_fd());
        let Some(fd) = pty_fd else {
            return;
        };
        widget.clipboard().read_text_async(gio::Cancellable::NONE, move |res| {
            if let Ok(Some(text)) = res {
                let encoded = encode_paste(&text, &modes);
                unsafe {
                    let mut off = 0;
                    while off < encoded.len() {
                        let n = libc::write(
                            fd,
                            encoded[off..].as_ptr() as *const libc::c_void,
                            encoded.len() - off,
                        );
                        if n <= 0 {
                            break;
                        }
                        off += n as usize;
                    }
                }
            }
        });
    }

    fn paste_from_primary(&self, widget: &gtk::Widget) {
        let modes = self.terminal.modes.clone();
        let Some(fd) = self.pty.as_ref().map(|p| p.master_fd()) else {
            return;
        };
        widget.primary_clipboard().read_text_async(gio::Cancellable::NONE, move |res| {
            if let Ok(Some(text)) = res {
                let encoded = encode_paste(&text, &modes);
                unsafe {
                    let _ = libc::write(fd, encoded.as_ptr() as *const libc::c_void, encoded.len());
                }
            }
        });
    }
}

mod imp {
    use super::*;

    pub struct RingoTerminalWidgetPriv {
        pub state: RefCell<Option<Rc<RefCell<SurfaceState>>>>,
    }

    impl Default for RingoTerminalWidgetPriv {
        fn default() -> Self {
            Self {
                state: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RingoTerminalWidgetPriv {
        const NAME: &'static str = "RingoTerminalWidget";
        type Type = super::RingoTerminalWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for RingoTerminalWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.set_can_focus(true);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_overflow(gtk::Overflow::Hidden);
        }
    }

    impl WidgetImpl for RingoTerminalWidgetPriv {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (48, 320, -1, -1),
                gtk::Orientation::Vertical => (36, 200, -1, -1),
                _ => (48, 320, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            let Some(st_rc) = self.state.borrow().clone() else {
                return;
            };
            let mut st = st_rc.borrow_mut();
            let usable_w = (width as f64 - st.metrics.pad_x * 2.0).max(st.metrics.cell_w);
            let usable_h = (height as f64 - st.metrics.pad_y * 2.0).max(st.metrics.cell_h);
            let new_cols = (usable_w / st.metrics.cell_w).floor().max(2.0) as usize;
            let new_rows = (usable_h / st.metrics.cell_h).floor().max(2.0) as usize;
            st.terminal.cell_width_px = st.metrics.cell_w.round() as u32;
            st.terminal.cell_height_px = st.metrics.cell_h.round() as u32;
            if new_rows != st.terminal.rows() || new_cols != st.terminal.cols() {
                st.terminal.resize(new_rows, new_cols);
                if let Some(ref pty) = st.pty {
                    let _ = pty.resize(PtySize {
                        rows: new_rows as u16,
                        cols: new_cols as u16,
                        x_px: width.max(0) as u16,
                        y_px: height.max(0) as u16,
                    });
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(st_rc) = self.state.borrow().clone() else {
                return;
            };
            let obj = self.obj();
            let w = obj.width() as f32;
            let h = obj.height() as f32;
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let mut st = st_rc.borrow_mut();
            draw_terminal(obj.upcast_ref::<gtk::Widget>(), snapshot, &mut st, w, h);
        }
    }
}

glib::wrapper! {
    pub struct RingoTerminalWidget(ObjectSubclass<imp::RingoTerminalWidgetPriv>)
        @extends gtk::Widget;
}

impl RingoTerminalWidget {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

fn draw_box_drawing(snapshot: &gtk::Snapshot, ch: char, x: f32, y: f32, cw: f32, ch_px: f32, color: &gdk::RGBA) -> bool {
    let mid_x = (x + cw * 0.5).floor();
    let mid_y = (y + ch_px * 0.5).floor();
    let lw = 1.0_f32.max((cw / 9.0).round());
    let hw = 2.0_f32.max(lw * 2.0);
    let d_off = (lw * 1.5).max(2.0);
    let hline = |x0: f32, x1: f32, t: f32| {
        snapshot.append_color(color, &rect(x0, mid_y - t * 0.5, x1 - x0, t));
    };
    let hline_at = |x0: f32, x1: f32, cy: f32, t: f32| {
        snapshot.append_color(color, &rect(x0, cy - t * 0.5, x1 - x0, t));
    };
    let vline = |y0: f32, y1: f32, t: f32| {
        snapshot.append_color(color, &rect(mid_x - t * 0.5, y0, t, y1 - y0));
    };
    let vline_at = |y0: f32, y1: f32, cx: f32, t: f32| {
        snapshot.append_color(color, &rect(cx - t * 0.5, y0, t, y1 - y0));
    };
    let half_lw = lw * 0.5;
    let half_w = cw * 0.5;
    let half_h = ch_px * 0.5;
    match ch {
        '─' => hline(x, x + cw, lw),
        '━' => hline(x, x + cw, hw),
        '│' => vline(y, y + ch_px, lw),
        '┃' => vline(y, y + ch_px, hw),
        '┌' => { hline(mid_x - half_lw, x + cw, lw); vline(mid_y - half_lw, y + ch_px, lw); }
        '┐' => { hline(x, mid_x + half_lw, lw); vline(mid_y - half_lw, y + ch_px, lw); }
        '└' => { hline(mid_x - half_lw, x + cw, lw); vline(y, mid_y + half_lw, lw); }
        '┘' => { hline(x, mid_x + half_lw, lw); vline(y, mid_y + half_lw, lw); }
        '├' => { hline(mid_x - half_lw, x + cw, lw); vline(y, y + ch_px, lw); }
        '┤' => { hline(x, mid_x + half_lw, lw); vline(y, y + ch_px, lw); }
        '┬' => { hline(x, x + cw, lw); vline(mid_y - half_lw, y + ch_px, lw); }
        '┴' => { hline(x, x + cw, lw); vline(y, mid_y + half_lw, lw); }
        '┼' => { hline(x, x + cw, lw); vline(y, y + ch_px, lw); }
        '═' => { hline_at(x, x + cw, mid_y - d_off, lw); hline_at(x, x + cw, mid_y + d_off, lw); }
        '║' => { vline_at(y, y + ch_px, mid_x - d_off, lw); vline_at(y, y + ch_px, mid_x + d_off, lw); }
        '╔' => {
            hline_at(mid_x - d_off - half_lw, x + cw, mid_y - d_off, lw);
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y + d_off, lw);
            vline_at(mid_y - d_off - half_lw, y + ch_px, mid_x - d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x + d_off, lw);
        }
        '╗' => {
            hline_at(x, mid_x + d_off + half_lw, mid_y - d_off, lw);
            hline_at(x, mid_x - d_off + half_lw, mid_y + d_off, lw);
            vline_at(mid_y - d_off - half_lw, y + ch_px, mid_x + d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x - d_off, lw);
        }
        '╚' => {
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y - d_off, lw);
            hline_at(mid_x - d_off - half_lw, x + cw, mid_y + d_off, lw);
            vline_at(y, mid_y + d_off + half_lw, mid_x - d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x + d_off, lw);
        }
        '╝' => {
            hline_at(x, mid_x - d_off + half_lw, mid_y - d_off, lw);
            hline_at(x, mid_x + d_off + half_lw, mid_y + d_off, lw);
            vline_at(y, mid_y + d_off + half_lw, mid_x + d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x - d_off, lw);
        }
        '╠' => {
            vline_at(y, y + ch_px, mid_x - d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x + d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x + d_off, lw);
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y - d_off, lw);
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y + d_off, lw);
        }
        '╣' => {
            vline_at(y, y + ch_px, mid_x + d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x - d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x - d_off, lw);
            hline_at(x, mid_x - d_off + half_lw, mid_y - d_off, lw);
            hline_at(x, mid_x - d_off + half_lw, mid_y + d_off, lw);
        }
        '╦' => {
            hline_at(x, x + cw, mid_y - d_off, lw);
            hline_at(x, mid_x - d_off + half_lw, mid_y + d_off, lw);
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y + d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x - d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x + d_off, lw);
        }
        '╩' => {
            hline_at(x, x + cw, mid_y + d_off, lw);
            hline_at(x, mid_x - d_off + half_lw, mid_y - d_off, lw);
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y - d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x - d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x + d_off, lw);
        }
        '╬' => {
            hline_at(x, mid_x - d_off + half_lw, mid_y - d_off, lw);
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y - d_off, lw);
            hline_at(x, mid_x - d_off + half_lw, mid_y + d_off, lw);
            hline_at(mid_x + d_off - half_lw, x + cw, mid_y + d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x - d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x - d_off, lw);
            vline_at(y, mid_y - d_off + half_lw, mid_x + d_off, lw);
            vline_at(mid_y + d_off - half_lw, y + ch_px, mid_x + d_off, lw);
        }
        '▀' => snapshot.append_color(color, &rect(x, y, cw, half_h)),
        '▄' => snapshot.append_color(color, &rect(x, y + half_h, cw, half_h)),
        '█' => snapshot.append_color(color, &rect(x, y, cw, ch_px)),
        '▌' => snapshot.append_color(color, &rect(x, y, half_w, ch_px)),
        '▐' => snapshot.append_color(color, &rect(x + half_w, y, half_w, ch_px)),
        '▘' => snapshot.append_color(color, &rect(x, y, half_w, half_h)),
        '▝' => snapshot.append_color(color, &rect(x + half_w, y, half_w, half_h)),
        '▖' => snapshot.append_color(color, &rect(x, y + half_h, half_w, half_h)),
        '▗' => snapshot.append_color(color, &rect(x + half_w, y + half_h, half_w, half_h)),
        '▚' => {
            snapshot.append_color(color, &rect(x, y, half_w, half_h));
            snapshot.append_color(color, &rect(x + half_w, y + half_h, half_w, half_h));
        }
        '▞' => {
            snapshot.append_color(color, &rect(x + half_w, y, half_w, half_h));
            snapshot.append_color(color, &rect(x, y + half_h, half_w, half_h));
        }
        '▛' => {
            snapshot.append_color(color, &rect(x, y, cw, half_h));
            snapshot.append_color(color, &rect(x, y + half_h, half_w, half_h));
        }
        '▜' => {
            snapshot.append_color(color, &rect(x, y, cw, half_h));
            snapshot.append_color(color, &rect(x + half_w, y + half_h, half_w, half_h));
        }
        '▙' => {
            snapshot.append_color(color, &rect(x, y, half_w, half_h));
            snapshot.append_color(color, &rect(x, y + half_h, cw, half_h));
        }
        '▟' => {
            snapshot.append_color(color, &rect(x + half_w, y, half_w, half_h));
            snapshot.append_color(color, &rect(x, y + half_h, cw, half_h));
        }
        '░' => {
            let mut c = *color;
            c.set_alpha(c.alpha() * 0.25);
            snapshot.append_color(&c, &rect(x, y, cw, ch_px));
        }
        '▒' => {
            let mut c = *color;
            c.set_alpha(c.alpha() * 0.50);
            snapshot.append_color(&c, &rect(x, y, cw, ch_px));
        }
        '▓' => {
            let mut c = *color;
            c.set_alpha(c.alpha() * 0.75);
            snapshot.append_color(&c, &rect(x, y, cw, ch_px));
        }
        '▁'..='▇' => {
            let idx = (ch as u32 - '▁' as u32 + 1) as f32;
            let frac = idx / 8.0;
            let bh = ch_px * frac;
            snapshot.append_color(color, &rect(x, y + ch_px - bh, cw, bh));
        }
        '▉'..='▏' => {
            let idx = (7 - (ch as u32 - '▉' as u32)) as f32;
            let frac = idx / 8.0;
            snapshot.append_color(color, &rect(x, y, cw * frac, ch_px));
        }
        _ => return false,
    }
    true
}

fn draw_terminal(
    widget: &gtk::Widget,
    snapshot: &gtk::Snapshot,
    st: &mut SurfaceState,
    w: f32,
    h: f32,
) {
    let cw = st.metrics.cell_w as f32;
    let ch = st.metrics.cell_h as f32;
    let pad_x = st.metrics.pad_x as f32;
    let pad_y = st.metrics.pad_y as f32;
    let bg_alpha = st.effective_bg_opacity() as f32;

    let def_bg = if st.terminal.modes.reverse_video {
        st.terminal.effective_fg()
    } else {
        st.terminal.effective_bg()
    };
    let def_fg = if st.terminal.modes.reverse_video {
        st.terminal.effective_bg()
    } else {
        st.terminal.effective_fg()
    };

    // 1. Background fill
    snapshot.append_color(&to_rgba(def_bg, bg_alpha), &rect(0.0, 0.0, w, h));

    let rows = st.terminal.rows();
    let cols = st.terminal.cols();

    let sel_bg_rgba = to_rgba(st.palette.selection_background, 0.92);
    let sel_fg_rgba = to_rgba(st.palette.selection_foreground, 1.0);
    let search_rgba = to_rgba(st.palette.accent_bg, 0.35);
    let search_active_rgba = to_rgba(st.palette.accent_bg, 0.78);

    // 2. Collect background spans + foreground rendering per row
    let base_layout_desc = st.font_desc.clone();

    let dim_alpha = if st.focused {
        1.0_f32
    } else {
        st.config.unfocused_split_opacity as f32
    };

    for vis_row in 0..rows {
        let abs_line = st.terminal.grid().viewport_to_abs(vis_row);
        let Some(row_ref) = st.terminal.grid().row_abs(abs_line) else {
            continue;
        };
        let row_y = pad_y + vis_row as f32 * ch;

        // Cell backgrounds (merged spans)
        let mut col = 0usize;
        while col < row_ref.cells.len().min(cols) {
            let cell = &row_ref.cells[col];
            let selected = st
                .selection
                .as_ref()
                .is_some_and(|s| s.contains(abs_line, col, cols));
            let inverse = cell.flags.contains(CellFlags::INVERSE) ^ st.terminal.modes.reverse_video;
            let raw_bg = if inverse {
                st.terminal.resolve_color(cell.fg, false)
            } else {
                st.terminal.resolve_color(cell.bg, true)
            };
            let bg_color = if selected {
                Some(sel_bg_rgba)
            } else if raw_bg != def_bg {
                Some(to_rgba(raw_bg, 1.0))
            } else {
                None
            };

            if let Some(bg_rgba) = bg_color {
                let start = col;
                col += 1;
                while col < row_ref.cells.len().min(cols) {
                    let c2 = &row_ref.cells[col];
                    let sel2 = st
                        .selection
                        .as_ref()
                        .is_some_and(|s| s.contains(abs_line, col, cols));
                    let inv2 = c2.flags.contains(CellFlags::INVERSE) ^ st.terminal.modes.reverse_video;
                    let rbg2 = if inv2 {
                        st.terminal.resolve_color(c2.fg, false)
                    } else {
                        st.terminal.resolve_color(c2.bg, true)
                    };
                    let eq = if selected {
                        sel2
                    } else {
                        !sel2 && rbg2 == raw_bg
                    };
                    if !eq {
                        break;
                    }
                    col += 1;
                }
                snapshot.append_color(
                    &bg_rgba,
                    &rect(pad_x + start as f32 * cw, row_y, (col - start) as f32 * cw, ch),
                );
            } else {
                col += 1;
            }
        }

        // Search highlights on this line
        for (idx, m) in st.search_matches.iter().enumerate() {
            if m.abs_line == abs_line {
                let color = if st.search_active_idx == Some(idx) {
                    &search_active_rgba
                } else {
                    &search_rgba
                };
                snapshot.append_color(
                    color,
                    &rect(
                        pad_x + m.start_col as f32 * cw,
                        row_y,
                        (m.end_col - m.start_col + 1) as f32 * cw,
                        ch,
                    ),
                );
            }
        }

        // Foreground glyphs
        let mut c = 0usize;
        while c < row_ref.cells.len().min(cols) {
            let cell = &row_ref.cells[c];
            if cell.flags.contains(CellFlags::WIDE_SPACER) || cell.flags.contains(CellFlags::INVISIBLE) {
                c += 1;
                continue;
            }
            let width_cells = if cell.flags.contains(CellFlags::WIDE_CHAR) { 2 } else { 1 };
            let cell_x = pad_x + c as f32 * cw;
            let selected = st
                .selection
                .as_ref()
                .is_some_and(|s| s.contains(abs_line, c, cols));
            let inverse = cell.flags.contains(CellFlags::INVERSE) ^ st.terminal.modes.reverse_video;

            let fg_rgb = if inverse {
                st.terminal.resolve_color(cell.bg, true)
            } else {
                st.terminal.resolve_color(cell.fg, false)
            };
            let mut fg_rgba = if selected {
                sel_fg_rgba
            } else if fg_rgb == def_bg && inverse {
                to_rgba(def_bg, dim_alpha)
            } else {
                to_rgba(fg_rgb, dim_alpha)
            };
            if cell.flags.contains(CellFlags::FAINT) && !selected {
                fg_rgba.set_alpha(fg_rgba.alpha() * 0.55);
            }

            let is_box = matches!(cell.ch, '\u{2500}'..='\u{259F}') && cell.extra.is_none();
            if is_box {
                if draw_box_drawing(snapshot, cell.ch, cell_x, row_y, cw * width_cells as f32, ch, &fg_rgba) {
                    c += width_cells;
                    continue;
                }
            }

            if !cell.is_empty() {
                // Batch contiguous printable ASCII single-cell runs with identical style for speed.
                if width_cells == 1
                    && cell.extra.is_none()
                    && (cell.ch.is_ascii_graphic() || cell.ch == ' ')
                {
                    let run_start = c;
                    let mut run_text = String::with_capacity(16);
                    run_text.push(cell.ch);
                    let mut next = c + 1;
                    while next < row_ref.cells.len().min(cols) {
                        let nc = &row_ref.cells[next];
                        let n_sel = st
                            .selection
                            .as_ref()
                            .is_some_and(|s| s.contains(abs_line, next, cols));
                        if n_sel != selected
                            || nc.flags.contains(CellFlags::WIDE_CHAR)
                            || nc.flags.contains(CellFlags::WIDE_SPACER)
                            || nc.flags.contains(CellFlags::INVISIBLE)
                            || nc.extra.is_some()
                            || !(nc.ch.is_ascii_graphic() || nc.ch == ' ')
                            || !nc.has_same_style(cell)
                        {
                            break;
                        }
                        run_text.push(nc.ch);
                        next += 1;
                    }

                    let layout = widget.create_pango_layout(Some(&run_text));
                    let mut fd = base_layout_desc.clone();
                    let is_bold = cell.flags.contains(CellFlags::BOLD);
                    if is_bold {
                        fd.set_weight(pango::Weight::Bold);
                    }
                    if cell.flags.contains(CellFlags::ITALIC) {
                        fd.set_style(pango::Style::Italic);
                    }
                    layout.set_font_description(Some(&fd));
                    let run_natural_w = if is_bold {
                        st.metrics.bold_char_w
                    } else {
                        st.metrics.natural_char_w
                    };
                    let delta_w = st.metrics.cell_w - run_natural_w;
                    let x_off = if delta_w.abs() > 0.01 {
                        let attrs = pango::AttrList::new();
                        let spacing = (delta_w * pango::SCALE as f64).round() as i32;
                        attrs.insert(pango::AttrInt::new_letter_spacing(spacing));
                        layout.set_attributes(Some(&attrs));
                        (delta_w * 0.5) as f32
                    } else {
                        0.0
                    };
                    let draw_y = baseline_y(row_y, st.metrics.baseline, &layout);
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(cell_x + x_off, draw_y));
                    snapshot.append_layout(&layout, &fg_rgba);
                    snapshot.restore();

                    draw_decorations(snapshot, st, cell, cell_x, row_y, (next - run_start) as f32 * cw, ch, &fg_rgba);
                    c = next;
                    continue;
                }

                let mut text = String::new();
                cell.write_to_string(&mut text);
                let layout = widget.create_pango_layout(Some(&text));
                let mut fd = base_layout_desc.clone();
                if cell.flags.contains(CellFlags::BOLD) {
                    fd.set_weight(pango::Weight::Bold);
                }
                if cell.flags.contains(CellFlags::ITALIC) {
                    fd.set_style(pango::Style::Italic);
                }
                layout.set_font_description(Some(&fd));
                let (_, logical) = layout.extents();
                let log_w = logical.width() as f32 / pango::SCALE as f32;
                let slot_w = cw * width_cells as f32;
                let draw_y = baseline_y(row_y, st.metrics.baseline, &layout);
                if log_w > slot_w * 1.05 {
                    let next_blank = c + width_cells < row_ref.cells.len().min(cols)
                        && row_ref.cells[c + width_cells].is_empty()
                        && !row_ref.cells[c + width_cells].flags.contains(CellFlags::WIDE_SPACER);
                    if next_blank {
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(cell_x, draw_y));
                        snapshot.append_layout(&layout, &fg_rgba);
                        snapshot.restore();
                    } else {
                        let scale = (slot_w / log_w).clamp(0.4, 1.0);
                        let bl_px = layout.baseline() as f32 / pango::SCALE as f32;
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(
                            cell_x + (slot_w - log_w * scale) * 0.5,
                            row_y + st.metrics.baseline as f32 - bl_px * scale,
                        ));
                        snapshot.scale(scale, scale);
                        snapshot.append_layout(&layout, &fg_rgba);
                        snapshot.restore();
                    }
                } else {
                    let x_off = (slot_w - log_w) * 0.5;
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(cell_x + x_off, draw_y));
                    snapshot.append_layout(&layout, &fg_rgba);
                    snapshot.restore();
                }
                draw_decorations(snapshot, st, cell, cell_x, row_y, slot_w, ch, &fg_rgba);
            } else if cell.underline != UnderlineStyle::None || cell.flags.contains(CellFlags::STRIKETHROUGH) || cell.flags.contains(CellFlags::OVERLINE) {
                draw_decorations(snapshot, st, cell, cell_x, row_y, cw * width_cells as f32, ch, &fg_rgba);
            }

            c += width_cells;
        }

        // Hovered URL underline
        if let Some((u_line, u_sc, u_ec, _)) = &st.hover_url {
            if *u_line == abs_line {
                let accent = to_rgba(st.palette.accent_bg, 0.95);
                snapshot.append_color(
                    &accent,
                    &rect(
                        pad_x + *u_sc as f32 * cw,
                        row_y + ch - 2.0,
                        (*u_ec - *u_sc + 1) as f32 * cw,
                        1.5,
                    ),
                );
            }
        }
    }

    // 3. Kitty Graphics Protocol images
    let placements = st.terminal.kitty_gfx.placements.clone();
    let vis_start = st.terminal.grid().viewport_to_abs(0);
    let vis_end = vis_start + rows;
    for pl in placements {
        if pl.abs_line < vis_start || pl.abs_line >= vis_end {
            continue;
        }
        let Some(img) = st.terminal.kitty_gfx.images.get(&pl.image_id) else {
            continue;
        };
        let key = (img.id, img.generation);
        let tex = st.textures.entry(key).or_insert_with(|| {
            let bytes = glib::Bytes::from(&img.rgba);
            gdk::MemoryTexture::new(
                img.width as i32,
                img.height as i32,
                gdk::MemoryFormat::R8g8b8a8,
                &bytes,
                (img.width * 4) as usize,
            )
        });
        let draw_w = if pl.cols > 0 { pl.cols as f32 * cw } else { img.width as f32 };
        let draw_h = if pl.rows > 0 { pl.rows as f32 * ch } else { img.height as f32 };
        let px = pad_x + pl.col as f32 * cw;
        let py = pad_y + (pl.abs_line - vis_start) as f32 * ch;
        snapshot.append_texture(tex, &rect(px, py, draw_w, draw_h));
    }

    // 4. Cursor & IME preedit
    if st.terminal.grid().scroll_offset == 0 && st.terminal.modes.cursor_visible {
        let g = st.terminal.grid();
        let cur_x = pad_x + g.cursor_col as f32 * cw;
        let cur_y = pad_y + g.cursor_row as f32 * ch;
        let cur_rgba = to_rgba(st.terminal.effective_cursor(), if st.focused { 0.92 } else { 0.55 });
        let style_cfg = st.config.cursor_style;
        let shape = match st.terminal.modes.cursor_style.shape {
            CursorShape::Block if style_cfg == CursorStyleCfg::Bar => CursorShape::Bar,
            CursorShape::Block if style_cfg == CursorStyleCfg::Underline => CursorShape::Underline,
            other => other,
        };
        let should_draw = !st.focused || !st.terminal.modes.cursor_style.blink || st.cursor_blink_on;

        let cur_cell = g
            .screen
            .get(g.cursor_row)
            .and_then(|r| r.cells.get(g.cursor_col));
        let cur_cells = if cur_cell.is_some_and(|c| c.flags.contains(CellFlags::WIDE_CHAR)) {
            2.0_f32
        } else {
            1.0_f32
        };
        let cur_w = cw * cur_cells;

        if !st.focused {
            // Hollow outline cursor when unfocused
            snapshot.append_color(&cur_rgba, &rect(cur_x, cur_y, cur_w, 1.5));
            snapshot.append_color(&cur_rgba, &rect(cur_x, cur_y + ch - 1.5, cur_w, 1.5));
            snapshot.append_color(&cur_rgba, &rect(cur_x, cur_y, 1.5, ch));
            snapshot.append_color(&cur_rgba, &rect(cur_x + cur_w - 1.5, cur_y, 1.5, ch));
        } else if should_draw {
            match shape {
                CursorShape::Block => {
                    snapshot.append_color(&cur_rgba, &rect(cur_x, cur_y, cur_w, ch));
                    if let Some(cell) = cur_cell {
                        if !cell.is_empty() && !cell.flags.contains(CellFlags::WIDE_SPACER) {
                            let mut s = String::new();
                            cell.write_to_string(&mut s);
                            let layout = widget.create_pango_layout(Some(&s));
                            let mut fd = base_layout_desc.clone();
                            if cell.flags.contains(CellFlags::BOLD) {
                                fd.set_weight(pango::Weight::Bold);
                            }
                            if cell.flags.contains(CellFlags::ITALIC) {
                                fd.set_style(pango::Style::Italic);
                            }
                            layout.set_font_description(Some(&fd));
                            let (_, logical) = layout.extents();
                            let log_w = logical.width() as f32 / pango::SCALE as f32;
                            let x_off = (cur_w - log_w) * 0.5;
                            let draw_y = baseline_y(cur_y, st.metrics.baseline, &layout);
                            snapshot.save();
                            snapshot.translate(&graphene::Point::new(cur_x + x_off, draw_y));
                            snapshot.append_layout(&layout, &to_rgba(st.palette.cursor_text, 1.0));
                            snapshot.restore();
                        }
                    }
                }
                CursorShape::Bar => {
                    snapshot.append_color(&cur_rgba, &rect(cur_x, cur_y, 2.0, ch));
                }
                CursorShape::Underline => {
                    snapshot.append_color(&cur_rgba, &rect(cur_x, cur_y + ch - 2.0, cur_w, 2.0));
                }
            }
        }

        // Inline IME preedit overlay (Fcitx5/Mozc)
        if !st.preedit_text.is_empty() {
            let layout = widget.create_pango_layout(Some(&st.preedit_text));
            layout.set_font_description(Some(&base_layout_desc));
            let (_, logical) = layout.extents();
            let pw = (logical.width() as f32 / pango::SCALE as f32).max(cw);
            snapshot.append_color(&to_rgba(st.palette.background, 0.96), &rect(cur_x, cur_y, pw, ch));
            snapshot.append_color(&to_rgba(st.palette.accent_bg, 0.95), &rect(cur_x, cur_y + ch - 2.0, pw, 2.0));
            let draw_y = baseline_y(cur_y, st.metrics.baseline, &layout);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(cur_x, draw_y));
            snapshot.append_layout(&layout, &to_rgba(def_fg, 1.0));
            snapshot.restore();
        }
    }

    // 5. Scrollback position indicator
    let max_off = st.terminal.grid().max_scroll_offset();
    let cur_off = st.terminal.grid().scroll_offset;
    if max_off > 0 && cur_off > 0 {
        let track_h = (h - pad_y * 2.0).max(20.0);
        let thumb_h = (track_h * (rows as f32 / (rows + max_off) as f32)).clamp(20.0, track_h);
        let frac = 1.0 - (cur_off as f32 / max_off as f32);
        let thumb_y = pad_y + (track_h - thumb_h) * frac;
        snapshot.append_color(
            &to_rgba(st.palette.accent_bg, 0.55),
            &rect(w - 5.0, thumb_y, 3.0, thumb_h),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_decorations(
    snapshot: &gtk::Snapshot,
    st: &SurfaceState,
    cell: &ringo_vt::Cell,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    fg: &gdk::RGBA,
) {
    if cell.underline != UnderlineStyle::None {
        let ul_rgba = if cell.underline_color != ringo_vt::Color::Default {
            to_rgba(st.terminal.resolve_color(cell.underline_color, false), fg.alpha())
        } else {
            *fg
        };
        let uy = y + height - 2.0;
        match cell.underline {
            UnderlineStyle::Single => {
                snapshot.append_color(&ul_rgba, &rect(x, uy, width, 1.0));
            }
            UnderlineStyle::Double => {
                snapshot.append_color(&ul_rgba, &rect(x, uy - 2.0, width, 1.0));
                snapshot.append_color(&ul_rgba, &rect(x, uy, width, 1.0));
            }
            UnderlineStyle::Curly => {
                let step = 4.0_f32;
                let mut sx = x;
                let mut up = true;
                while sx < x + width {
                    let seg = (x + width - sx).min(step);
                    let sy = if up { uy - 1.5 } else { uy };
                    snapshot.append_color(&ul_rgba, &rect(sx, sy, seg, 1.2));
                    sx += step;
                    up = !up;
                }
            }
            UnderlineStyle::Dotted | UnderlineStyle::Dashed => {
                let dash = if cell.underline == UnderlineStyle::Dotted { 2.0 } else { 4.0 };
                let mut sx = x;
                while sx < x + width {
                    let seg = (x + width - sx).min(dash);
                    snapshot.append_color(&ul_rgba, &rect(sx, uy, seg, 1.0));
                    sx += dash * 2.0;
                }
            }
            UnderlineStyle::None => {}
        }
    }
    if cell.flags.contains(CellFlags::STRIKETHROUGH) {
        snapshot.append_color(fg, &rect(x, y + height * 0.5, width, 1.0));
    }
    if cell.flags.contains(CellFlags::OVERLINE) {
        snapshot.append_color(fg, &rect(x, y + 1.0, width, 1.0));
    }
}

pub struct TerminalSessionOptions {
    pub extra_env: Vec<(String, String)>,
    pub on_prompt_mark: Option<Box<dyn Fn(PromptMarkKind, Option<i32>)>>,
    pub show_split_menu_items: bool,
}

impl Default for TerminalSessionOptions {
    fn default() -> Self {
        Self {
            extra_env: Vec::new(),
            on_prompt_mark: None,
            show_split_menu_items: true,
        }
    }
}

pub struct TerminalSession {
    pub widget: RingoTerminalWidget,
    pub state: Rc<RefCell<SurfaceState>>,
    pub im_context: gtk::IMMulticontext,
}

impl TerminalSession {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        palette: TerminalPalette,
        glass_tint: f64,
        working_dir: Option<PathBuf>,
        command: Option<Vec<String>>,
        on_action: Rc<dyn Fn(&Action)>,
        on_focus: Rc<dyn Fn()>,
        on_title: Box<dyn Fn(&str)>,
        on_cwd: Box<dyn Fn(&str)>,
        on_exit: Box<dyn Fn(Option<i32>)>,
    ) -> Rc<Self> {
        Self::new_with_options(
            config,
            palette,
            glass_tint,
            working_dir,
            command,
            TerminalSessionOptions::default(),
            on_action,
            on_focus,
            on_title,
            on_cwd,
            on_exit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_options(
        config: Config,
        palette: TerminalPalette,
        glass_tint: f64,
        working_dir: Option<PathBuf>,
        command: Option<Vec<String>>,
        options: TerminalSessionOptions,
        on_action: Rc<dyn Fn(&Action)>,
        on_focus: Rc<dyn Fn()>,
        on_title: Box<dyn Fn(&str)>,
        on_cwd: Box<dyn Fn(&str)>,
        on_exit: Box<dyn Fn(Option<i32>)>,
    ) -> Rc<Self> {
        let widget = RingoTerminalWidget::new();
        let (font_desc, metrics) = RenderMetrics::compute(widget.upcast_ref(), &config, None);

        let mut terminal = Terminal::new(
            config.window_height.max(5) as usize,
            config.window_width.max(20) as usize,
            config.scrollback_limit,
        );
        terminal.set_base_palette(palette.foreground, palette.background, palette.cursor_color, palette.palette);
        terminal.clipboard_read_allowed = config.clipboard_read != ringo_term_config::ClipboardPolicy::Deny;
        terminal.clipboard_write_allowed = config.clipboard_write != ringo_term_config::ClipboardPolicy::Deny;
        terminal.cell_width_px = metrics.cell_w.round() as u32;
        terminal.cell_height_px = metrics.cell_h.round() as u32;

        let effective_cmd = command.or_else(|| {
            config.command.as_ref().map(|c| {
                vec!["/bin/sh".to_string(), "-c".to_string(), c.clone()]
            })
        });
        let effective_cwd = working_dir.or_else(|| config.working_directory.as_ref().map(PathBuf::from));

        let pty = Pty::spawn(&PtyConfig {
            command: effective_cmd,
            working_dir: effective_cwd,
            term: config.term.clone(),
            extra_env: options.extra_env,
            size: PtySize {
                rows: terminal.rows() as u16,
                cols: terminal.cols() as u16,
                x_px: 0,
                y_px: 0,
            },
        })
        .ok();

        let state = Rc::new(RefCell::new(SurfaceState {
            terminal,
            pty,
            palette,
            config,
            font_desc,
            font_size_override: None,
            metrics,
            focused: true,
            cursor_blink_on: true,
            selection: None,
            search_matches: Vec::new(),
            search_active_idx: None,
            hover_url: None,
            preedit_text: String::new(),
            glass_tint,
            textures: HashMap::new(),
            title_cb: Some(on_title),
            cwd_cb: Some(on_cwd),
            exit_cb: Some(on_exit),
            prompt_mark_cb: options.on_prompt_mark,
            show_split_menu_items: options.show_split_menu_items,
            dirty_input: false,
            opacity_override: None,
        }));

        *widget.imp().state.borrow_mut() = Some(Rc::clone(&state));

        let im_context = gtk::IMMulticontext::new();
        im_context.set_client_widget(Some(&widget));

        let session = Rc::new(Self {
            widget: widget.clone(),
            state: Rc::clone(&state),
            im_context: im_context.clone(),
        });

        session.start_pty_reader();
        session.install_blink_timer();
        session.install_input_controllers(on_action, on_focus);
        session
    }

    pub fn recompute_font(&self) {
        let mut st = self.state.borrow_mut();
        let (desc, metrics) =
            RenderMetrics::compute(self.widget.upcast_ref(), &st.config, st.font_size_override);
        st.font_desc = desc;
        st.metrics = metrics;
        let w = self.widget.width();
        let h = self.widget.height();
        if w > 0 && h > 0 {
            let uw = (w as f64 - st.metrics.pad_x * 2.0).max(st.metrics.cell_w);
            let uh = (h as f64 - st.metrics.pad_y * 2.0).max(st.metrics.cell_h);
            let new_cols = (uw / st.metrics.cell_w).floor().max(2.0) as usize;
            let new_rows = (uh / st.metrics.cell_h).floor().max(2.0) as usize;
            st.terminal.resize(new_rows, new_cols);
            if let Some(ref pty) = st.pty {
                let _ = pty.resize(PtySize {
                    rows: new_rows as u16,
                    cols: new_cols as u16,
                    x_px: w as u16,
                    y_px: h as u16,
                });
            }
        }
        self.widget.queue_draw();
    }

    pub fn adjust_font_size(&self, delta: f64) {
        {
            let mut st = self.state.borrow_mut();
            let cur = st.font_size_override.unwrap_or(st.config.font_size);
            st.font_size_override = Some((cur + delta).clamp(6.0, 72.0));
        }
        self.recompute_font();
    }

    pub fn reset_font_size(&self) {
        self.state.borrow_mut().font_size_override = None;
        self.recompute_font();
    }

    pub fn copy_selection(&self) {
        self.state.borrow().copy_selection(self.widget.upcast_ref());
    }

    pub fn paste_clipboard(&self) {
        self.state.borrow_mut().dirty_input = true;
        self.state.borrow().paste_from_clipboard(self.widget.upcast_ref());
    }

    pub fn is_shell_idle(&self) -> bool {
        self.state.borrow().is_shell_idle()
    }

    pub fn can_inject_inline(&self) -> bool {
        self.state.borrow().can_inject_inline()
    }

    pub fn feed_local_bytes(&self, bytes: &[u8]) {
        self.state.borrow_mut().terminal.feed(bytes);
        self.widget.queue_draw();
    }

    pub fn write_pty_bytes(&self, bytes: &[u8]) {
        self.state.borrow().write_pty(bytes);
    }

    pub fn send_signal(&self, sig: libc::c_int) -> bool {
        self.state.borrow().send_signal(sig)
    }

    pub fn send_cd(&self, dir: &std::path::Path) -> bool {
        let can_send = {
            let st = self.state.borrow();
            if !st.can_inject_inline() || !dir.is_dir() {
                return false;
            }
            if let Some(cur) = st.current_cwd() {
                if paths_equal(&cur, dir) {
                    return false;
                }
            }
            true
        };
        if !can_send {
            return false;
        }
        let escaped = shell_single_quote(&dir.to_string_lossy());
        let cmd = format!(" cd {escaped}\r");
        let mut st = self.state.borrow_mut();
        st.dirty_input = false;
        st.write_pty(cmd.as_bytes());
        true
    }

    pub fn insert_paths(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let mut text = String::new();
        for p in paths {
            text.push_str(&shell_single_quote(&p.to_string_lossy()));
            text.push(' ');
        }
        {
            let mut st = self.state.borrow_mut();
            st.dirty_input = true;
            st.write_pty(text.as_bytes());
        }
        self.widget.grab_focus();
        self.widget.queue_draw();
    }

    pub fn clear_screen(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.terminal.primary.scrollback.clear();
            st.terminal.grid_mut().scroll_to_bottom();
            st.terminal.feed(b"\x1b[3J\x1b[2J\x1b[H");
            st.selection = None;
        }
        self.widget.queue_draw();
    }

    pub fn terminate(&self) {
        if let Some(ref mut pty) = self.state.borrow_mut().pty {
            pty.terminate();
        }
    }

    pub fn select_all(&self) {
        let mut st = self.state.borrow_mut();
        let total = st.terminal.grid().total_lines();
        let cols = st.terminal.cols();
        st.selection = Some(Selection {
            anchor: GridPoint { abs_line: 0, col: 0 },
            active: GridPoint {
                abs_line: total.saturating_sub(1),
                col: cols.saturating_sub(1),
            },
            kind: SelectionKind::Normal,
        });
        self.widget.queue_draw();
    }

    pub fn update_search(&self, query: &str, case_sensitive: bool, use_regex: bool) -> (usize, usize) {
        let mut st = self.state.borrow_mut();
        let hits = st.terminal.grid().search(query, case_sensitive, use_regex);
        let count = hits.len();
        st.search_matches = hits;
        if count > 0 {
            st.search_active_idx = Some(count - 1);
            let line = st.search_matches[count - 1].abs_line;
            scroll_to_abs_line(&mut st.terminal, line);
        } else {
            st.search_active_idx = None;
        }
        self.widget.queue_draw();
        (st.search_active_idx.map(|i| i + 1).unwrap_or(0), count)
    }

    pub fn navigate_search(&self, delta: i32) -> (usize, usize) {
        let mut st = self.state.borrow_mut();
        let count = st.search_matches.len();
        if count == 0 {
            return (0, 0);
        }
        let cur = st.search_active_idx.unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(count as i32) as usize;
        st.search_active_idx = Some(next);
        let line = st.search_matches[next].abs_line;
        scroll_to_abs_line(&mut st.terminal, line);
        self.widget.queue_draw();
        (next + 1, count)
    }

    pub fn clear_search(&self) {
        let mut st = self.state.borrow_mut();
        st.search_matches.clear();
        st.search_active_idx = None;
        self.widget.queue_draw();
    }

    pub fn jump_to_prompt(&self, direction: i32) {
        let mut st = self.state.borrow_mut();
        if let Some(line) = st.terminal.grid().find_prompt_line(direction) {
            scroll_to_abs_line(&mut st.terminal, line);
            self.widget.queue_draw();
        }
    }

    fn start_pty_reader(&self) {
        let dup_fd = self
            .state
            .borrow()
            .pty
            .as_ref()
            .and_then(|p| p.dup_master_fd().ok());
        let Some(fd) = dup_fd else {
            return;
        };
        let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = [0u8; 32 * 1024];
            loop {
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let pr = unsafe { libc::poll(&mut pfd, 1, 100) };
                if pr < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if pr == 0 {
                    continue;
                }
                if (pfd.revents & (libc::POLLIN | libc::POLLHUP)) != 0 {
                    let n = unsafe {
                        libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                    };
                    if n > 0 {
                        if tx.send(buf[..n as usize].to_vec()).is_err() {
                            break;
                        }
                    } else if n == 0 {
                        break;
                    } else {
                        let e = io::Error::last_os_error();
                        if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                }
            }
            unsafe { libc::close(fd) };
        });

        let state_weak = Rc::downgrade(&self.state);
        let widget_weak = self.widget.downgrade();
        glib::timeout_add_local(Duration::from_millis(8), move || {
            let (Some(st_rc), Some(widget)) = (state_weak.upgrade(), widget_weak.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let mut any_data = false;
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    Ok(chunk) => {
                        any_data = true;
                        let mut st = st_rc.borrow_mut();
                        st.terminal.feed(&chunk);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }

            if any_data {
                let events = {
                    let mut st = st_rc.borrow_mut();
                    st.terminal.drain_events()
                };
                for ev in events {
                    match ev {
                        TerminalEvent::WriteBack(bytes) => {
                            st_rc.borrow().write_pty(&bytes);
                        }
                        TerminalEvent::TitleChanged(title) => {
                            if let Some(ref cb) = st_rc.borrow().title_cb {
                                cb(&title);
                            }
                        }
                        TerminalEvent::CwdChanged(cwd) => {
                            if let Some(ref cb) = st_rc.borrow().cwd_cb {
                                cb(&cwd);
                            }
                        }
                        TerminalEvent::ClipboardSet { text, .. } => {
                            widget.clipboard().set_text(&text);
                        }
                        TerminalEvent::ClipboardQuery { .. } => {
                            // Allowed only when configured.
                        }
                        TerminalEvent::PromptMark { kind, exit_code } => {
                            if matches!(
                                kind,
                                PromptMarkKind::PromptStart | PromptMarkKind::CommandEnd
                            ) {
                                st_rc.borrow_mut().dirty_input = false;
                            }
                            if let Some(ref cb) = st_rc.borrow().prompt_mark_cb {
                                cb(kind, exit_code);
                            }
                        }
                        TerminalEvent::Bell | TerminalEvent::Notification { .. } | TerminalEvent::PaletteChanged => {}
                    }
                }
                let sync_hold = st_rc.borrow().terminal.modes.sync_output;
                if !sync_hold {
                    widget.queue_draw();
                }
            }

            let exited = {
                let mut st = st_rc.borrow_mut();
                st.pty.as_mut().and_then(|p| p.try_wait())
            };
            if exited.is_some() || disconnected {
                if let Some(ref cb) = st_rc.borrow().exit_cb {
                    cb(exited);
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn install_blink_timer(&self) {
        let state_weak = Rc::downgrade(&self.state);
        let widget_weak = self.widget.downgrade();
        glib::timeout_add_local(Duration::from_millis(530), move || {
            let (Some(st_rc), Some(widget)) = (state_weak.upgrade(), widget_weak.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let mut st = st_rc.borrow_mut();
            if st.focused && st.terminal.modes.cursor_style.blink && st.terminal.modes.cursor_visible {
                st.cursor_blink_on = !st.cursor_blink_on;
                widget.queue_draw();
            }
            glib::ControlFlow::Continue
        });
    }

    fn install_input_controllers(&self, on_action: Rc<dyn Fn(&Action)>, on_focus: Rc<dyn Fn()>) {
        // IME commit & preedit (Fcitx5 / Mozc Japanese input)
        {
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            self.im_context.connect_commit(move |_, text| {
                let mut st = st_rc.borrow_mut();
                if !text.is_empty() {
                    st.dirty_input = true;
                }
                st.write_pty(text.as_bytes());
                widget.queue_draw();
            });
        }
        {
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            self.im_context.connect_preedit_changed(move |im| {
                let (text, _, _) = im.preedit_string();
                st_rc.borrow_mut().preedit_text = text.to_string();
                widget.queue_draw();
            });
        }

        // Focus controller
        {
            let st_rc = Rc::clone(&self.state);
            let im = self.im_context.clone();
            let widget = self.widget.clone();
            let focus_cb = Rc::clone(&on_focus);
            let fc = gtk::EventControllerFocus::new();
            fc.connect_enter(move |_| {
                {
                    let mut st = st_rc.borrow_mut();
                    st.focused = true;
                    st.cursor_blink_on = true;
                    let ev = encode_focus(true, &st.terminal.modes);
                    if !ev.is_empty() {
                        st.write_pty(&ev);
                    }
                    im.set_cursor_location(&st.cursor_rect());
                }
                im.focus_in();
                focus_cb();
                widget.queue_draw();
            });
            let st_rc2 = Rc::clone(&self.state);
            let im2 = self.im_context.clone();
            let widget2 = self.widget.clone();
            fc.connect_leave(move |_| {
                {
                    let mut st = st_rc2.borrow_mut();
                    st.focused = false;
                    let ev = encode_focus(false, &st.terminal.modes);
                    if !ev.is_empty() {
                        st.write_pty(&ev);
                    }
                }
                im2.focus_out();
                widget2.queue_draw();
            });
            self.widget.add_controller(fc);
        }

        // Capture-phase keybinding controller so IM context (e.g. Fcitx5 / GTK emoji Ctrl+Shift+E)
        // cannot steal configured shortcuts when there is no active IME preedit.
        {
            let bind_ctrl = gtk::EventControllerKey::new();
            bind_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            let act_cb = Rc::clone(&on_action);
            bind_ctrl.connect_key_pressed(move |_, keyval, _keycode, mods| {
                let (has_preedit, hide_mouse, matched_action) = {
                    let st = st_rc.borrow();
                    if !st.preedit_text.is_empty() {
                        (true, false, None)
                    } else {
                        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                        let alt = mods.contains(gdk::ModifierType::ALT_MASK);
                        let super_key = mods.contains(gdk::ModifierType::SUPER_MASK);
                        let act = match_binding(&st.config, keyval, ctrl, shift, alt, super_key);
                        (false, st.config.mouse_hide_while_typing, act)
                    }
                };
                if has_preedit {
                    return glib::Propagation::Proceed;
                }
                if let Some(action) = matched_action {
                    if hide_mouse {
                        widget.set_cursor_from_name(Some("none"));
                    }
                    act_cb(&action);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            self.widget.add_controller(bind_ctrl);
        }

        // Keyboard controller
        {
            let key_ctrl = gtk::EventControllerKey::new();
            key_ctrl.set_im_context(Some(&self.im_context));
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            let im = self.im_context.clone();
            let act_cb = Rc::clone(&on_action);
            key_ctrl.connect_key_pressed(move |_, keyval, _keycode, mods| {
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                let alt = mods.contains(gdk::ModifierType::ALT_MASK);
                let super_key = mods.contains(gdk::ModifierType::SUPER_MASK);

                // Match configured keybindings first
                let matched_action = {
                    let st = st_rc.borrow();
                    if st.config.mouse_hide_while_typing {
                        widget.set_cursor_from_name(Some("none"));
                    }
                    match_binding(&st.config, keyval, ctrl, shift, alt, super_key)
                };
                if let Some(action) = matched_action {
                    act_cb(&action);
                    return glib::Propagation::Stop;
                }

                // Reset cursor blink & scrollback on typing
                let mut kmods = KeyMods::empty();
                if ctrl { kmods.insert(KeyMods::CTRL); }
                if shift { kmods.insert(KeyMods::SHIFT); }
                if alt { kmods.insert(KeyMods::ALT); }
                if super_key { kmods.insert(KeyMods::SUPER); }

                let code = match keyval {
                    gdk::Key::Return | gdk::Key::KP_Enter => KeyCode::Enter,
                    gdk::Key::Tab => KeyCode::Tab,
                    gdk::Key::ISO_Left_Tab => KeyCode::BackTab,
                    gdk::Key::BackSpace => KeyCode::Backspace,
                    gdk::Key::Escape => KeyCode::Escape,
                    gdk::Key::Up => KeyCode::Up,
                    gdk::Key::Down => KeyCode::Down,
                    gdk::Key::Left => KeyCode::Left,
                    gdk::Key::Right => KeyCode::Right,
                    gdk::Key::Home => KeyCode::Home,
                    gdk::Key::End => KeyCode::End,
                    gdk::Key::Page_Up => KeyCode::PageUp,
                    gdk::Key::Page_Down => KeyCode::PageDown,
                    gdk::Key::Insert => KeyCode::Insert,
                    gdk::Key::Delete => KeyCode::Delete,
                    gdk::Key::F1 => KeyCode::F(1),
                    gdk::Key::F2 => KeyCode::F(2),
                    gdk::Key::F3 => KeyCode::F(3),
                    gdk::Key::F4 => KeyCode::F(4),
                    gdk::Key::F5 => KeyCode::F(5),
                    gdk::Key::F6 => KeyCode::F(6),
                    gdk::Key::F7 => KeyCode::F(7),
                    gdk::Key::F8 => KeyCode::F(8),
                    gdk::Key::F9 => KeyCode::F(9),
                    gdk::Key::F10 => KeyCode::F(10),
                    gdk::Key::F11 => KeyCode::F(11),
                    gdk::Key::F12 => KeyCode::F(12),
                    other => {
                        if let Some(ch) = other.to_unicode() {
                            KeyCode::Char(ch)
                        } else {
                            return glib::Propagation::Proceed;
                        }
                    }
                };

                let mut st = st_rc.borrow_mut();
                st.terminal.grid_mut().scroll_to_bottom();
                st.cursor_blink_on = true;
                let clears_input = matches!(code, KeyCode::Enter)
                    || (ctrl && matches!(code, KeyCode::Char('c') | KeyCode::Char('u') | KeyCode::Char('d')));
                if clears_input {
                    st.dirty_input = false;
                } else {
                    st.dirty_input = true;
                }
                let bytes = encode_key(KeyEvent { code, mods: kmods }, &st.terminal.modes);
                if !bytes.is_empty() {
                    st.write_pty(&bytes);
                }
                im.set_cursor_location(&st.cursor_rect());
                widget.queue_draw();
                glib::Propagation::Stop
            });
            self.widget.add_controller(key_ctrl);
        }

        // Scroll controller
        {
            let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            scroll.connect_scroll(move |_, _dx, dy| {
                let mut st = st_rc.borrow_mut();
                let lines = if dy < 0.0 { 3 } else { -3 };
                if st.terminal.modes.mouse_mode != MouseMode::None {
                    let btn = if dy < 0.0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
                    if let Some(bytes) = encode_mouse(btn, MouseEventKind::Press, 0, 0, KeyMods::empty(), &st.terminal.modes) {
                        st.write_pty(&bytes);
                        return glib::Propagation::Stop;
                    }
                }
                st.terminal.grid_mut().scroll_view(lines);
                widget.queue_draw();
                glib::Propagation::Stop
            });
            self.widget.add_controller(scroll);
        }

        // Motion controller (restore hidden cursor & URL hover)
        {
            let motion = gtk::EventControllerMotion::new();
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            motion.connect_motion(move |_, x, y| {
                let mut st = st_rc.borrow_mut();
                let (row, col) = st.cell_from_xy(x, y);
                let abs_line = st.terminal.grid().viewport_to_abs(row);
                let url = st.terminal.grid().url_at(abs_line, col).map(|(sc, ec, u)| (abs_line, sc, ec, u));
                let changed = url != st.hover_url;
                if url.is_some() {
                    widget.set_cursor_from_name(Some("pointer"));
                } else {
                    widget.set_cursor_from_name(Some("text"));
                }
                st.hover_url = url;
                if changed {
                    widget.queue_draw();
                }
            });
            self.widget.add_controller(motion);
        }

        // Click controller (focus, single/double/triple click selection, Ctrl+Click URL, middle paste, right-click menu)
        {
            let click = gtk::GestureClick::new();
            click.set_button(0);
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            let act_cb = Rc::clone(&on_action);
            click.connect_pressed(move |g, n_press, x, y| {
                widget.grab_focus();
                let btn = g.current_button();
                let mods = g.current_event_state();
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);

                if btn == 1 {
                    let mut st = st_rc.borrow_mut();
                    let (row, col) = st.cell_from_xy(x, y);
                    let abs_line = st.terminal.grid().viewport_to_abs(row);
                    if ctrl {
                        if let Some((_, _, url)) = st.terminal.grid().url_at(abs_line, col) {
                            let _ = std::process::Command::new("xdg-open").arg(url).spawn();
                            return;
                        }
                    }
                    if st.terminal.modes.mouse_mode != MouseMode::None && !(shift && st.config.mouse_shift_capture) {
                        if let Some(bytes) = encode_mouse(MouseButton::Left, MouseEventKind::Press, col, row, KeyMods::empty(), &st.terminal.modes) {
                            st.write_pty(&bytes);
                            return;
                        }
                    }
                    match n_press {
                        2 => {
                            st.selection = st.terminal.grid().select_word_at(abs_line, col);
                            if st.config.copy_on_select {
                                st.copy_selection(widget.upcast_ref());
                            }
                        }
                        3 => {
                            let cols = st.terminal.cols();
                            st.selection = Some(Selection {
                                anchor: GridPoint { abs_line, col: 0 },
                                active: GridPoint { abs_line, col: cols.saturating_sub(1) },
                                kind: SelectionKind::Line,
                            });
                            if st.config.copy_on_select {
                                st.copy_selection(widget.upcast_ref());
                            }
                        }
                        _ => {
                            st.selection = Some(Selection {
                                anchor: GridPoint { abs_line, col },
                                active: GridPoint { abs_line, col },
                                kind: SelectionKind::Normal,
                            });
                        }
                    }
                    widget.queue_draw();
                } else if btn == 2 {
                    st_rc.borrow_mut().dirty_input = true;
                    st_rc.borrow().paste_from_primary(widget.upcast_ref());
                } else if btn == 3 {
                    let (rca, show_split) = {
                        let st = st_rc.borrow();
                        (st.config.right_click_action, st.show_split_menu_items)
                    };
                    match rca {
                        RightClickAction::Paste => {
                            st_rc.borrow_mut().dirty_input = true;
                            st_rc.borrow().paste_from_clipboard(widget.upcast_ref());
                        }
                        RightClickAction::Copy => st_rc.borrow().copy_selection(widget.upcast_ref()),
                        RightClickAction::CopyOrPaste => {
                            let has_sel = st_rc.borrow().selection.is_some();
                            if has_sel {
                                st_rc.borrow().copy_selection(widget.upcast_ref());
                            } else {
                                st_rc.borrow_mut().dirty_input = true;
                                st_rc.borrow().paste_from_clipboard(widget.upcast_ref());
                            }
                        }
                        RightClickAction::ContextMenu => {
                            show_context_menu(widget.upcast_ref(), x, y, show_split, Rc::clone(&act_cb));
                        }
                        RightClickAction::Ignore => {}
                    }
                }
            });
            self.widget.add_controller(click);
        }

        // Drag selection controller
        {
            let drag = gtk::GestureDrag::new();
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            drag.connect_drag_update(move |g, off_x, off_y| {
                let Some((sx, sy)) = g.start_point() else {
                    return;
                };
                if off_x.abs() < 2.0 && off_y.abs() < 2.0 {
                    return;
                }
                let mut st = st_rc.borrow_mut();
                let (row, col) = st.cell_from_xy(sx + off_x, sy + off_y);
                let abs_line = st.terminal.grid().viewport_to_abs(row);
                if let Some(ref mut sel) = st.selection {
                    sel.active = GridPoint { abs_line, col };
                    widget.queue_draw();
                }
            });
            self.widget.add_controller(drag);
        }

        // File drag-and-drop -> shell-escaped paths (supports FileList, gio::File, and URI strings)
        {
            let drop = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
            drop.set_types(&[
                gdk::FileList::static_type(),
                gio::File::static_type(),
                glib::Type::STRING,
            ]);
            let st_rc = Rc::clone(&self.state);
            let widget = self.widget.clone();
            drop.connect_drop(move |_, val, _, _| {
                let paths = extract_dropped_paths_from_value(val);
                if paths.is_empty() {
                    return false;
                }
                let mut escaped = String::new();
                for p in paths {
                    escaped.push_str(&shell_single_quote(&p.to_string_lossy()));
                    escaped.push(' ');
                }
                {
                    let mut st = st_rc.borrow_mut();
                    st.dirty_input = true;
                    st.write_pty(escaped.as_bytes());
                }
                widget.grab_focus();
                true
            });
            self.widget.add_controller(drop);
        }
    }
}

fn scroll_to_abs_line(term: &mut Terminal, abs_line: usize) {
    let sb = term.grid().scrollback.len();
    if abs_line < sb {
        term.grid_mut().scroll_offset = (sb - abs_line).min(sb);
    } else {
        term.grid_mut().scroll_offset = 0;
    }
}

fn match_binding(
    cfg: &Config,
    keyval: gdk::Key,
    ctrl: bool,
    shift: bool,
    alt: bool,
    super_key: bool,
) -> Option<Action> {
    let key_name = match keyval {
        gdk::Key::Return | gdk::Key::KP_Enter => "return".to_string(),
        gdk::Key::Tab | gdk::Key::ISO_Left_Tab => "tab".to_string(),
        gdk::Key::Escape => "escape".to_string(),
        gdk::Key::Page_Up => "page_up".to_string(),
        gdk::Key::Page_Down => "page_down".to_string(),
        gdk::Key::Home => "home".to_string(),
        gdk::Key::End => "end".to_string(),
        gdk::Key::Insert => "insert".to_string(),
        gdk::Key::Up => "up".to_string(),
        gdk::Key::Down => "down".to_string(),
        gdk::Key::Left => "left".to_string(),
        gdk::Key::Right => "right".to_string(),
        gdk::Key::plus | gdk::Key::KP_Add => "plus".to_string(),
        gdk::Key::equal => "equal".to_string(),
        gdk::Key::minus | gdk::Key::KP_Subtract => "minus".to_string(),
        gdk::Key::comma => "comma".to_string(),
        gdk::Key::bracketleft => "bracketleft".to_string(),
        gdk::Key::bracketright => "bracketright".to_string(),
        other => other.name()?.to_ascii_lowercase(),
    };

    for kb in cfg.keybinds.iter().rev() {
        if kb.spec.mods.ctrl == ctrl
            && kb.spec.mods.shift == shift
            && kb.spec.mods.alt == alt
            && kb.spec.mods.super_key == super_key
            && kb.spec.key == key_name
        {
            return Some(kb.action.clone());
        }
    }
    None
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn paths_equal(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    false
}

fn extract_dropped_paths_from_value(val: &glib::Value) -> Vec<PathBuf> {
    if let Ok(list) = val.get::<gdk::FileList>() {
        let mut out = Vec::new();
        for f in list.files() {
            if let Some(p) = f.path() {
                out.push(p);
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    if let Ok(file) = val.get::<gio::File>() {
        if let Some(p) = file.path() {
            return vec![p];
        }
    }
    if let Ok(s) = val.get::<String>() {
        let mut out = Vec::new();
        for line in s.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with("file://") {
                if let Some(p) = gio::File::for_uri(trimmed).path() {
                    out.push(p);
                }
            } else if trimmed.starts_with('/') {
                out.push(PathBuf::from(trimmed));
            }
        }
        return out;
    }
    Vec::new()
}

fn show_context_menu(
    widget: &gtk::Widget,
    x: f64,
    y: f64,
    show_split_items: bool,
    on_action: Rc<dyn Fn(&Action)>,
) {
    let popover = gtk::Popover::new();
    popover.set_parent(widget);
    popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.set_has_arrow(false);

    let bx = gtk::Box::new(gtk::Orientation::Vertical, 2);
    bx.set_margin_top(4);
    bx.set_margin_bottom(4);
    bx.set_margin_start(4);
    bx.set_margin_end(4);

    let full_items: &[(&str, Action)] = &[
        ("コピー", Action::CopyToClipboard),
        ("貼り付け", Action::PasteFromClipboard),
        ("すべて選択", Action::SelectAll),
        ("検索...", Action::StartSearch),
        ("左右に分割", Action::NewSplit(ringo_term_config::SplitDir::Right)),
        ("上下に分割", Action::NewSplit(ringo_term_config::SplitDir::Down)),
        ("現在のペインを閉じる", Action::CloseSurface),
        ("タブを閉じる", Action::CloseTab),
        ("コマンドパレット...", Action::ToggleCommandPalette),
        ("ディレクトリツリー", Action::ToggleSidebar),
        ("インスペクター", Action::ToggleInspector),
        ("設定を開く", Action::OpenConfig),
        ("画面をクリア", Action::ClearScreen),
    ];
    let embedded_items: &[(&str, Action)] = &[
        ("コピー", Action::CopyToClipboard),
        ("貼り付け", Action::PasteFromClipboard),
        ("すべて選択", Action::SelectAll),
        ("画面をクリア", Action::ClearScreen),
    ];
    let items = if show_split_items {
        full_items
    } else {
        embedded_items
    };

    for (label, act) in items {
        let lbl = gtk::Label::new(Some(label));
        lbl.set_xalign(0.0);
        lbl.set_halign(gtk::Align::Start);
        let btn = gtk::Button::new();
        btn.set_child(Some(&lbl));
        btn.set_hexpand(true);
        btn.add_css_class("flat");
        let p = popover.clone();
        let cb = Rc::clone(&on_action);
        let a = act.clone();
        btn.connect_clicked(move |_| {
            p.popdown();
            cb(&a);
        });
        bx.append(&btn);
    }

    popover.set_child(Some(&bx));
    let p_clean = popover.clone();
    popover.connect_closed(move |_| {
        p_clean.unparent();
    });
    popover.popup();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synced_bg_opacity_scales_monotonically_and_clamps() {
        assert!((synced_bg_opacity(0.0) - 0.35).abs() < 1e-6);
        assert!((synced_bg_opacity(0.5) - 0.665).abs() < 1e-6);
        assert!((synced_bg_opacity(0.64) - 0.753).abs() < 1e-6);
        assert!((synced_bg_opacity(0.73) - 0.810).abs() < 1e-6);
        assert!((synced_bg_opacity(1.0) - 0.98).abs() < 1e-6);
        assert!((synced_bg_opacity(-1.0) - 0.35).abs() < 1e-6);
        assert!((synced_bg_opacity(2.0) - 0.98).abs() < 1e-6);
        assert!((synced_bg_opacity(f64::NAN) - 0.665).abs() < 1e-6);
    }

    #[test]
    fn resolve_effective_bg_opacity_respects_precedence() {
        let mut cfg = Config::default();
        assert!((resolve_effective_bg_opacity(&cfg, 0.0, None) - 0.35).abs() < 1e-6);
        assert!((resolve_effective_bg_opacity(&cfg, 0.64, None) - 0.753).abs() < 1e-6);

        // Explicit background-opacity = 1.0 disables sync in favor of fully opaque.
        cfg.background_opacity = 1.0;
        assert!((resolve_effective_bg_opacity(&cfg, 0.0, None) - 1.0).abs() < 1e-6);

        // Disabling ringo_glass_tint_sync uses background_opacity directly.
        cfg.background_opacity = 0.82;
        cfg.ringo_glass_tint_sync = false;
        assert!((resolve_effective_bg_opacity(&cfg, 0.0, None) - 0.82).abs() < 1e-6);

        // CLI override beats synced glass-tint.
        cfg.ringo_glass_tint_sync = true;
        cfg.cli_background_opacity_override = Some(0.55);
        assert!((resolve_effective_bg_opacity(&cfg, 0.9, None) - 0.55).abs() < 1e-6);

        // Runtime toggle override beats CLI override and sync.
        assert!((resolve_effective_bg_opacity(&cfg, 0.9, Some(1.0)) - 1.0).abs() < 1e-6);
    }
}
