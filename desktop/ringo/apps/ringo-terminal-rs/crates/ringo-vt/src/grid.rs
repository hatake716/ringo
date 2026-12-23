//! Ring-buffer scrollback grid, soft-wrap reflow on resize, selection, search, and prompt marks.

use std::collections::VecDeque;

use regex::RegexBuilder;

use crate::cell::{Cell, CellFlags};
use crate::color::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptMarkKind {
    PromptStart,  // OSC 133;A
    CommandStart, // OSC 133;B
    OutputStart,  // OSC 133;C
    CommandEnd,   // OSC 133;D
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptMark {
    pub kind: PromptMarkKind,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
    pub dirty: bool,
    pub prompt_mark: Option<PromptMark>,
}

impl Row {
    pub fn new(cols: usize, fill: &Cell) -> Self {
        Self {
            cells: vec![fill.clone(); cols],
            wrapped: false,
            dirty: true,
            prompt_mark: None,
        }
    }

    pub fn clear(&mut self, fill: &Cell) {
        for c in &mut self.cells {
            *c = fill.clone();
        }
        self.wrapped = false;
        self.dirty = true;
    }

    pub fn clear_range(&mut self, start: usize, end: usize, fill: &Cell) {
        let len = self.cells.len();
        let s = start.min(len);
        let e = end.min(len);
        for c in &mut self.cells[s..e] {
            *c = fill.clone();
        }
        self.dirty = true;
    }

    pub fn text_trimmed(&self) -> String {
        let mut s = String::with_capacity(self.cells.len());
        for cell in &self.cells {
            cell.write_to_string(&mut s);
        }
        let trimmed = s.trim_end_matches(' ');
        trimmed.to_string()
    }

    pub fn last_non_blank_col(&self) -> Option<usize> {
        self.cells
            .iter()
            .rposition(|c| !c.is_empty() || c.flags.contains(CellFlags::WIDE_SPACER))
    }

    /// Extracts plain text and mapping from byte offset in the string -> column index.
    pub fn text_with_col_map(&self) -> (String, Vec<usize>) {
        let mut s = String::new();
        let mut cols = Vec::new();
        for (col, cell) in self.cells.iter().enumerate() {
            if cell.flags.contains(CellFlags::WIDE_SPACER) {
                continue;
            }
            let start = s.len();
            cell.write_to_string(&mut s);
            for _ in start..s.len() {
                cols.push(col);
            }
        }
        (s, cols)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct GridPoint {
    /// Absolute line index across `scrollback + active_screen` (`0` = oldest line).
    pub abs_line: usize,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionKind {
    #[default]
    Normal,
    Word,
    Line,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: GridPoint,
    pub active: GridPoint,
    pub kind: SelectionKind,
}

impl Selection {
    pub fn ordered(&self) -> (GridPoint, GridPoint) {
        if self.anchor <= self.active {
            (self.anchor, self.active)
        } else {
            (self.active, self.anchor)
        }
    }

    pub fn contains(&self, abs_line: usize, col: usize, cols: usize) -> bool {
        let (start, end) = self.ordered();
        match self.kind {
            SelectionKind::Line => abs_line >= start.abs_line && abs_line <= end.abs_line,
            SelectionKind::Block => {
                if abs_line < start.abs_line || abs_line > end.abs_line {
                    return false;
                }
                let (c0, c1) = if self.anchor.col <= self.active.col {
                    (self.anchor.col, self.active.col)
                } else {
                    (self.active.col, self.anchor.col)
                };
                col >= c0 && col <= c1.min(cols.saturating_sub(1))
            }
            SelectionKind::Normal | SelectionKind::Word => {
                if abs_line < start.abs_line || abs_line > end.abs_line {
                    return false;
                }
                if start.abs_line == end.abs_line {
                    col >= start.col && col <= end.col
                } else if abs_line == start.abs_line {
                    col >= start.col
                } else if abs_line == end.abs_line {
                    col <= end.col
                } else {
                    true
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub abs_line: usize,
    pub start_col: usize,
    /// Inclusive end column.
    pub end_col: usize,
}

#[derive(Clone, Debug)]
pub struct Grid {
    pub rows: usize,
    pub cols: usize,
    pub scrollback_limit: usize,
    pub scrollback: VecDeque<Row>,
    pub screen: Vec<Row>,
    /// Number of lines scrolled back above the live screen (`0` = bottom/live).
    pub scroll_offset: usize,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub pending_wrap: bool,
    pub scroll_top: usize,
    pub scroll_bottom: usize,
}

impl Grid {
    pub fn new(rows: usize, cols: usize, scrollback_limit: usize) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let blank = Cell::blank(Color::Default, Color::Default);
        Self {
            rows,
            cols,
            scrollback_limit,
            scrollback: VecDeque::new(),
            screen: vec![Row::new(cols, &blank); rows],
            scroll_offset: 0,
            cursor_row: 0,
            cursor_col: 0,
            pending_wrap: false,
            scroll_top: 0,
            scroll_bottom: rows - 1,
        }
    }

    pub fn total_lines(&self) -> usize {
        self.scrollback.len() + self.rows
    }

    pub fn max_scroll_offset(&self) -> usize {
        self.scrollback.len()
    }

    pub fn row_abs(&self, abs_line: usize) -> Option<&Row> {
        let sb_len = self.scrollback.len();
        if abs_line < sb_len {
            self.scrollback.get(abs_line)
        } else {
            self.screen.get(abs_line - sb_len)
        }
    }

    pub fn row_abs_mut(&mut self, abs_line: usize) -> Option<&mut Row> {
        let sb_len = self.scrollback.len();
        if abs_line < sb_len {
            self.scrollback.get_mut(abs_line)
        } else {
            self.screen.get_mut(abs_line - sb_len)
        }
    }

    /// Maps viewport row `0..self.rows` (accounting for `scroll_offset`) to absolute line index.
    pub fn viewport_to_abs(&self, vis_row: usize) -> usize {
        self.scrollback.len().saturating_sub(self.scroll_offset) + vis_row
    }

    pub fn active_to_abs(&self, row: usize) -> usize {
        self.scrollback.len() + row
    }

    pub fn scroll_view(&mut self, delta_lines: isize) {
        if delta_lines > 0 {
            self.scroll_offset = (self.scroll_offset + delta_lines as usize).min(self.max_scroll_offset());
        } else {
            self.scroll_offset = self.scroll_offset.saturating_sub((-delta_lines) as usize);
        }
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll_offset = self.max_scroll_offset();
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
    }

    pub fn mark_all_dirty(&mut self) {
        for r in &mut self.screen {
            r.dirty = true;
        }
    }

    pub fn reset_scroll_region(&mut self) {
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
    }

    pub fn push_scrollback(&mut self, row: Row) {
        if self.scrollback_limit == 0 {
            return;
        }
        let was_scrolled = self.scroll_offset > 0;
        self.scrollback.push_back(row);
        while self.scrollback.len() > self.scrollback_limit {
            self.scrollback.pop_front();
        }
        if was_scrolled {
            self.scroll_offset = (self.scroll_offset + 1).min(self.scrollback.len());
        }
    }

    /// Scrolls the current scroll region up by `count` lines.
    pub fn scroll_up(&mut self, count: usize, fill: &Cell, push_to_sb: bool) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        for _ in 0..n {
            let removed = self.screen.remove(top);
            if push_to_sb && top == 0 {
                self.push_scrollback(removed);
            }
            self.screen.insert(bottom, Row::new(self.cols, fill));
        }
        for r in &mut self.screen[top..=bottom] {
            r.dirty = true;
        }
    }

    /// Scrolls the current scroll region down by `count` lines.
    pub fn scroll_down(&mut self, count: usize, fill: &Cell) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        for _ in 0..n {
            self.screen.remove(bottom);
            self.screen.insert(top, Row::new(self.cols, fill));
        }
        for r in &mut self.screen[top..=bottom] {
            r.dirty = true;
        }
    }

    pub fn clear_scrollback(&mut self) {
        self.scrollback.clear();
        self.scroll_offset = 0;
    }

    /// Resizes grid with soft-wrap-aware horizontal reflow for primary screen (when `reflow=true`).
    pub fn resize(&mut self, new_rows: usize, new_cols: usize, reflow: bool) {
        let new_rows = new_rows.max(1);
        let new_cols = new_cols.max(1);
        if new_rows == self.rows && new_cols == self.cols {
            return;
        }
        let blank = Cell::blank(Color::Default, Color::Default);

        if !reflow || new_cols == self.cols {
            // Simple vertical resize + horizontal truncate/pad (alternate screen or same width).
            if new_cols != self.cols {
                for r in &mut self.screen {
                    r.cells.resize(new_cols, blank.clone());
                    if new_cols < self.cols && r.cells.last().is_some_and(|c| c.flags.contains(CellFlags::WIDE_CHAR)) {
                        r.cells[new_cols - 1] = blank.clone();
                    }
                    r.dirty = true;
                }
            }
            if new_rows > self.rows {
                let add = new_rows - self.rows;
                let pull = if reflow { add.min(self.scrollback.len()) } else { 0 };
                for _ in 0..pull {
                    if let Some(sb_row) = self.scrollback.pop_back() {
                        let mut r = sb_row;
                        r.cells.resize(new_cols, blank.clone());
                        r.dirty = true;
                        self.screen.insert(0, r);
                        self.cursor_row += 1;
                    }
                }
                while self.screen.len() < new_rows {
                    self.screen.push(Row::new(new_cols, &blank));
                }
            } else if new_rows < self.rows {
                let drop = self.rows - new_rows;
                // Keep cursor visible by pushing top lines into scrollback first if needed.
                let mut pushed = 0;
                while self.screen.len() > new_rows && self.cursor_row >= new_rows {
                    let removed = self.screen.remove(0);
                    if reflow {
                        self.push_scrollback(removed);
                    }
                    self.cursor_row = self.cursor_row.saturating_sub(1);
                    pushed += 1;
                }
                while self.screen.len() > new_rows && pushed < drop {
                    // Prefer dropping blank trailing rows from the bottom first.
                    let bottom_blank = self
                        .screen
                        .last()
                        .is_some_and(|r| r.last_non_blank_col().is_none());
                    if bottom_blank {
                        self.screen.pop();
                    } else {
                        let removed = self.screen.remove(0);
                        if reflow {
                            self.push_scrollback(removed);
                        }
                        self.cursor_row = self.cursor_row.saturating_sub(1);
                    }
                    pushed += 1;
                }
            }
            self.rows = new_rows;
            self.cols = new_cols;
            self.cursor_row = self.cursor_row.min(new_rows - 1);
            self.cursor_col = self.cursor_col.min(new_cols - 1);
            self.pending_wrap = false;
            self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
            self.reset_scroll_region();
            self.mark_all_dirty();
            return;
        }

        // Full reflow across scrollback + active screen.
        let cursor_abs_line = self.scrollback.len() + self.cursor_row;
        let cursor_abs_col = self.cursor_col;

        let mut all_rows: Vec<Row> = Vec::with_capacity(self.scrollback.len() + self.screen.len());
        all_rows.extend(self.scrollback.drain(..));
        all_rows.extend(self.screen.drain(..));

        // Trim completely empty trailing rows after cursor so we don't inflate scrollback.
        while all_rows.len() > cursor_abs_line + 1 {
            if all_rows.last().is_some_and(|r| r.last_non_blank_col().is_none() && !r.wrapped) {
                all_rows.pop();
            } else {
                break;
            }
        }

        let mut new_all: Vec<Row> = Vec::with_capacity(all_rows.len());
        let mut new_cursor_abs = 0usize;
        let mut new_cursor_col = 0usize;
        let mut cursor_placed = false;

        let mut i = 0;
        while i < all_rows.len() {
            let mut logical_cells: Vec<Cell> = Vec::new();
            let mut logical_prompt: Option<PromptMark> = None;
            let mut cursor_offset_in_logical: Option<usize> = None;

            loop {
                let row = &all_rows[i];
                if logical_prompt.is_none() {
                    logical_prompt = row.prompt_mark;
                }
                let is_last_in_logical = !row.wrapped || i + 1 >= all_rows.len();
                let take_len = if is_last_in_logical {
                    let last = row.last_non_blank_col().map(|c| c + 1).unwrap_or(0);
                    if i == cursor_abs_line {
                        last.max(cursor_abs_col + 1).min(row.cells.len())
                    } else {
                        last
                    }
                } else {
                    row.cells.len()
                };

                if i == cursor_abs_line {
                    cursor_offset_in_logical = Some(logical_cells.len() + cursor_abs_col.min(row.cells.len()));
                }

                for cell in row.cells.iter().take(take_len) {
                    if !cell.flags.contains(CellFlags::WIDE_SPACER) {
                        logical_cells.push(cell.clone());
                    } else if let Some(prev) = logical_cells.last() {
                        if !prev.flags.contains(CellFlags::WIDE_CHAR) {
                            logical_cells.push(cell.clone());
                        }
                    }
                }

                i += 1;
                if is_last_in_logical {
                    break;
                }
            }

            // Re-wrap logical_cells into rows of width `new_cols`.
            let mut cur_row = Row::new(new_cols, &blank);
            cur_row.prompt_mark = logical_prompt;
            let mut col = 0usize;
            let mut first_row_of_logical = true;

            if logical_cells.is_empty() {
                if cursor_offset_in_logical.is_some() {
                    new_cursor_abs = new_all.len();
                    new_cursor_col = 0;
                    cursor_placed = true;
                }
                new_all.push(cur_row);
                continue;
            }

            for (idx, cell) in logical_cells.into_iter().enumerate() {
                let width = if cell.flags.contains(CellFlags::WIDE_CHAR) {
                    2.min(new_cols)
                } else {
                    1
                };
                if col + width > new_cols && col > 0 {
                    cur_row.wrapped = true;
                    new_all.push(cur_row);
                    cur_row = Row::new(new_cols, &blank);
                    first_row_of_logical = false;
                    col = 0;
                }
                if cursor_offset_in_logical == Some(idx) {
                    new_cursor_abs = new_all.len();
                    new_cursor_col = col;
                    cursor_placed = true;
                }
                cur_row.cells[col] = cell;
                col += 1;
                if width == 2 && col < new_cols {
                    let mut spacer = blank.clone();
                    spacer.flags = CellFlags::WIDE_SPACER;
                    spacer.bg = cur_row.cells[col - 1].bg;
                    spacer.fg = cur_row.cells[col - 1].fg;
                    cur_row.cells[col] = spacer;
                    col += 1;
                }
                let _ = first_row_of_logical;
            }

            if !cursor_placed && cursor_offset_in_logical.is_some() {
                new_cursor_abs = new_all.len();
                new_cursor_col = col.min(new_cols - 1);
                cursor_placed = true;
            }
            new_all.push(cur_row);
        }

        while new_all.len() < new_rows {
            new_all.push(Row::new(new_cols, &blank));
        }

        let sb_count = new_all.len().saturating_sub(new_rows);
        // Ensure cursor is inside the bottom viewport when possible.
        let mut screen_start = sb_count;
        if new_cursor_abs < screen_start {
            screen_start = new_cursor_abs;
        }
        let max_screen = (screen_start + new_rows).min(new_all.len());
        let mut sb_slice = new_all;
        let mut screen_vec = sb_slice.split_off(screen_start);
        if screen_vec.len() > max_screen - screen_start {
            screen_vec.truncate(new_rows);
        }
        while screen_vec.len() < new_rows {
            screen_vec.push(Row::new(new_cols, &blank));
        }

        // Enforce scrollback limit.
        let mut sb_deque: VecDeque<Row> = sb_slice.into();
        while sb_deque.len() > self.scrollback_limit {
            sb_deque.pop_front();
        }

        self.scrollback = sb_deque;
        self.screen = screen_vec;
        self.rows = new_rows;
        self.cols = new_cols;
        self.cursor_row = new_cursor_abs.saturating_sub(screen_start).min(new_rows - 1);
        self.cursor_col = new_cursor_col.min(new_cols - 1);
        self.pending_wrap = false;
        self.scroll_offset = 0;
        self.reset_scroll_region();
        self.mark_all_dirty();
    }

    pub fn extract_selection(&self, sel: &Selection) -> String {
        let (start, end) = sel.ordered();
        let mut out = String::new();
        for abs_line in start.abs_line..=end.abs_line {
            let Some(row) = self.row_abs(abs_line) else {
                continue;
            };
            let (c_start, c_end) = match sel.kind {
                SelectionKind::Line => (0, row.cells.len().saturating_sub(1)),
                SelectionKind::Block => {
                    let (a, b) = if sel.anchor.col <= sel.active.col {
                        (sel.anchor.col, sel.active.col)
                    } else {
                        (sel.active.col, sel.anchor.col)
                    };
                    (a, b.min(row.cells.len().saturating_sub(1)))
                }
                SelectionKind::Normal | SelectionKind::Word => {
                    let cs = if abs_line == start.abs_line { start.col } else { 0 };
                    let ce = if abs_line == end.abs_line {
                        end.col.min(row.cells.len().saturating_sub(1))
                    } else {
                        row.cells.len().saturating_sub(1)
                    };
                    (cs, ce)
                }
            };
            let mut line = String::new();
            for c in c_start..=c_end.min(row.cells.len().saturating_sub(1)) {
                row.cells[c].write_to_string(&mut line);
            }
            if sel.kind == SelectionKind::Block || !row.wrapped || abs_line == end.abs_line {
                out.push_str(line.trim_end_matches(' '));
                if abs_line != end.abs_line {
                    out.push('\n');
                }
            } else {
                out.push_str(&line);
            }
        }
        out
    }

    pub fn select_word_at(&self, abs_line: usize, col: usize) -> Option<Selection> {
        let row = self.row_abs(abs_line)?;
        if col >= row.cells.len() {
            return None;
        }
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '.' || ch == '/' || ch as u32 >= 0x3000;
        let center_ch = if row.cells[col].flags.contains(CellFlags::WIDE_SPACER) && col > 0 {
            row.cells[col - 1].ch
        } else {
            row.cells[col].ch
        };
        let target = is_word(center_ch);
        let mut s = col;
        while s > 0 {
            let prev = &row.cells[s - 1];
            let ch = if prev.flags.contains(CellFlags::WIDE_SPACER) && s >= 2 {
                row.cells[s - 2].ch
            } else {
                prev.ch
            };
            if is_word(ch) != target {
                break;
            }
            s -= 1;
        }
        let mut e = col;
        while e + 1 < row.cells.len() {
            let next = &row.cells[e + 1];
            let ch = if next.flags.contains(CellFlags::WIDE_SPACER) {
                e += 1;
                continue;
            } else {
                next.ch
            };
            if is_word(ch) != target {
                break;
            }
            e += 1;
        }
        if e + 1 < row.cells.len() && row.cells[e + 1].flags.contains(CellFlags::WIDE_SPACER) {
            e += 1;
        }
        Some(Selection {
            anchor: GridPoint { abs_line, col: s },
            active: GridPoint { abs_line, col: e },
            kind: SelectionKind::Word,
        })
    }

    pub fn search(&self, query: &str, case_sensitive: bool, use_regex: bool) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let pattern = if use_regex {
            query.to_string()
        } else {
            regex::escape(query)
        };
        let Ok(re) = RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .build()
        else {
            return Vec::new();
        };

        let mut matches = Vec::new();
        let total = self.total_lines();
        for abs_line in 0..total {
            let Some(row) = self.row_abs(abs_line) else {
                continue;
            };
            let (text, col_map) = row.text_with_col_map();
            if text.is_empty() || col_map.is_empty() {
                continue;
            }
            for m in re.find_iter(&text) {
                if m.start() >= col_map.len() || m.end() == 0 {
                    continue;
                }
                let start_col = col_map[m.start()];
                let end_byte = m.end().saturating_sub(1).min(col_map.len() - 1);
                let mut end_col = col_map[end_byte];
                if end_col + 1 < row.cells.len()
                    && row.cells[end_col + 1].flags.contains(CellFlags::WIDE_SPACER)
                {
                    end_col += 1;
                }
                matches.push(SearchMatch {
                    abs_line,
                    start_col,
                    end_col,
                });
                if matches.len() >= 10_000 {
                    return matches;
                }
            }
        }
        matches
    }

    /// Finds the previous/next prompt mark line relative to the current viewport top.
    pub fn find_prompt_line(&self, direction: i32) -> Option<usize> {
        let total = self.total_lines();
        let cur_top = self.viewport_to_abs(0);
        if direction < 0 {
            for abs in (0..cur_top).rev() {
                if let Some(row) = self.row_abs(abs) {
                    if row.prompt_mark.is_some_and(|m| m.kind == PromptMarkKind::PromptStart) {
                        return Some(abs);
                    }
                }
            }
        } else {
            for abs in (cur_top + 1)..total {
                if let Some(row) = self.row_abs(abs) {
                    if row.prompt_mark.is_some_and(|m| m.kind == PromptMarkKind::PromptStart) {
                        return Some(abs);
                    }
                }
            }
        }
        None
    }

    /// Finds a URL spanning `col` on `abs_line` (returns `(start_col, end_col, url)`).
    pub fn url_at(&self, abs_line: usize, col: usize) -> Option<(usize, usize, String)> {
        let row = self.row_abs(abs_line)?;
        let (text, col_map) = row.text_with_col_map();
        if text.is_empty() || col_map.is_empty() {
            return None;
        }
        let re = RegexBuilder::new(r#"https?://[^\s<>"'`()\[\]{}]+"#).build().ok()?;
        for m in re.find_iter(&text) {
            if m.start() >= col_map.len() || m.end() == 0 {
                continue;
            }
            let sc = col_map[m.start()];
            let ec = col_map[m.end().saturating_sub(1).min(col_map.len() - 1)];
            if col >= sc && col <= ec {
                let raw = m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']);
                return Some((sc, sc + raw.chars().count().saturating_sub(1), raw.to_string()));
            }
        }
        None
    }
}
