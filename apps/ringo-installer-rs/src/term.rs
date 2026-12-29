//! Terminal raw-mode input, terminal size query, and interactive TUI widgets.
//! Pure `std` + minimal Linux x86_64 termios FFI (zero external crate dependencies).

use std::io::{self, Read, Write};
use std::os::raw::{c_int, c_ulong, c_ushort};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::banner::{
    display_width, prism_rule, render_banner, render_compact_banner, supports_truecolor,
    truncate_display,
};

const STDIN_FILENO: c_int = 0;
const STDOUT_FILENO: c_int = 1;
const TCSANOW: c_int = 0;
const ISIG: u32 = 0x0001;
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;
const VTIME: usize = 5;
const VMIN: usize = 6;
const TIOCGWINSZ: c_ulong = 0x5413;

#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    c_iflag: u32,
    c_oflag: u32,
    c_cflag: u32,
    c_lflag: u32,
    c_line: u8,
    c_cc: [u8; 32],
    c_ispeed: u32,
    c_ospeed: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Winsize {
    ws_row: c_ushort,
    ws_col: c_ushort,
    ws_xpixel: c_ushort,
    ws_ypixel: c_ushort,
}

extern "C" {
    fn tcgetattr(fd: c_int, termios_p: *mut Termios) -> c_int;
    fn tcsetattr(fd: c_int, optional_actions: c_int, termios_p: *const Termios) -> c_int;
    fn isatty(fd: c_int) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

pub fn stdin_is_tty() -> bool {
    unsafe { isatty(STDIN_FILENO) != 0 }
}

pub fn stdout_is_tty() -> bool {
    unsafe { isatty(STDOUT_FILENO) != 0 }
}

pub fn terminal_width() -> usize {
    let mut ws = Winsize::default();
    let ok = unsafe { ioctl(STDOUT_FILENO, TIOCGWINSZ, &mut ws) == 0 };
    if ok && ws.ws_col >= 40 {
        ws.ws_col as usize
    } else if let Ok(cols) = std::env::var("COLUMNS") {
        cols.parse::<usize>().unwrap_or(88).max(40)
    } else {
        88
    }
}

pub fn terminal_height() -> usize {
    let mut ws = Winsize::default();
    let ok = unsafe { ioctl(STDOUT_FILENO, TIOCGWINSZ, &mut ws) == 0 };
    if ok && ws.ws_row >= 10 {
        ws.ws_row as usize
    } else if let Ok(rows) = std::env::var("LINES") {
        rows.parse::<usize>().unwrap_or(32).max(10)
    } else {
        32
    }
}

fn wrapped_rows(cols_used: usize, term_cols: usize) -> usize {
    let cols = term_cols.max(1);
    cols_used.max(1).div_ceil(cols)
}

pub(crate) fn section_header_rows(title: &str, desc: &str, term_cols: usize) -> usize {
    let title_rows = wrapped_rows(4 + display_width(title), term_cols);
    let desc_rows: usize = desc
        .lines()
        .map(|l| wrapped_rows(4 + display_width(l), term_cols))
        .sum();
    title_rows + desc_rows + 1 // +1 for prism_rule
}

fn item_row_height(label: &str, detail: &str, num_width: usize, term_cols: usize) -> usize {
    // Selected item has leading "   ❯ [" + num + "] " + label + " " => 9 + num_width + label_width
    let label_rows = wrapped_rows(9 + num_width + display_width(label), term_cols);
    let detail_rows = if detail.is_empty() {
        0
    } else {
        wrapped_rows(9 + display_width(detail), term_cols)
    };
    label_rows + detail_rows
}

/// Computes the slice bounds `(start, end)` of items visible in a scrollable viewport.
/// Preserves sticky scrolling (`scroll_top`), always includes `selected`, and pulls `start`
/// up near the end of the list so the bottom page stays filled.
pub(crate) fn compute_scroll_window(
    item_heights: &[usize],
    selected: usize,
    scroll_top: usize,
    max_rows: usize,
) -> (usize, usize) {
    let len = item_heights.len();
    if len == 0 {
        return (0, 0);
    }
    let budget = max_rows.max(1);
    let total: usize = item_heights.iter().sum();
    if total <= budget {
        return (0, len);
    }

    let sel = selected.min(len - 1);
    let mut start = scroll_top.min(sel);
    while start < sel && item_heights[start..=sel].iter().sum::<usize>() > budget {
        start += 1;
    }

    let mut end = start;
    let mut used = 0usize;
    while end < len {
        let h = item_heights[end];
        if end > start && used + h > budget {
            break;
        }
        used += h;
        end += 1;
        if used >= budget {
            break;
        }
    }

    while start > 0 && used + item_heights[start - 1] <= budget {
        start -= 1;
        used += item_heights[start];
    }

    (start, end)
}

struct RawModeGuard {
    orig: Termios,
    active: bool,
}

impl RawModeGuard {
    fn enter() -> Option<Self> {
        if !stdin_is_tty() {
            return None;
        }
        let mut orig = Termios {
            c_iflag: 0,
            c_oflag: 0,
            c_cflag: 0,
            c_lflag: 0,
            c_line: 0,
            c_cc: [0; 32],
            c_ispeed: 0,
            c_ospeed: 0,
        };
        if unsafe { tcgetattr(STDIN_FILENO, &mut orig) } != 0 {
            return None;
        }
        let mut raw = orig;
        raw.c_lflag &= !(ISIG | ICANON | ECHO);
        raw.c_cc[VMIN] = 1;
        raw.c_cc[VTIME] = 0;
        if unsafe { tcsetattr(STDIN_FILENO, TCSANOW, &raw) } != 0 {
            return None;
        }
        Some(Self { orig, active: true })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                tcsetattr(STDIN_FILENO, TCSANOW, &self.orig);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Esc,
    Backspace,
    Char(char),
    CtrlC,
    Eof,
    Unknown,
}

pub(crate) fn parse_csi_key(params: &str, final_byte: u8) -> Key {
    let code = params.split(';').next().unwrap_or("");
    match final_byte {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'H' => Key::Home,
        b'F' => Key::End,
        b'~' => match code {
            "1" | "7" => Key::Home,
            "4" | "8" => Key::End,
            "5" => Key::PageUp,
            "6" => Key::PageDown,
            _ => Key::Unknown,
        },
        _ => Key::Unknown,
    }
}

fn read_byte() -> Option<u8> {
    let mut buf = [0u8; 1];
    match io::stdin().read(&mut buf) {
        Ok(1) => Some(buf[0]),
        _ => None,
    }
}

fn read_key_raw() -> Key {
    let b = match read_byte() {
        Some(b) => b,
        None => return Key::Eof,
    };
    match b {
        0x03 => Key::CtrlC,
        0x04 => Key::Eof,
        b'\r' | b'\n' => Key::Enter,
        0x7f | 0x08 => Key::Backspace,
        0x1b => {
            // Check for CSI / SS3 escape sequences with short VTIME timeout.
            // Unrecognized sequences map to Key::Unknown rather than Key::Esc so
            // keys like Left/Right/PageUp never accidentally exit the menu.
            let mut orig = Termios {
                c_iflag: 0,
                c_oflag: 0,
                c_cflag: 0,
                c_lflag: 0,
                c_line: 0,
                c_cc: [0; 32],
                c_ispeed: 0,
                c_ospeed: 0,
            };
            if unsafe { tcgetattr(STDIN_FILENO, &mut orig) } == 0 {
                let mut tmp = orig;
                tmp.c_cc[VMIN] = 0;
                tmp.c_cc[VTIME] = 1; // 100ms
                unsafe {
                    tcsetattr(STDIN_FILENO, TCSANOW, &tmp);
                }
                let next = read_byte();
                let key = match next {
                    None => Key::Esc,
                    Some(b'[') => {
                        let mut params = String::new();
                        let mut resolved = Key::Unknown;
                        for _ in 0..16 {
                            let Some(nb) = read_byte() else {
                                break;
                            };
                            if (0x40..=0x7E).contains(&nb) {
                                resolved = parse_csi_key(&params, nb);
                                break;
                            }
                            if (nb.is_ascii_digit() || nb == b';') && params.len() < 8 {
                                params.push(nb as char);
                            } else if !(0x20..=0x3F).contains(&nb) {
                                break;
                            }
                        }
                        resolved
                    }
                    Some(b'O') => match read_byte() {
                        Some(b'A') => Key::Up,
                        Some(b'B') => Key::Down,
                        Some(b'H') => Key::Home,
                        Some(b'F') => Key::End,
                        _ => Key::Unknown,
                    },
                    Some(_) => Key::Unknown,
                };
                unsafe {
                    tcsetattr(STDIN_FILENO, TCSANOW, &orig);
                }
                return key;
            }
            Key::Esc
        }
        byte if byte < 0x80 => Key::Char(byte as char),
        first => {
            // Decode UTF-8 multi-byte character
            let expected = if first & 0xE0 == 0xC0 {
                2
            } else if first & 0xF0 == 0xE0 {
                3
            } else if first & 0xF8 == 0xF0 {
                4
            } else {
                1
            };
            let mut bytes = vec![first];
            for _ in 1..expected {
                if let Some(nb) = read_byte() {
                    bytes.push(nb);
                }
            }
            match std::str::from_utf8(&bytes).ok().and_then(|s| s.chars().next()) {
                Some(ch) => Key::Char(ch),
                None => Key::Char('\u{FFFD}'),
            }
        }
    }
}

pub enum PromptOutcome<T> {
    Selected(T),
    Back,
    Abort,
}

pub struct Screen {
    pub truecolor: bool,
}

impl Screen {
    pub fn new() -> Self {
        Self {
            truecolor: supports_truecolor(),
        }
    }

    pub fn clear_and_banner(&self, step: Option<(usize, usize)>, subtitle: &str) {
        let w = terminal_width();
        let banner = render_banner(w, step, subtitle, self.truecolor);
        let mut out = io::stdout().lock();
        let _ = write!(out, "\x1b[2J\x1b[H{banner}\n");
        let _ = out.flush();
    }

    pub fn print_section_header(&self, title: &str, desc: &str) {
        let w = terminal_width().clamp(56, 92);
        let accent = if self.truecolor {
            "\x1b[1;38;2;96;175;255m"
        } else {
            "\x1b[1;36m"
        };
        let muted = if self.truecolor {
            "\x1b[38;2;170;178;190m"
        } else {
            "\x1b[37m"
        };
        let rst = "\x1b[0m";
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "  {accent}▸ {title}{rst}");
        for line in desc.lines() {
            let _ = writeln!(out, "    {muted}{line}{rst}");
        }
        let _ = writeln!(out, "  {}", prism_rule(w.saturating_sub(4), self.truecolor));
        let _ = out.flush();
    }

    pub fn print_error(&self, msg: &str) {
        let red = if self.truecolor {
            "\x1b[1;38;2;255;107;107m"
        } else {
            "\x1b[1;31m"
        };
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "\n  {red}✗ {msg}\x1b[0m");
        let _ = out.flush();
    }

    #[allow(dead_code)]
    pub fn print_info(&self, msg: &str) {
        let teal = if self.truecolor {
            "\x1b[38;2;41;255;227m"
        } else {
            "\x1b[32m"
        };
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "  {teal}ℹ {msg}\x1b[0m");
        let _ = out.flush();
    }

    /// Interactive vertical menu supporting ↑/↓, j/k, Enter, quick 1..9 keys, and Esc/b to go back.
    pub fn select_menu(
        &self,
        step: Option<(usize, usize)>,
        subtitle: &str,
        title: &str,
        desc: &str,
        items: &[(String, String)],
        default_idx: usize,
        allow_back: bool,
        nav_hint: &str,
    ) -> PromptOutcome<usize> {
        if items.is_empty() {
            return PromptOutcome::Back;
        }
        let mut idx = default_idx.min(items.len() - 1);

        if !stdin_is_tty() {
            // Non-interactive line-based fallback (great for piped/automated testing)
            self.clear_and_banner(step, subtitle);
            self.print_section_header(title, desc);
            for (i, (label, detail)) in items.iter().enumerate() {
                println!("    [{}] {}", i + 1, label);
                if !detail.is_empty() {
                    println!("        {}", detail);
                }
            }
            print!("\n  > [{}]: ", idx + 1);
            let _ = io::stdout().flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).is_err() {
                return PromptOutcome::Abort;
            }
            let t = line.trim();
            if t.is_empty() {
                return PromptOutcome::Selected(idx);
            }
            if allow_back && (t.eq_ignore_ascii_case("b") || t.eq_ignore_ascii_case("back")) {
                return PromptOutcome::Back;
            }
            if let Ok(n) = t.parse::<usize>() {
                if n >= 1 && n <= items.len() {
                    return PromptOutcome::Selected(n - 1);
                }
            }
            return PromptOutcome::Selected(idx);
        }

        let _guard = RawModeGuard::enter();
        let mut scroll_top: usize = 0;
        loop {
            let term_cols = terminal_width();
            let term_rows = terminal_height();
            let banner = if term_rows >= 26 {
                render_banner(term_cols, step, subtitle, self.truecolor)
            } else {
                render_compact_banner(term_cols, step, subtitle, self.truecolor)
            };

            let num_width = if items.len() >= 100 { 3 } else { 2 };
            let banner_rows = banner.lines().count() + 1; // +1 for trailing \n before header
            let header_rows = section_header_rows(title, desc, term_cols);
            let footer_rows = 1 + wrapped_rows(2 + display_width(nav_hint), term_cols);
            let overhead_rows = banner_rows + header_rows + 1 + footer_rows + 1;
            let raw_avail = term_rows.saturating_sub(overhead_rows).max(2);

            let item_heights: Vec<usize> = items
                .iter()
                .map(|(label, detail)| item_row_height(label, detail, num_width, term_cols))
                .collect();
            let total_item_rows: usize = item_heights.iter().sum();
            let scrollable = total_item_rows > raw_avail;
            let reserve_indicators = if !scrollable {
                0
            } else if raw_avail > 3 {
                2
            } else {
                1
            };
            let viewport_rows = raw_avail.saturating_sub(reserve_indicators).max(1);
            let (win_start, win_end) = if scrollable {
                compute_scroll_window(&item_heights, idx, scroll_top, viewport_rows)
            } else {
                (0, items.len())
            };
            scroll_top = win_start;

            {
                let mut out = io::stdout().lock();
                let _ = write!(out, "\x1b[2J\x1b[H{banner}\n");
                let _ = out.flush();
            }
            self.print_section_header(title, desc);

            let mut out = io::stdout().lock();
            let _ = writeln!(out);
            let dim = if self.truecolor {
                "\x1b[38;2;120;130;148m"
            } else {
                "\x1b[90m"
            };
            let scroll_fg = if self.truecolor {
                "\x1b[38;2;96;175;255m"
            } else {
                "\x1b[36m"
            };

            if scrollable && reserve_indicators >= 2 {
                if win_start > 0 {
                    let _ = writeln!(
                        out,
                        "  {scroll_fg}▲ +{win_start}  (↑ / PgUp)\x1b[0m"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "  {dim}[1–{win_end} / {}]\x1b[0m",
                        items.len()
                    );
                }
            }

            for (i, (label, detail)) in items.iter().enumerate().take(win_end).skip(win_start) {
                let num = i + 1;
                if i == idx {
                    let hi_bg = if self.truecolor {
                        "\x1b[48;2;16;62;118m\x1b[1;97m"
                    } else {
                        "\x1b[7;1m"
                    };
                    let _ = writeln!(out, "  {hi_bg} ❯ [{num:num_width$}] {label} \x1b[0m");
                    if !detail.is_empty() {
                        let sub_fg = if self.truecolor {
                            "\x1b[38;2;140;210;255m"
                        } else {
                            "\x1b[36m"
                        };
                        let _ = writeln!(out, "         {sub_fg}{detail}\x1b[0m");
                    }
                } else {
                    let muted = if self.truecolor {
                        "\x1b[38;2;140;148;162m"
                    } else {
                        "\x1b[37m"
                    };
                    let _ = writeln!(out, "     [{num:num_width$}] {label}");
                    if !detail.is_empty() {
                        let _ = writeln!(out, "         {muted}{detail}\x1b[0m");
                    }
                }
            }

            if scrollable {
                let remaining = items.len().saturating_sub(win_end);
                let s1 = win_start + 1;
                if remaining > 0 {
                    let _ = writeln!(
                        out,
                        "  {scroll_fg}▼ +{remaining}  [{s1}–{win_end} / {}]  (↓ / PgDn)\x1b[0m",
                        items.len()
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "  {dim}[{s1}–{win_end} / {}]  (↑ / PgUp)\x1b[0m",
                        items.len()
                    );
                }
            }

            let _ = writeln!(out, "\n  {dim}{nav_hint}\x1b[0m");
            let _ = out.flush();

            let page_step = win_end.saturating_sub(win_start).saturating_sub(1).max(1);
            match read_key_raw() {
                Key::Up | Key::Char('k') => {
                    idx = if idx == 0 { items.len() - 1 } else { idx - 1 };
                }
                Key::Down | Key::Char('j') => {
                    idx = (idx + 1) % items.len();
                }
                Key::PageUp => {
                    idx = idx.saturating_sub(page_step);
                }
                Key::PageDown => {
                    idx = (idx + page_step).min(items.len() - 1);
                }
                Key::Home => {
                    idx = 0;
                }
                Key::End => {
                    idx = items.len() - 1;
                }
                Key::Enter => return PromptOutcome::Selected(idx),
                Key::Esc | Key::Char('b') if allow_back => return PromptOutcome::Back,
                Key::CtrlC | Key::Eof => return PromptOutcome::Abort,
                Key::Char(c) if c.is_ascii_digit() => {
                    let n = c.to_digit(10).unwrap_or(0) as usize;
                    if n >= 1 && n <= items.len() && items.len() <= 9 {
                        return PromptOutcome::Selected(n - 1);
                    } else if n >= 1 && n <= items.len() {
                        idx = n - 1;
                    }
                }
                _ => {}
            }
        }
    }

    /// Interactive single-line text input with pre-filled default, Backspace, and Esc-to-back.
    pub fn read_text(
        &self,
        step: Option<(usize, usize)>,
        subtitle: &str,
        title: &str,
        desc: &str,
        prompt_label: &str,
        initial: &str,
        error_msg: Option<&str>,
        allow_back: bool,
        hint: &str,
    ) -> PromptOutcome<String> {
        self.clear_and_banner(step, subtitle);
        self.print_section_header(title, desc);
        if let Some(err) = error_msg {
            self.print_error(err);
        }
        let dim = if self.truecolor {
            "\x1b[38;2;120;130;148m"
        } else {
            "\x1b[90m"
        };
        println!("\n  {dim}{hint}\x1b[0m\n");

        if !stdin_is_tty() {
            print!("  {prompt_label} [{initial}]: ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).is_err() {
                return PromptOutcome::Abort;
            }
            let t = line.trim().to_string();
            if t.is_empty() && !initial.is_empty() {
                return PromptOutcome::Selected(initial.to_string());
            }
            return PromptOutcome::Selected(t);
        }

        let mut buf: Vec<char> = initial.chars().collect();
        let _guard = RawModeGuard::enter();
        let accent = if self.truecolor {
            "\x1b[1;38;2;41;255;227m"
        } else {
            "\x1b[1;32m"
        };
        loop {
            let text: String = buf.iter().collect();
            let mut out = io::stdout().lock();
            let _ = write!(out, "\r\x1b[2K  {accent}{prompt_label}:\x1b[0m {text}");
            let _ = out.flush();
            match read_key_raw() {
                Key::Enter => {
                    println!();
                    return PromptOutcome::Selected(text.trim().to_string());
                }
                Key::Backspace => {
                    buf.pop();
                }
                Key::Esc if allow_back => {
                    println!();
                    return PromptOutcome::Back;
                }
                Key::CtrlC | Key::Eof => {
                    println!();
                    return PromptOutcome::Abort;
                }
                Key::Char(c) if !c.is_control() => {
                    buf.push(c);
                }
                _ => {}
            }
        }
    }

    /// Masked password input (`•` characters) with safe raw-mode echo suppression.
    pub fn read_password(
        &self,
        step: Option<(usize, usize)>,
        subtitle: &str,
        title: &str,
        desc: &str,
        prompt_label: &str,
        error_msg: Option<&str>,
        allow_back: bool,
        hint: &str,
    ) -> PromptOutcome<String> {
        self.clear_and_banner(step, subtitle);
        self.print_section_header(title, desc);
        if let Some(err) = error_msg {
            self.print_error(err);
        }
        let dim = if self.truecolor {
            "\x1b[38;2;120;130;148m"
        } else {
            "\x1b[90m"
        };
        println!("\n  {dim}{hint}\x1b[0m\n");

        if !stdin_is_tty() {
            print!("  {prompt_label}: ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).is_err() {
                return PromptOutcome::Abort;
            }
            return PromptOutcome::Selected(line.trim_end_matches(&['\r', '\n'][..]).to_string());
        }

        let mut buf: Vec<char> = Vec::new();
        let _guard = RawModeGuard::enter();
        let accent = if self.truecolor {
            "\x1b[1;38;2;41;255;227m"
        } else {
            "\x1b[1;32m"
        };
        loop {
            let masked = "•".repeat(buf.len());
            let mut out = io::stdout().lock();
            let _ = write!(out, "\r\x1b[2K  {accent}{prompt_label}:\x1b[0m {masked}");
            let _ = out.flush();
            match read_key_raw() {
                Key::Enter => {
                    println!();
                    let secret: String = buf.into_iter().collect();
                    return PromptOutcome::Selected(secret);
                }
                Key::Backspace => {
                    buf.pop();
                }
                Key::Esc if allow_back => {
                    println!();
                    return PromptOutcome::Back;
                }
                Key::CtrlC | Key::Eof => {
                    println!();
                    return PromptOutcome::Abort;
                }
                Key::Char(c) if !c.is_control() => {
                    buf.push(c);
                }
                _ => {}
            }
        }
    }

    pub fn wait_for_enter(&self, message: &str) {
        let mut out = io::stdout().lock();
        let _ = write!(out, "\n  {message}");
        let _ = out.flush();
        if stdin_is_tty() {
            let _guard = RawModeGuard::enter();
            loop {
                match read_key_raw() {
                    Key::Enter | Key::CtrlC | Key::Eof => break,
                    _ => {}
                }
            }
            println!();
        } else {
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line);
        }
    }
}

pub type LiveProbeFn = Box<dyn Fn() -> Option<(u8, String, String)> + Send + Sync>;

pub(crate) fn format_elapsed(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

pub(crate) fn render_progress_bar_str(pct: u8, bar_cols: usize, truecolor: bool) -> String {
    let width = bar_cols.max(4);
    let clamped = pct.min(100) as usize;
    let filled = (width * clamped + 50) / 100;
    let mut out = String::new();
    out.push('[');
    if truecolor {
        const STOPS: [(u8, u8, u8); 5] = [
            (41, 255, 227),
            (25, 209, 255),
            (10, 132, 255),
            (91, 118, 255),
            (137, 102, 255),
        ];
        for i in 0..width {
            if i < filled {
                let stop = (i * STOPS.len()) / width;
                let (r, g, b) = STOPS[stop.min(STOPS.len() - 1)];
                out.push_str(&format!("\x1b[38;2;{r};{g};{b}m█"));
            } else {
                out.push_str("\x1b[38;2;58;72;96m░");
            }
        }
        out.push_str("\x1b[0m");
    } else {
        out.push_str("\x1b[1;36m");
        for _ in 0..filled {
            out.push('█');
        }
        out.push_str("\x1b[90m");
        for _ in filled..width {
            out.push('░');
        }
        out.push_str("\x1b[0m");
    }
    out.push(']');
    out
}

struct InstallProgressState {
    ja: bool,
    truecolor: bool,
    interactive: bool,
    finished: bool,
    pct: u8,
    step: (usize, usize),
    activity: String,
    detail: String,
    started_at: Instant,
    scroll_bottom: usize,
    term_rows: usize,
}

impl InstallProgressState {
    fn draw_bottom_bar(&self) {
        if !self.interactive || self.finished {
            return;
        }
        let term_cols = terminal_width();
        let term_rows = self.term_rows;
        let sb = self.scroll_bottom;
        if term_rows < sb + 4 {
            return;
        }
        let r1 = sb + 1;
        let r2 = sb + 2;
        let r3 = sb + 3;
        let r4 = sb + 4;

        let step_label = if self.step.1 > 0 {
            if self.ja {
                format!("(ステップ {}/{})", self.step.0, self.step.1)
            } else {
                format!("(Step {}/{})", self.step.0, self.step.1)
            }
        } else {
            String::new()
        };
        let bar_cols = term_cols.saturating_sub(34).clamp(16, 48);
        let bar = render_progress_bar_str(self.pct, bar_cols, self.truecolor);

        let act_prefix = if self.ja { "動作中: " } else { "Running: " };
        let max_act = term_cols.saturating_sub(3 + display_width(act_prefix));
        let act_text = truncate_display(&self.activity, max_act);

        let elapsed = format_elapsed(self.started_at.elapsed().as_secs());
        let elapsed_left = if self.ja {
            format!("経過時間: {elapsed}")
        } else {
            format!("Elapsed: {elapsed}")
        };
        let row4_full = if self.detail.is_empty() {
            elapsed_left
        } else {
            format!("{elapsed_left}  |  {}", self.detail)
        };
        let row4_shown = truncate_display(&row4_full, term_cols.saturating_sub(3));

        let pct_fg = if self.truecolor {
            "\x1b[1;38;2;41;255;227m"
        } else {
            "\x1b[1;36m"
        };
        let act_fg = if self.truecolor {
            "\x1b[1;38;2;96;175;255m"
        } else {
            "\x1b[1;34m"
        };
        let muted = if self.truecolor {
            "\x1b[38;2;153;158;169m"
        } else {
            "\x1b[37m"
        };
        let white_bold = "\x1b[1;97m";
        let rst = "\x1b[0m";

        let rule_w = term_cols.clamp(40, 92).saturating_sub(4);
        let rule = prism_rule(rule_w, self.truecolor);

        let mut out = io::stdout().lock();
        let _ = write!(
            out,
            "\x1b7\
             \x1b[{r1};1H\x1b[2K  {rule}\
             \x1b[{r2};1H\x1b[2K  {bar}  {pct_fg}{:>3}%{rst}  {muted}{step_label}{rst}\
             \x1b[{r3};1H\x1b[2K  {act_fg}{act_prefix}{rst}{white_bold}{act_text}{rst}\
             \x1b[{r4};1H\x1b[2K  {muted}{row4_shown}{rst}\
             \x1b8",
            self.pct.min(100)
        );
        let _ = out.flush();
    }
}

/// Manages a DECSTBM-pinned 4-row progress bar + current operation footer during installation.
pub struct InstallProgress {
    state: Arc<Mutex<InstallProgressState>>,
    probe: Arc<Mutex<Option<LiveProbeFn>>>,
    stop_flag: Arc<AtomicBool>,
    heartbeat: Mutex<Option<JoinHandle<()>>>,
}

impl InstallProgress {
    pub fn start(ja: bool, truecolor: bool, header_rows: usize) -> Self {
        let interactive = stdin_is_tty() && stdout_is_tty();
        let term_rows = terminal_height();
        let scroll_bottom = term_rows.saturating_sub(4).max(6);
        let init_activity = if ja {
            "インストール処理を準備しています..."
        } else {
            "Preparing installation..."
        }
        .to_string();

        let state = Arc::new(Mutex::new(InstallProgressState {
            ja,
            truecolor,
            interactive,
            finished: false,
            pct: 0,
            step: (0, 7),
            activity: init_activity,
            detail: String::new(),
            started_at: Instant::now(),
            scroll_bottom,
            term_rows,
        }));
        let probe: Arc<Mutex<Option<LiveProbeFn>>> = Arc::new(Mutex::new(None));
        let stop_flag = Arc::new(AtomicBool::new(false));

        if interactive {
            let st = state.lock().expect("install progress state poisoned");
            let start_row = (header_rows + 1).min(st.scroll_bottom);
            {
                let mut out = io::stdout().lock();
                let _ = write!(out, "\x1b[1;{}r\x1b[{start_row};1H", st.scroll_bottom);
                let _ = out.flush();
            }
            st.draw_bottom_bar();
        }

        let heartbeat = if interactive {
            let st_ref = Arc::clone(&state);
            let probe_ref = Arc::clone(&probe);
            let stop_ref = Arc::clone(&stop_flag);
            Some(thread::spawn(move || {
                while !stop_ref.load(Ordering::SeqCst) {
                    for _ in 0..5 {
                        if stop_ref.load(Ordering::SeqCst) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(200));
                    }
                    let probed = {
                        let guard = probe_ref.lock().ok();
                        guard.and_then(|g| g.as_ref().and_then(|f| f()))
                    };
                    if let Ok(mut st) = st_ref.lock() {
                        if st.finished {
                            return;
                        }
                        if let Some((pct, act, det)) = probed {
                            if pct > st.pct {
                                st.pct = pct.min(100);
                            }
                            if !act.is_empty() {
                                st.activity = act;
                            }
                            st.detail = det;
                        }
                        st.draw_bottom_bar();
                    }
                }
            }))
        } else {
            None
        };

        Self {
            state,
            probe,
            stop_flag,
            heartbeat: Mutex::new(heartbeat),
        }
    }

    pub fn set_stage(&self, pct: u8, cur: usize, total: usize, activity: &str, detail: &str) {
        if let Ok(mut st) = self.state.lock() {
            st.pct = pct.min(100).max(st.pct);
            st.step = (cur, total);
            st.activity = activity.to_string();
            st.detail = detail.to_string();
            {
                let mut out = io::stdout().lock();
                if st.truecolor {
                    let _ = writeln!(out, "\n  \x1b[1;36m[{cur}/{total}] ({}%)\x1b[0m {activity}", st.pct);
                } else {
                    let _ = writeln!(out, "\n  [{cur}/{total}] ({}%) {activity}", st.pct);
                }
                let _ = out.flush();
            }
            st.draw_bottom_bar();
        }
    }

    pub fn update_status(&self, pct: u8, activity: &str, detail: &str) {
        if let Ok(mut st) = self.state.lock() {
            if pct > st.pct {
                st.pct = pct.min(100);
            }
            if !activity.is_empty() {
                st.activity = activity.to_string();
            }
            st.detail = detail.to_string();
            st.draw_bottom_bar();
        }
    }

    pub fn log_line(&self, line: &str) {
        if let Ok(st) = self.state.lock() {
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
            st.draw_bottom_bar();
        }
    }

    pub fn set_live_probe(&self, new_probe: Option<LiveProbeFn>) {
        if let Ok(mut p) = self.probe.lock() {
            *p = new_probe;
        }
    }

    pub fn finish(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut h) = self.heartbeat.lock() {
            if let Some(handle) = h.take() {
                let _ = handle.join();
            }
        }
        if let Ok(mut st) = self.state.lock() {
            if st.finished {
                return;
            }
            st.finished = true;
            if st.interactive {
                let mut out = io::stdout().lock();
                let _ = write!(out, "\x1b[r\x1b[{};1H\n", st.term_rows);
                let _ = out.flush();
            }
        }
    }
}

impl Drop for InstallProgress {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_scroll_window_keeps_top_item_visible_initially() {
        let heights = vec![1; 30];
        assert_eq!(compute_scroll_window(&heights, 0, 0, 10), (0, 10));
        assert_eq!(compute_scroll_window(&heights, 5, 0, 10), (0, 10));
        // Sticky downward scroll by one row past bottom
        assert_eq!(compute_scroll_window(&heights, 10, 0, 10), (1, 11));
        // Sticky upward scroll when moving above scroll_top
        assert_eq!(compute_scroll_window(&heights, 4, 8, 10), (4, 14));
        // Wrap from top to last item keeps full bottom page
        assert_eq!(compute_scroll_window(&heights, 29, 0, 10), (20, 30));
        // Fits-all never slices
        assert_eq!(compute_scroll_window(&heights[..6], 3, 2, 10), (0, 6));
    }

    #[test]
    fn compute_scroll_window_handles_mixed_row_heights() {
        let heights = vec![2, 1, 2, 1, 2, 1];
        // Selected item 3 from scroll_top 0 sums to 2+1+2+1 = 6 > 4, so scroll_top advances past item 0 (2) and item 1 (1) -> item 2 (2) + item 3 (1) = 3 <= 4
        let (s, e) = compute_scroll_window(&heights, 3, 0, 4);
        assert!(s <= 3 && 3 < e);
        assert!(heights[s..e].iter().sum::<usize>() <= 4);
    }

    #[test]
    fn parse_csi_key_maps_nav_and_ignores_unknown() {
        assert_eq!(parse_csi_key("", b'A'), Key::Up);
        assert_eq!(parse_csi_key("", b'B'), Key::Down);
        assert_eq!(parse_csi_key("", b'H'), Key::Home);
        assert_eq!(parse_csi_key("", b'F'), Key::End);
        assert_eq!(parse_csi_key("5", b'~'), Key::PageUp);
        assert_eq!(parse_csi_key("6", b'~'), Key::PageDown);
        assert_eq!(parse_csi_key("1", b'~'), Key::Home);
        assert_eq!(parse_csi_key("4", b'~'), Key::End);
        assert_eq!(parse_csi_key("1;5", b'C'), Key::Unknown);
        assert_eq!(parse_csi_key("", b'D'), Key::Unknown);
    }

    #[test]
    fn format_elapsed_and_progress_bar_render_correctly() {
        assert_eq!(format_elapsed(0), "00:00");
        assert_eq!(format_elapsed(65), "01:05");
        assert_eq!(format_elapsed(3661), "61:01");

        let bar0 = render_progress_bar_str(0, 10, false);
        assert!(bar0.contains("░░░░░░░░░░"));
        assert!(!bar0.contains('█'));

        let bar50 = render_progress_bar_str(50, 10, false);
        assert_eq!(bar50.matches('█').count(), 5);
        assert_eq!(bar50.matches('░').count(), 5);

        let bar100 = render_progress_bar_str(100, 10, true);
        assert_eq!(bar100.matches('█').count(), 10);
        assert_eq!(bar100.matches('░').count(), 0);
    }
}
