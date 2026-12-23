//! Complete VT terminal state machine implementing `Perform` with events, reflow,
//! semantic prompts, OSC/DCS/APC handling, and unit tests.

use std::collections::VecDeque;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;

use crate::cell::{Cell, CellFlags, CellStyle, HyperlinkStore, UnderlineStyle};
use crate::color::{Color, Rgb, XTERM_256_PALETTE};
use crate::grid::{Grid, PromptMark, PromptMarkKind};
use crate::kitty_gfx::KittyGfxStore;
use crate::modes::{CursorShape, CursorStyle, DecModes, MouseEncoding, MouseMode};
use crate::parser::{CsiParams, Parser, Perform};
use crate::unicode_width::char_width;

const INSPECTOR_TRACE_LIMIT: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    WriteBack(Vec<u8>),
    TitleChanged(String),
    CwdChanged(String),
    Bell,
    ClipboardSet { selection: char, text: String },
    ClipboardQuery { selection: char },
    Notification { title: String, body: String },
    PaletteChanged,
    PromptMark { kind: PromptMarkKind, exit_code: Option<i32> },
}

#[derive(Clone, Debug)]
struct SavedCursor {
    row: usize,
    col: usize,
    pending_wrap: bool,
    style: CellStyle,
    origin_mode: bool,
    auto_wrap: bool,
    g0_graphics: bool,
    g1_graphics: bool,
    shift_out: bool,
}

impl Default for SavedCursor {
    fn default() -> Self {
        Self {
            row: 0,
            col: 0,
            pending_wrap: false,
            style: CellStyle::default(),
            origin_mode: false,
            auto_wrap: true,
            g0_graphics: false,
            g1_graphics: false,
            shift_out: false,
        }
    }
}

pub struct Terminal {
    parser: Parser,
    pub primary: Grid,
    pub alternate: Grid,
    pub modes: DecModes,
    pub style: CellStyle,
    saved_primary: SavedCursor,
    saved_alt: SavedCursor,
    tab_stops: Vec<bool>,
    g0_graphics: bool,
    g1_graphics: bool,
    shift_out: bool,
    last_printed: Option<char>,
    pub title: String,
    pub cwd: Option<String>,
    pub hyperlinks: HyperlinkStore,
    pub kitty_gfx: KittyGfxStore,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub default_cursor: Rgb,
    pub ansi16: [Rgb; 16],
    pub color_overrides: [Option<Rgb>; 256],
    pub fg_override: Option<Rgb>,
    pub bg_override: Option<Rgb>,
    pub cursor_override: Option<Rgb>,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    pub clipboard_read_allowed: bool,
    pub clipboard_write_allowed: bool,
    pub dirty: bool,
    pub events: Vec<TerminalEvent>,
    pub recent_sequences: VecDeque<String>,
}

impl Terminal {
    pub fn new(rows: usize, cols: usize, scrollback_limit: usize) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let mut tab_stops = vec![false; cols];
        for c in (0..cols).step_by(8) {
            tab_stops[c] = true;
        }
        Self {
            parser: Parser::new(),
            primary: Grid::new(rows, cols, scrollback_limit),
            alternate: Grid::new(rows, cols, 0),
            modes: DecModes::default(),
            style: CellStyle::default(),
            saved_primary: SavedCursor::default(),
            saved_alt: SavedCursor::default(),
            tab_stops,
            g0_graphics: false,
            g1_graphics: false,
            shift_out: false,
            last_printed: None,
            title: "ringo-terminal".to_string(),
            cwd: None,
            hyperlinks: HyperlinkStore::new(),
            kitty_gfx: KittyGfxStore::new(),
            default_fg: Rgb::new(0xf4, 0xf5, 0xf8),
            default_bg: Rgb::new(0x16, 0x17, 0x1c),
            default_cursor: Rgb::new(0x35, 0x84, 0xe4),
            ansi16: std::array::from_fn(|i| XTERM_256_PALETTE[i]),
            color_overrides: [None; 256],
            fg_override: None,
            bg_override: None,
            cursor_override: None,
            cell_width_px: 9,
            cell_height_px: 19,
            clipboard_read_allowed: true,
            clipboard_write_allowed: true,
            dirty: true,
            events: Vec::new(),
            recent_sequences: VecDeque::with_capacity(INSPECTOR_TRACE_LIMIT),
        }
    }

    pub fn grid(&self) -> &Grid {
        if self.modes.alt_screen {
            &self.alternate
        } else {
            &self.primary
        }
    }

    pub fn grid_mut(&mut self) -> &mut Grid {
        if self.modes.alt_screen {
            &mut self.alternate
        } else {
            &mut self.primary
        }
    }

    pub fn rows(&self) -> usize {
        self.grid().rows
    }

    pub fn cols(&self) -> usize {
        self.grid().cols
    }

    pub fn effective_fg(&self) -> Rgb {
        self.fg_override.unwrap_or(self.default_fg)
    }

    pub fn effective_bg(&self) -> Rgb {
        self.bg_override.unwrap_or(self.default_bg)
    }

    pub fn effective_cursor(&self) -> Rgb {
        self.cursor_override.unwrap_or(self.default_cursor)
    }

    pub fn set_base_palette(&mut self, fg: Rgb, bg: Rgb, cursor: Rgb, ansi16: [Rgb; 16]) {
        self.default_fg = fg;
        self.default_bg = bg;
        self.default_cursor = cursor;
        self.ansi16 = ansi16;
        self.dirty = true;
        self.primary.mark_all_dirty();
        self.alternate.mark_all_dirty();
    }

    pub fn resolve_color(&self, color: Color, is_bg: bool) -> Rgb {
        let default = if is_bg {
            self.effective_bg()
        } else {
            self.effective_fg()
        };
        color.resolve(&self.ansi16, default, &self.color_overrides)
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let mut parser = std::mem::take(&mut self.parser);
        parser.advance(self, bytes);
        self.parser = parser;
    }

    pub fn drain_events(&mut self) -> Vec<TerminalEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn resize(&mut self, new_rows: usize, new_cols: usize) {
        let new_rows = new_rows.max(1);
        let new_cols = new_cols.max(1);
        self.primary.resize(new_rows, new_cols, true);
        self.alternate.resize(new_rows, new_cols, false);
        self.tab_stops.resize(new_cols, false);
        for c in (0..new_cols).step_by(8) {
            if c >= self.tab_stops.len() {
                break;
            }
            if !self.tab_stops.iter().any(|&t| t) {
                self.tab_stops[c] = true;
            }
        }
        self.dirty = true;
    }

    pub fn hard_reset(&mut self) {
        let rows = self.primary.rows;
        let cols = self.primary.cols;
        let sb = self.primary.scrollback_limit;
        self.primary = Grid::new(rows, cols, sb);
        self.alternate = Grid::new(rows, cols, 0);
        self.modes = DecModes::default();
        self.style.reset();
        self.saved_primary = SavedCursor::default();
        self.saved_alt = SavedCursor::default();
        self.tab_stops = (0..cols).map(|c| c % 8 == 0).collect();
        self.g0_graphics = false;
        self.g1_graphics = false;
        self.shift_out = false;
        self.last_printed = None;
        self.color_overrides = [None; 256];
        self.fg_override = None;
        self.bg_override = None;
        self.cursor_override = None;
        self.kitty_gfx.clear();
        self.hyperlinks.clear();
        self.dirty = true;
    }

    fn record_trace(&mut self, s: String) {
        if self.recent_sequences.len() >= INSPECTOR_TRACE_LIMIT {
            self.recent_sequences.pop_front();
        }
        self.recent_sequences.push_back(s);
    }

    fn blank_cell(&self) -> Cell {
        Cell::blank(Color::Default, self.style.bg)
    }

    fn save_cursor(&mut self) {
        let (row, col, pending_wrap) = {
            let g = self.grid();
            (g.cursor_row, g.cursor_col, g.pending_wrap)
        };
        let saved = SavedCursor {
            row,
            col,
            pending_wrap,
            style: self.style.clone(),
            origin_mode: self.modes.origin_mode,
            auto_wrap: self.modes.auto_wrap,
            g0_graphics: self.g0_graphics,
            g1_graphics: self.g1_graphics,
            shift_out: self.shift_out,
        };
        if self.modes.alt_screen {
            self.saved_alt = saved;
        } else {
            self.saved_primary = saved;
        }
    }

    fn restore_cursor(&mut self) {
        let saved = if self.modes.alt_screen {
            self.saved_alt.clone()
        } else {
            self.saved_primary.clone()
        };
        self.style = saved.style;
        self.modes.origin_mode = saved.origin_mode;
        self.modes.auto_wrap = saved.auto_wrap;
        self.g0_graphics = saved.g0_graphics;
        self.g1_graphics = saved.g1_graphics;
        self.shift_out = saved.shift_out;
        let g = self.grid_mut();
        g.cursor_row = saved.row.min(g.rows.saturating_sub(1));
        g.cursor_col = saved.col.min(g.cols.saturating_sub(1));
        g.pending_wrap = saved.pending_wrap;
        self.dirty = true;
    }

    fn line_feed(&mut self) {
        let fill = self.blank_cell();
        let alt = self.modes.alt_screen;
        let g = self.grid_mut();
        g.pending_wrap = false;
        if g.cursor_row == g.scroll_bottom {
            g.scroll_up(1, &fill, !alt);
        } else if g.cursor_row + 1 < g.rows {
            g.cursor_row += 1;
        }
        self.dirty = true;
    }

    fn reverse_index(&mut self) {
        let fill = self.blank_cell();
        let g = self.grid_mut();
        g.pending_wrap = false;
        if g.cursor_row == g.scroll_top {
            g.scroll_down(1, &fill);
        } else if g.cursor_row > 0 {
            g.cursor_row -= 1;
        }
        self.dirty = true;
    }

    fn set_alt_screen(&mut self, enable: bool, save_restore_cursor: bool, clear_on_enter: bool) {
        if self.modes.alt_screen == enable {
            return;
        }
        if enable {
            if save_restore_cursor {
                self.save_cursor();
            }
            self.modes.alt_screen = true;
            if clear_on_enter {
                let fill = Cell::blank(Color::Default, Color::Default);
                for row in &mut self.alternate.screen {
                    row.clear(&fill);
                }
                self.alternate.cursor_row = 0;
                self.alternate.cursor_col = 0;
                self.alternate.pending_wrap = false;
                self.alternate.reset_scroll_region();
            }
        } else {
            self.modes.alt_screen = false;
            if save_restore_cursor {
                self.restore_cursor();
            }
        }
        self.primary.mark_all_dirty();
        self.alternate.mark_all_dirty();
        self.dirty = true;
    }

    fn map_dec_special_graphics(ch: char) -> char {
        match ch {
            '`' => '◆',
            'a' => '▒',
            'f' => '°',
            'g' => '±',
            'j' => '┘',
            'k' => '┐',
            'l' => '┌',
            'm' => '└',
            'n' => '┼',
            'q' => '─',
            't' => '├',
            'u' => '┤',
            'v' => '┴',
            'w' => '┬',
            'x' => '│',
            'y' => '≤',
            'z' => '≥',
            '{' => 'π',
            '|' => '≠',
            '}' => '£',
            '~' => '·',
            _ => ch,
        }
    }

    fn put_char(&mut self, raw_ch: char) {
        let ch = if (self.shift_out && self.g1_graphics) || (!self.shift_out && self.g0_graphics) {
            Self::map_dec_special_graphics(raw_ch)
        } else {
            raw_ch
        };

        let width = char_width(ch);
        let fill = self.blank_cell();
        let alt = self.modes.alt_screen;
        let auto_wrap = self.modes.auto_wrap;
        let insert_mode = self.modes.insert_mode;
        let style = self.style.clone();

        let g = self.grid_mut();
        if width == 0 {
            let row_idx = g.cursor_row;
            let mut target_col = if g.pending_wrap {
                g.cursor_col
            } else {
                g.cursor_col.saturating_sub(1)
            };
            if target_col > 0 && g.screen[row_idx].cells[target_col].flags.contains(CellFlags::WIDE_SPACER) {
                target_col -= 1;
            }
            g.screen[row_idx].cells[target_col].push_combining(ch);
            g.screen[row_idx].dirty = true;
            self.dirty = true;
            return;
        }

        if g.pending_wrap {
            if auto_wrap {
                g.screen[g.cursor_row].wrapped = true;
                g.cursor_col = 0;
                if g.cursor_row == g.scroll_bottom {
                    g.scroll_up(1, &fill, !alt);
                } else if g.cursor_row + 1 < g.rows {
                    g.cursor_row += 1;
                }
            }
            g.pending_wrap = false;
        }

        if width == 2 && g.cursor_col + 1 >= g.cols {
            if auto_wrap {
                // Fill remaining single column with blank and wrap to next line.
                g.screen[g.cursor_row].cells[g.cursor_col] = fill.clone();
                g.screen[g.cursor_row].wrapped = true;
                g.screen[g.cursor_row].dirty = true;
                g.cursor_col = 0;
                if g.cursor_row == g.scroll_bottom {
                    g.scroll_up(1, &fill, !alt);
                } else if g.cursor_row + 1 < g.rows {
                    g.cursor_row += 1;
                }
            } else {
                g.cursor_col = g.cols.saturating_sub(2);
            }
        }

        let row_idx = g.cursor_row;
        let col_idx = g.cursor_col;

        if insert_mode {
            let row = &mut g.screen[row_idx];
            for _ in 0..width.min(g.cols - col_idx) {
                row.cells.pop();
                row.cells.insert(col_idx, fill.clone());
            }
        }

        // Clean up any wide char we are overwriting.
        {
            let row = &mut g.screen[row_idx];
            if row.cells[col_idx].flags.contains(CellFlags::WIDE_SPACER) && col_idx > 0 {
                row.cells[col_idx - 1] = fill.clone();
            }
            if row.cells[col_idx].flags.contains(CellFlags::WIDE_CHAR) && col_idx + 1 < g.cols {
                row.cells[col_idx + 1] = fill.clone();
            }
            if width == 2 && col_idx + 1 < g.cols && row.cells[col_idx + 1].flags.contains(CellFlags::WIDE_CHAR) && col_idx + 2 < g.cols {
                row.cells[col_idx + 2] = fill.clone();
            }

            style.apply_to(&mut row.cells[col_idx], ch, width == 2);
            if width == 2 && col_idx + 1 < g.cols {
                let mut spacer = Cell::blank(style.fg, style.bg);
                spacer.flags = CellFlags::WIDE_SPACER;
                spacer.hyperlink_id = style.hyperlink_id;
                row.cells[col_idx + 1] = spacer;
            }
            row.dirty = true;
        }

        if g.cursor_col + width >= g.cols {
            g.cursor_col = g.cols.saturating_sub(1);
            if auto_wrap {
                g.pending_wrap = true;
            }
        } else {
            g.cursor_col += width;
        }

        self.last_printed = Some(ch);
        self.dirty = true;
    }

    fn apply_sgr(&mut self, params: &CsiParams) {
        if params.is_empty() {
            self.style.reset();
            return;
        }

        let mut i = 0;
        while i < params.len() {
            let p = params.get(i).unwrap_or(0);
            let sub_len = params.sub_len(i);
            match p {
                0 => self.style.reset(),
                1 => self.style.flags.insert(CellFlags::BOLD),
                2 => self.style.flags.insert(CellFlags::FAINT),
                3 => self.style.flags.insert(CellFlags::ITALIC),
                4 => {
                    if sub_len >= 2 {
                        self.style.underline = match params.get_sub(i, 1).unwrap_or(0) {
                            0 => UnderlineStyle::None,
                            1 => UnderlineStyle::Single,
                            2 => UnderlineStyle::Double,
                            3 => UnderlineStyle::Curly,
                            4 => UnderlineStyle::Dotted,
                            5 => UnderlineStyle::Dashed,
                            _ => UnderlineStyle::Single,
                        };
                    } else {
                        self.style.underline = UnderlineStyle::Single;
                    }
                }
                5 | 6 => self.style.flags.insert(CellFlags::BLINK),
                7 => self.style.flags.insert(CellFlags::INVERSE),
                8 => self.style.flags.insert(CellFlags::INVISIBLE),
                9 => self.style.flags.insert(CellFlags::STRIKETHROUGH),
                21 => self.style.underline = UnderlineStyle::Double,
                22 => self.style.flags.remove(CellFlags::BOLD | CellFlags::FAINT),
                23 => self.style.flags.remove(CellFlags::ITALIC),
                24 => self.style.underline = UnderlineStyle::None,
                25 => self.style.flags.remove(CellFlags::BLINK),
                27 => self.style.flags.remove(CellFlags::INVERSE),
                28 => self.style.flags.remove(CellFlags::INVISIBLE),
                29 => self.style.flags.remove(CellFlags::STRIKETHROUGH),
                30..=37 => self.style.fg = Color::Indexed((p - 30) as u8),
                38 => {
                    if let Some((color, consumed)) = parse_extended_color(params, i) {
                        self.style.fg = color;
                        i += consumed;
                    }
                }
                39 => self.style.fg = Color::Default,
                40..=47 => self.style.bg = Color::Indexed((p - 40) as u8),
                48 => {
                    if let Some((color, consumed)) = parse_extended_color(params, i) {
                        self.style.bg = color;
                        i += consumed;
                    }
                }
                49 => self.style.bg = Color::Default,
                53 => self.style.flags.insert(CellFlags::OVERLINE),
                55 => self.style.flags.remove(CellFlags::OVERLINE),
                58 => {
                    if let Some((color, consumed)) = parse_extended_color(params, i) {
                        self.style.underline_color = color;
                        i += consumed;
                    }
                }
                59 => self.style.underline_color = Color::Default,
                90..=97 => self.style.fg = Color::Indexed((p - 90 + 8) as u8),
                100..=107 => self.style.bg = Color::Indexed((p - 100 + 8) as u8),
                _ => {}
            }
            i += 1;
        }
    }

    fn set_dec_mode(&mut self, mode: u16, enable: bool) {
        match mode {
            1 => self.modes.cursor_keys_app = enable,
            5 => {
                self.modes.reverse_video = enable;
                self.dirty = true;
            }
            6 => {
                self.modes.origin_mode = enable;
                let g = self.grid_mut();
                g.cursor_row = if enable { g.scroll_top } else { 0 };
                g.cursor_col = 0;
                g.pending_wrap = false;
            }
            7 => self.modes.auto_wrap = enable,
            9 => {
                if enable {
                    self.modes.mouse_mode = MouseMode::X10;
                } else if self.modes.mouse_mode == MouseMode::X10 {
                    self.modes.mouse_mode = MouseMode::None;
                }
            }
            25 => {
                self.modes.cursor_visible = enable;
                self.dirty = true;
            }
            47 => self.set_alt_screen(enable, false, false),
            1000 => {
                if enable {
                    self.modes.mouse_mode = MouseMode::Normal;
                } else if self.modes.mouse_mode == MouseMode::Normal {
                    self.modes.mouse_mode = MouseMode::None;
                }
            }
            1002 => {
                if enable {
                    self.modes.mouse_mode = MouseMode::Button;
                } else if self.modes.mouse_mode == MouseMode::Button {
                    self.modes.mouse_mode = MouseMode::None;
                }
            }
            1003 => {
                if enable {
                    self.modes.mouse_mode = MouseMode::Any;
                } else if self.modes.mouse_mode == MouseMode::Any {
                    self.modes.mouse_mode = MouseMode::None;
                }
            }
            1004 => self.modes.focus_events = enable,
            1005 => {
                if enable {
                    self.modes.mouse_encoding = MouseEncoding::Utf8;
                } else if self.modes.mouse_encoding == MouseEncoding::Utf8 {
                    self.modes.mouse_encoding = MouseEncoding::X10;
                }
            }
            1006 => {
                if enable {
                    self.modes.mouse_encoding = MouseEncoding::Sgr;
                } else if self.modes.mouse_encoding == MouseEncoding::Sgr {
                    self.modes.mouse_encoding = MouseEncoding::X10;
                }
            }
            1015 => {
                if enable {
                    self.modes.mouse_encoding = MouseEncoding::Urxvt;
                } else if self.modes.mouse_encoding == MouseEncoding::Urxvt {
                    self.modes.mouse_encoding = MouseEncoding::X10;
                }
            }
            1047 => self.set_alt_screen(enable, false, true),
            1048 => {
                if enable {
                    self.save_cursor();
                } else {
                    self.restore_cursor();
                }
            }
            1049 => self.set_alt_screen(enable, true, true),
            2004 => self.modes.bracketed_paste = enable,
            2026 => {
                self.modes.sync_output = enable;
                if !enable {
                    self.dirty = true;
                }
            }
            2027 => self.modes.grapheme_cluster = enable,
            _ => {}
        }
    }
}

fn parse_extended_color(params: &CsiParams, idx: usize) -> Option<(Color, usize)> {
    // Subparameter form: 38:5:idx or 38:2:cs:r:g:b or 38:2:r:g:b
    let sub_len = params.sub_len(idx);
    if sub_len >= 3 {
        let mode = params.get_sub(idx, 1)?;
        if mode == 5 {
            let n = params.get_sub(idx, 2)?;
            return Some((Color::Indexed(n.min(255) as u8), 0));
        } else if mode == 2 {
            let (r, g, b) = if sub_len >= 6 {
                (
                    params.get_sub(idx, 3)?,
                    params.get_sub(idx, 4)?,
                    params.get_sub(idx, 5)?,
                )
            } else if sub_len >= 5 {
                (
                    params.get_sub(idx, 2)?,
                    params.get_sub(idx, 3)?,
                    params.get_sub(idx, 4)?,
                )
            } else {
                return None;
            };
            return Some((Color::TrueColor(Rgb::new(r as u8, g as u8, b as u8)), 0));
        }
    }
    // Semicolon form: 38;5;idx or 38;2;r;g;b
    let mode = params.get(idx + 1)?;
    match mode {
        5 => {
            let n = params.get(idx + 2)?;
            Some((Color::Indexed(n.min(255) as u8), 2))
        }
        2 => {
            let r = params.get(idx + 2)?;
            let g = params.get(idx + 3)?;
            let b = params.get(idx + 4)?;
            Some((Color::TrueColor(Rgb::new(r as u8, g as u8, b as u8)), 4))
        }
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_osc7_cwd(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    Some(percent_decode(&rest[slash..]))
}

impl Perform for Terminal {
    fn print(&mut self, ch: char) {
        self.put_char(ch);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.events.push(TerminalEvent::Bell),
            0x08 => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_col = g.cursor_col.saturating_sub(1);
                self.dirty = true;
            }
            0x09 => {
                let cols = self.cols();
                let mut next = self.grid().cursor_col + 1;
                while next < cols && !self.tab_stops.get(next).copied().unwrap_or(false) {
                    next += 1;
                }
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_col = next.min(cols - 1);
                self.dirty = true;
            }
            0x0a | 0x0b | 0x0c => {
                if self.modes.linefeed_newline {
                    self.grid_mut().cursor_col = 0;
                }
                self.line_feed();
            }
            0x0d => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_col = 0;
                self.dirty = true;
            }
            0x0e => self.shift_out = true,
            0x0f => self.shift_out = false,
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], final_byte: u8) {
        match (intermediates, final_byte) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([], b'D') => self.line_feed(),
            ([], b'E') => {
                self.grid_mut().cursor_col = 0;
                self.line_feed();
            }
            ([], b'H') => {
                let col = self.grid().cursor_col;
                if let Some(slot) = self.tab_stops.get_mut(col) {
                    *slot = true;
                }
            }
            ([], b'M') => self.reverse_index(),
            ([], b'c') => self.hard_reset(),
            ([], b'=') => self.modes.keypad_app = true,
            ([], b'>') => self.modes.keypad_app = false,
            ([b'('], b'0') => self.g0_graphics = true,
            ([b'('], b'B') => self.g0_graphics = false,
            ([b')'], b'0') => self.g1_graphics = true,
            ([b')'], b'B') => self.g1_graphics = false,
            ([b'#'], b'8') => {
                // DECALN screen alignment test
                let fill = Cell { ch: 'E', ..Cell::default() };
                let g = self.grid_mut();
                for row in &mut g.screen {
                    row.clear(&fill);
                }
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], final_byte: u8) {
        if intermediates != [b'?'] && intermediates != [b'>'] && final_byte != b'm' {
            self.record_trace(format!(
                "CSI {}{}{}",
                String::from_utf8_lossy(intermediates),
                params
                    .iter()
                    .map(|p| p.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(":"))
                    .collect::<Vec<_>>()
                    .join(";"),
                final_byte as char
            ));
        }

        let p0 = params.get_or(0, 1) as usize;
        let fill = self.blank_cell();

        match (intermediates, final_byte) {
            ([], b'@') => {
                // ICH - Insert blank chars
                let g = self.grid_mut();
                let col = g.cursor_col;
                let row = &mut g.screen[g.cursor_row];
                let n = p0.min(g.cols.saturating_sub(col));
                for _ in 0..n {
                    row.cells.pop();
                    row.cells.insert(col, fill.clone());
                }
                row.dirty = true;
                self.dirty = true;
            }
            ([], b'A') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                let min_r = if g.cursor_row >= g.scroll_top { g.scroll_top } else { 0 };
                g.cursor_row = g.cursor_row.saturating_sub(p0).max(min_r);
                self.dirty = true;
            }
            ([], b'B') | ([], b'e') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                let max_r = if g.cursor_row <= g.scroll_bottom {
                    g.scroll_bottom
                } else {
                    g.rows - 1
                };
                g.cursor_row = (g.cursor_row + p0).min(max_r);
                self.dirty = true;
            }
            ([], b'C') | ([], b'a') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_col = (g.cursor_col + p0).min(g.cols - 1);
                self.dirty = true;
            }
            ([], b'D') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_col = g.cursor_col.saturating_sub(p0);
                self.dirty = true;
            }
            ([], b'E') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_row = (g.cursor_row + p0).min(g.rows - 1);
                g.cursor_col = 0;
                self.dirty = true;
            }
            ([], b'F') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_row = g.cursor_row.saturating_sub(p0);
                g.cursor_col = 0;
                self.dirty = true;
            }
            ([], b'G') | ([], b'`') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_col = p0.saturating_sub(1).min(g.cols - 1);
                self.dirty = true;
            }
            ([], b'H') | ([], b'f') => {
                let row = params.get_or(0, 1) as usize;
                let col = params.get_or(1, 1) as usize;
                let origin = self.modes.origin_mode;
                let g = self.grid_mut();
                g.pending_wrap = false;
                let base = if origin { g.scroll_top } else { 0 };
                let max_r = if origin { g.scroll_bottom } else { g.rows - 1 };
                g.cursor_row = (base + row.saturating_sub(1)).min(max_r);
                g.cursor_col = col.saturating_sub(1).min(g.cols - 1);
                self.dirty = true;
            }
            ([], b'I') => {
                for _ in 0..p0 {
                    self.execute(0x09);
                }
            }
            ([], b'J') => {
                let mode = params.get(0).unwrap_or(0);
                let g = self.grid_mut();
                match mode {
                    0 => {
                        let r = g.cursor_row;
                        let c = g.cursor_col;
                        g.screen[r].clear_range(c, g.cols, &fill);
                        for row in &mut g.screen[r + 1..] {
                            row.clear(&fill);
                        }
                    }
                    1 => {
                        let r = g.cursor_row;
                        let c = g.cursor_col;
                        for row in &mut g.screen[..r] {
                            row.clear(&fill);
                        }
                        g.screen[r].clear_range(0, c + 1, &fill);
                    }
                    2 => {
                        for row in &mut g.screen {
                            row.clear(&fill);
                        }
                    }
                    3 => {
                        g.clear_scrollback();
                    }
                    _ => {}
                }
                self.dirty = true;
            }
            ([], b'K') => {
                let mode = params.get(0).unwrap_or(0);
                let g = self.grid_mut();
                let r = g.cursor_row;
                let c = g.cursor_col;
                match mode {
                    0 => g.screen[r].clear_range(c, g.cols, &fill),
                    1 => g.screen[r].clear_range(0, c + 1, &fill),
                    2 => g.screen[r].clear(&fill),
                    _ => {}
                }
                self.dirty = true;
            }
            ([], b'L') => {
                let g = self.grid_mut();
                if g.cursor_row >= g.scroll_top && g.cursor_row <= g.scroll_bottom {
                    let top = g.cursor_row;
                    let bot = g.scroll_bottom;
                    let n = p0.min(bot - top + 1);
                    for _ in 0..n {
                        g.screen.remove(bot);
                        g.screen.insert(top, crate::grid::Row::new(g.cols, &fill));
                    }
                    for r in &mut g.screen[top..=bot] {
                        r.dirty = true;
                    }
                }
                self.dirty = true;
            }
            ([], b'M') => {
                let g = self.grid_mut();
                if g.cursor_row >= g.scroll_top && g.cursor_row <= g.scroll_bottom {
                    let top = g.cursor_row;
                    let bot = g.scroll_bottom;
                    let n = p0.min(bot - top + 1);
                    for _ in 0..n {
                        g.screen.remove(top);
                        g.screen.insert(bot, crate::grid::Row::new(g.cols, &fill));
                    }
                    for r in &mut g.screen[top..=bot] {
                        r.dirty = true;
                    }
                }
                self.dirty = true;
            }
            ([], b'P') => {
                // DCH
                let g = self.grid_mut();
                let col = g.cursor_col;
                let row = &mut g.screen[g.cursor_row];
                let n = p0.min(g.cols.saturating_sub(col));
                for _ in 0..n {
                    row.cells.remove(col);
                    row.cells.push(fill.clone());
                }
                row.dirty = true;
                self.dirty = true;
            }
            ([], b'S') => {
                let alt = self.modes.alt_screen;
                self.grid_mut().scroll_up(p0, &fill, !alt);
                self.dirty = true;
            }
            ([], b'T') => {
                self.grid_mut().scroll_down(p0, &fill);
                self.dirty = true;
            }
            ([], b'X') => {
                // ECH
                let g = self.grid_mut();
                let r = g.cursor_row;
                let c = g.cursor_col;
                g.screen[r].clear_range(c, c + p0, &fill);
                self.dirty = true;
            }
            ([], b'Z') => {
                // CBT - Back tab
                let mut col = self.grid().cursor_col;
                for _ in 0..p0 {
                    while col > 0 {
                        col -= 1;
                        if self.tab_stops.get(col).copied().unwrap_or(false) {
                            break;
                        }
                    }
                }
                let g = self.grid_mut();
                g.cursor_col = col;
                g.pending_wrap = false;
                self.dirty = true;
            }
            ([], b'b') => {
                // REP
                if let Some(ch) = self.last_printed {
                    for _ in 0..p0.min(4096) {
                        self.put_char(ch);
                    }
                }
            }
            ([], b'c') => {
                // DA1
                if params.get(0).unwrap_or(0) == 0 {
                    self.events
                        .push(TerminalEvent::WriteBack(b"\x1b[?62;22c".to_vec()));
                }
            }
            ([b'>'], b'c') => {
                // DA2
                self.events
                    .push(TerminalEvent::WriteBack(b"\x1b[>1;10;0c".to_vec()));
            }
            ([], b'd') => {
                let g = self.grid_mut();
                g.pending_wrap = false;
                g.cursor_row = p0.saturating_sub(1).min(g.rows - 1);
                self.dirty = true;
            }
            ([], b'g') => {
                match params.get(0).unwrap_or(0) {
                    0 => {
                        let c = self.grid().cursor_col;
                        if let Some(slot) = self.tab_stops.get_mut(c) {
                            *slot = false;
                        }
                    }
                    3 => {
                        self.tab_stops.fill(false);
                    }
                    _ => {}
                }
            }
            ([], b'h') => {
                for p in params.iter() {
                    match p[0] {
                        4 => self.modes.insert_mode = true,
                        20 => self.modes.linefeed_newline = true,
                        _ => {}
                    }
                }
            }
            ([], b'l') => {
                for p in params.iter() {
                    match p[0] {
                        4 => self.modes.insert_mode = false,
                        20 => self.modes.linefeed_newline = false,
                        _ => {}
                    }
                }
            }
            ([b'?'], b'h') => {
                for p in params.iter() {
                    self.set_dec_mode(p[0], true);
                }
            }
            ([b'?'], b'l') => {
                for p in params.iter() {
                    self.set_dec_mode(p[0], false);
                }
            }
            ([], b'm') => self.apply_sgr(params),
            ([b'>'], b'm') => {
                let res = params.get(0).unwrap_or(0);
                if res == 4 {
                    self.modes.modify_other_keys = params.get(1).unwrap_or(0).min(2) as u8;
                }
            }
            ([], b'n') => match params.get(0).unwrap_or(0) {
                5 => self.events.push(TerminalEvent::WriteBack(b"\x1b[0n".to_vec())),
                6 => {
                    let g = self.grid();
                    let resp = format!("\x1b[{};{}R", g.cursor_row + 1, g.cursor_col + 1);
                    self.events.push(TerminalEvent::WriteBack(resp.into_bytes()));
                }
                _ => {}
            },
            ([b'?'], b'n') => {
                if params.get(0).unwrap_or(0) == 6 {
                    let g = self.grid();
                    let resp = format!("\x1b[?{};{}R", g.cursor_row + 1, g.cursor_col + 1);
                    self.events.push(TerminalEvent::WriteBack(resp.into_bytes()));
                }
            }
            ([b'?', b'$'], b'p') => {
                let mode = params.get(0).unwrap_or(0);
                let status = self.modes.decrqm(mode);
                let resp = format!("\x1b[?{mode};{status}$y");
                self.events.push(TerminalEvent::WriteBack(resp.into_bytes()));
            }
            ([b'>'], b'q') => {
                // XTVERSION query (e.g., fish startup capability detection)
                if params.get(0).unwrap_or(0) == 0 {
                    let resp = format!("\x1bP>|ringo-terminal {}\x1b\\", env!("CARGO_PKG_VERSION"));
                    self.events.push(TerminalEvent::WriteBack(resp.into_bytes()));
                }
            }
            ([b' '], b'q') => {
                // DECSCUSR
                self.modes.cursor_style = match params.get(0).unwrap_or(0) {
                    0 | 1 => CursorStyle { shape: CursorShape::Block, blink: true },
                    2 => CursorStyle { shape: CursorShape::Block, blink: false },
                    3 => CursorStyle { shape: CursorShape::Underline, blink: true },
                    4 => CursorStyle { shape: CursorShape::Underline, blink: false },
                    5 => CursorStyle { shape: CursorShape::Bar, blink: true },
                    6 => CursorStyle { shape: CursorShape::Bar, blink: false },
                    _ => CursorStyle::default(),
                };
                self.dirty = true;
            }
            ([], b'r') => {
                // DECSTBM
                let rows = self.rows();
                let top = params.get_or(0, 1).saturating_sub(1) as usize;
                let bot = params.get_or(1, rows as u16).saturating_sub(1) as usize;
                if top < bot && bot < rows {
                    let origin = self.modes.origin_mode;
                    let g = self.grid_mut();
                    g.scroll_top = top;
                    g.scroll_bottom = bot;
                    g.cursor_row = if origin { top } else { 0 };
                    g.cursor_col = 0;
                    g.pending_wrap = false;
                }
            }
            ([], b's') => self.save_cursor(),
            ([], b'u') => self.restore_cursor(),
            ([b'>'], b'u') => {
                let flags = params.get(0).unwrap_or(0) as u8;
                self.modes.kitty_push(flags);
            }
            ([b'<'], b'u') => {
                let n = params.get_or(0, 1) as usize;
                self.modes.kitty_pop(n);
            }
            ([b'?'], b'u') => {
                let flags = self.modes.kitty_flags();
                self.events
                    .push(TerminalEvent::WriteBack(format!("\x1b[?{flags}u").into_bytes()));
            }
            ([b'='], b'u') => {
                let flags = params.get(0).unwrap_or(0) as u8;
                let mode = params.get_or(1, 1) as u8;
                self.modes.kitty_set(flags, mode);
            }
            ([], b't') => {
                // XTWINOPS queries
                match params.get(0).unwrap_or(0) {
                    14 => {
                        let h = self.rows() as u32 * self.cell_height_px;
                        let w = self.cols() as u32 * self.cell_width_px;
                        self.events.push(TerminalEvent::WriteBack(
                            format!("\x1b[4;{h};{w}t").into_bytes(),
                        ));
                    }
                    16 => {
                        self.events.push(TerminalEvent::WriteBack(
                            format!("\x1b[6;{};{}t", self.cell_height_px, self.cell_width_px)
                                .into_bytes(),
                        ));
                    }
                    18 => {
                        self.events.push(TerminalEvent::WriteBack(
                            format!("\x1b[8;{};{}t", self.rows(), self.cols()).into_bytes(),
                        ));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, payload: &str) {
        let Some((cmd_str, data)) = payload.split_once(';') else {
            return;
        };
        self.record_trace(format!("OSC {cmd_str} ({} bytes)", data.len()));
        match cmd_str {
            "0" | "1" | "2" => {
                self.title = data.to_string();
                self.events.push(TerminalEvent::TitleChanged(self.title.clone()));
            }
            "4" => {
                let parts: Vec<&str> = data.split(';').collect();
                let mut idx = 0;
                while idx + 1 < parts.len() {
                    if let Ok(slot) = parts[idx].parse::<usize>() {
                        if slot < 256 {
                            let spec = parts[idx + 1];
                            if spec == "?" {
                                let rgb = self.color_overrides[slot].unwrap_or_else(|| {
                                    if slot < 16 {
                                        self.ansi16[slot]
                                    } else {
                                        XTERM_256_PALETTE[slot]
                                    }
                                });
                                self.events.push(TerminalEvent::WriteBack(
                                    format!("\x1b]4;{slot};{}\x1b\\", rgb.to_x11_rgb()).into_bytes(),
                                ));
                            } else if let Some(rgb) = Rgb::parse(spec) {
                                self.color_overrides[slot] = Some(rgb);
                                self.dirty = true;
                                self.events.push(TerminalEvent::PaletteChanged);
                            }
                        }
                    }
                    idx += 2;
                }
            }
            "7" => {
                if let Some(cwd) = parse_osc7_cwd(data) {
                    self.cwd = Some(cwd.clone());
                    self.events.push(TerminalEvent::CwdChanged(cwd));
                }
            }
            "8" => {
                if let Some((params, uri)) = data.split_once(';') {
                    self.style.hyperlink_id = self.hyperlinks.insert(params.to_string(), uri.to_string());
                }
            }
            "9" => {
                if !data.starts_with("4;") {
                    self.events.push(TerminalEvent::Notification {
                        title: self.title.clone(),
                        body: data.to_string(),
                    });
                }
            }
            "99" => {
                if let Some((_, body)) = data.split_once(';') {
                    if !body.is_empty() {
                        self.events.push(TerminalEvent::Notification {
                            title: self.title.clone(),
                            body: body.to_string(),
                        });
                    }
                }
            }
            "777" => {
                let mut parts = data.splitn(3, ';');
                if parts.next() == Some("notify") {
                    let title = parts.next().unwrap_or("").to_string();
                    let body = parts.next().unwrap_or("").to_string();
                    self.events.push(TerminalEvent::Notification { title, body });
                }
            }
            "10" => {
                if data == "?" {
                    let rgb = self.effective_fg();
                    self.events.push(TerminalEvent::WriteBack(
                        format!("\x1b]10;{}\x1b\\", rgb.to_x11_rgb()).into_bytes(),
                    ));
                } else if let Some(rgb) = Rgb::parse(data) {
                    self.fg_override = Some(rgb);
                    self.dirty = true;
                    self.events.push(TerminalEvent::PaletteChanged);
                }
            }
            "11" => {
                if data == "?" {
                    let rgb = self.effective_bg();
                    self.events.push(TerminalEvent::WriteBack(
                        format!("\x1b]11;{}\x1b\\", rgb.to_x11_rgb()).into_bytes(),
                    ));
                } else if let Some(rgb) = Rgb::parse(data) {
                    self.bg_override = Some(rgb);
                    self.dirty = true;
                    self.events.push(TerminalEvent::PaletteChanged);
                }
            }
            "12" => {
                if data == "?" {
                    let rgb = self.effective_cursor();
                    self.events.push(TerminalEvent::WriteBack(
                        format!("\x1b]12;{}\x1b\\", rgb.to_x11_rgb()).into_bytes(),
                    ));
                } else if let Some(rgb) = Rgb::parse(data) {
                    self.cursor_override = Some(rgb);
                    self.dirty = true;
                    self.events.push(TerminalEvent::PaletteChanged);
                }
            }
            "52" => {
                if let Some((sel_str, b64)) = data.split_once(';') {
                    let selection = sel_str.chars().next().unwrap_or('c');
                    if b64 == "?" {
                        if self.clipboard_read_allowed {
                            self.events.push(TerminalEvent::ClipboardQuery { selection });
                        }
                    } else if self.clipboard_write_allowed {
                        if let Ok(bytes) = BASE64.decode(b64.trim()) {
                            let text = String::from_utf8_lossy(&bytes).into_owned();
                            self.events.push(TerminalEvent::ClipboardSet { selection, text });
                        }
                    }
                }
            }
            "104" => {
                if data.is_empty() {
                    self.color_overrides = [None; 256];
                } else {
                    for part in data.split(';') {
                        if let Ok(slot) = part.parse::<usize>() {
                            if slot < 256 {
                                self.color_overrides[slot] = None;
                            }
                        }
                    }
                }
                self.dirty = true;
                self.events.push(TerminalEvent::PaletteChanged);
            }
            "110" => {
                self.fg_override = None;
                self.dirty = true;
                self.events.push(TerminalEvent::PaletteChanged);
            }
            "111" => {
                self.bg_override = None;
                self.dirty = true;
                self.events.push(TerminalEvent::PaletteChanged);
            }
            "112" => {
                self.cursor_override = None;
                self.dirty = true;
                self.events.push(TerminalEvent::PaletteChanged);
            }
            "133" => {
                let mut parts = data.split(';');
                let mark_ch = parts.next().unwrap_or("");
                let (kind, exit_code) = match mark_ch {
                    "A" => (PromptMarkKind::PromptStart, None),
                    "B" => (PromptMarkKind::CommandStart, None),
                    "C" => (PromptMarkKind::OutputStart, None),
                    "D" => (
                        PromptMarkKind::CommandEnd,
                        parts.next().and_then(|v| v.parse::<i32>().ok()),
                    ),
                    _ => return,
                };
                let g = self.grid_mut();
                let r = g.cursor_row;
                g.screen[r].prompt_mark = Some(PromptMark { kind, exit_code });
                self.events.push(TerminalEvent::PromptMark { kind, exit_code });
            }
            _ => {}
        }
    }

    fn dcs_dispatch(&mut self, _params: &CsiParams, intermediates: &[u8], final_byte: u8, payload: &[u8]) {
        match (intermediates, final_byte) {
            ([b'+'], b'q') => {
                // XTGETTCAP
                let req = String::from_utf8_lossy(payload);
                for hex_name in req.split(';') {
                    if hex_name.is_empty() {
                        continue;
                    }
                    let mut name_bytes = Vec::new();
                    let mut ok = true;
                    let raw = hex_name.as_bytes();
                    for chunk in raw.chunks(2) {
                        if chunk.len() == 2 {
                            if let Ok(s) = std::str::from_utf8(chunk) {
                                if let Ok(v) = u8::from_str_radix(s, 16) {
                                    name_bytes.push(v);
                                    continue;
                                }
                            }
                        }
                        ok = false;
                        break;
                    }
                    if !ok {
                        continue;
                    }
                    let name = String::from_utf8_lossy(&name_bytes);
                    let value = match name.as_ref() {
                        "TN" => Some("xterm-256color"),
                        "RGB" => Some("8/8/8"),
                        "Tc" => Some(""),
                        "Su" => Some(""),
                        "setrgbf" => Some("\x1b[38;2;%p1%d;%p2%d;%p3%dm"),
                        "setrgbb" => Some("\x1b[48;2;%p1%d;%p2%d;%p3%dm"),
                        _ => None,
                    };
                    if let Some(val) = value {
                        let val_hex: String = val.bytes().map(|b| format!("{b:02X}")).collect();
                        let resp = if val.is_empty() {
                            format!("\x1bP1+r{hex_name}\x1b\\")
                        } else {
                            format!("\x1bP1+r{hex_name}={val_hex}\x1b\\")
                        };
                        self.events.push(TerminalEvent::WriteBack(resp.into_bytes()));
                    } else {
                        self.events.push(TerminalEvent::WriteBack(
                            format!("\x1bP0+r{hex_name}\x1b\\").into_bytes(),
                        ));
                    }
                }
            }
            ([b'$'], b'q') => {
                // DECRQSS
                let req = String::from_utf8_lossy(payload);
                if req == "m" {
                    self.events
                        .push(TerminalEvent::WriteBack(b"\x1bP1$r0m\x1b\\".to_vec()));
                } else {
                    self.events
                        .push(TerminalEvent::WriteBack(b"\x1bP0$r\x1b\\".to_vec()));
                }
            }
            _ => {}
        }
    }

    fn apc_dispatch(&mut self, payload: &str) {
        if let Some(rest) = payload.strip_prefix('G') {
            self.record_trace(format!("APC KittyGfx ({} bytes)", rest.len()));
            let abs_line = self.grid().active_to_abs(self.grid().cursor_row);
            let col = self.grid().cursor_col;
            if let Some(resp) = self.kitty_gfx.handle_apc(rest, abs_line, col) {
                self.events.push(TerminalEvent::WriteBack(resp.into_bytes()));
            }
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{GridPoint, Selection, SelectionKind};
    use crate::input_encode::{encode_key, encode_mouse, encode_paste, KeyCode, KeyEvent, KeyMods, MouseButton, MouseEventKind};

    #[test]
    fn prints_ascii_and_japanese_wide_chars() {
        let mut t = Terminal::new(5, 20, 100);
        t.feed("Hi日本語OK\r\n".as_bytes());
        assert_eq!(t.grid().screen[0].text_trimmed(), "Hi日本語OK");
        assert!(t.grid().screen[0].cells[2].flags.contains(CellFlags::WIDE_CHAR));
        assert!(t.grid().screen[0].cells[3].flags.contains(CellFlags::WIDE_SPACER));
        assert_eq!(t.grid().screen[0].cells[8].ch, 'O');
        assert_eq!(t.grid().screen[0].cells[9].ch, 'K');
        assert_eq!(t.grid().cursor_row, 1);
        assert_eq!(t.grid().cursor_col, 0);
    }

    #[test]
    fn sgr_truecolor_256_and_curly_underline() {
        let mut t = Terminal::new(4, 20, 100);
        t.feed(b"\x1b[1;3;4:3;38;2;12;34;56;48;5;196;58:2::200:10:20mA\x1b[0mB");
        let a = &t.grid().screen[0].cells[0];
        assert!(a.flags.contains(CellFlags::BOLD));
        assert!(a.flags.contains(CellFlags::ITALIC));
        assert_eq!(a.underline, UnderlineStyle::Curly);
        assert_eq!(a.fg, Color::TrueColor(Rgb::new(12, 34, 56)));
        assert_eq!(a.bg, Color::Indexed(196));
        assert_eq!(a.underline_color, Color::TrueColor(Rgb::new(200, 10, 20)));
        let b = &t.grid().screen[0].cells[1];
        assert_eq!(b.underline, UnderlineStyle::None);
        assert_eq!(b.fg, Color::Default);
    }

    #[test]
    fn scroll_region_and_alt_screen_preserve_primary() {
        let mut t = Terminal::new(5, 10, 100);
        t.feed(b"LINE1\r\nLINE2\r\nLINE3");
        t.feed(b"\x1b[?1049h\x1b[HALT");
        assert!(t.modes.alt_screen);
        assert_eq!(t.grid().screen[0].text_trimmed(), "ALT");
        t.feed(b"\x1b[?1049l");
        assert!(!t.modes.alt_screen);
        assert_eq!(t.grid().screen[0].text_trimmed(), "LINE1");
        assert_eq!(t.grid().screen[2].text_trimmed(), "LINE3");
    }

    #[test]
    fn resize_reflows_soft_wrapped_lines() {
        let mut t = Terminal::new(4, 10, 100);
        t.feed(b"abcdefghijklmno");
        assert!(t.grid().screen[0].wrapped);
        assert_eq!(t.grid().screen[0].text_trimmed(), "abcdefghij");
        assert_eq!(t.grid().screen[1].text_trimmed(), "klmno");
        t.resize(4, 20);
        assert_eq!(t.grid().screen[0].text_trimmed(), "abcdefghijklmno");
        assert!(!t.grid().screen[0].wrapped);
    }

    #[test]
    fn osc_7_8_52_133_and_sync_output() {
        let mut t = Terminal::new(5, 30, 100);
        t.feed(b"\x1b]7;file://host/home/takeshi/my%20dir\x07");
        t.feed(b"\x1b]8;;https://example.com\x07Link\x1b]8;;\x07");
        t.feed(b"\x1b]52;c;aGVsbG8=\x07");
        t.feed(b"\x1b]133;A\x07");
        t.feed(b"\x1b[?2026h");
        assert!(t.modes.sync_output);
        t.feed(b"\x1b[?2026l");
        assert!(!t.modes.sync_output);
        assert_eq!(t.cwd.as_deref(), Some("/home/takeshi/my dir"));
        let hid = t.grid().screen[0].cells[0].hyperlink_id;
        assert_eq!(t.hyperlinks.get_uri(hid), Some("https://example.com"));
        let evs = t.drain_events();
        assert!(evs.iter().any(|e| matches!(e, TerminalEvent::ClipboardSet { text, .. } if text == "hello")));
        assert!(evs.iter().any(|e| matches!(e, TerminalEvent::PromptMark { kind: PromptMarkKind::PromptStart, .. })));
    }

    #[test]
    fn kitty_keyboard_and_graphics_query() {
        let mut t = Terminal::new(5, 20, 100);
        t.feed(b"\x1b[>1u");
        assert_eq!(t.modes.kitty_flags(), 1);
        let enc = encode_key(
            KeyEvent { code: KeyCode::Char('c'), mods: KeyMods::CTRL },
            &t.modes,
        );
        assert_eq!(enc, b"\x1b[99;5u");
        t.feed(b"\x1b[<u");
        assert_eq!(t.modes.kitty_flags(), 0);

        // 1x1 RGBA Kitty graphics query
        let px = BASE64.encode([255u8, 0, 0, 255]);
        t.feed(format!("\x1b_Gi=42,a=q,f=32,s=1,v=1;{px}\x1b\\").as_bytes());
        let evs = t.drain_events();
        assert!(evs.iter().any(|e| matches!(e, TerminalEvent::WriteBack(b) if b == b"\x1b_Gi=42;OK\x1b\\")));
    }

    #[test]
    fn search_selection_and_mouse_encoding() {
        let mut t = Terminal::new(4, 30, 100);
        t.feed(b"hello world\r\nringo terminal\r\nHELLO again");
        let hits = t.grid().search("hello", false, false);
        assert_eq!(hits.len(), 2);
        let sel = Selection {
            anchor: GridPoint { abs_line: 1, col: 0 },
            active: GridPoint { abs_line: 1, col: 4 },
            kind: SelectionKind::Normal,
        };
        assert_eq!(t.grid().extract_selection(&sel), "ringo");

        t.feed(b"\x1b[?1000;1006h");
        let m = encode_mouse(MouseButton::Left, MouseEventKind::Press, 3, 2, KeyMods::empty(), &t.modes);
        assert_eq!(m.as_deref(), Some(b"\x1b[<0;4;3M".as_slice()));

        t.feed(b"\x1b[?2004h");
        assert_eq!(encode_paste("ab", &t.modes), b"\x1b[200~ab\x1b[201~");
    }

    #[test]
    fn fish_startup_queries_preserve_fastfetch_output_and_reply_xtversion() {
        let mut t = Terminal::new(32, 110, 1000);
        // Simulate fastfetch TrueColor Ringo logo + system info followed by fish startup queries.
        t.feed(
            b"\x1b[1m  \x1b[38;2;125;207;255m\xe2\x96\x88\xe2\x96\x88\x1b[0m   OS: Ringo 27.05 x86_64\r\n\
              \x1b[m\x1b[?u\x1b[>0q\x1b]11;?\x1b\\\x1b[?1049h\x1bP+q696e646e\x1b\\\x1b[?1049l\x1b[0c\r\
              takeshi@nixos ~> ",
        );
        assert!(!t.modes.alt_screen);
        assert!(t.grid().screen[0].text_trimmed().contains("OS: Ringo 27.05 x86_64"));
        assert!(t.grid().screen[1].text_trimmed().contains("takeshi@nixos ~>"));
        let evs = t.drain_events();
        assert!(evs.iter().any(|e| matches!(
            e,
            TerminalEvent::WriteBack(b) if b.starts_with(b"\x1bP>|ringo-terminal ")
        )));
        assert!(evs.iter().any(|e| matches!(e, TerminalEvent::WriteBack(b) if b == b"\x1b[?62;22c")));
    }
}
