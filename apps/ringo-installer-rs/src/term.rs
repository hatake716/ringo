//! Terminal raw-mode input, terminal size query, and interactive TUI widgets.
//! Pure `std` + minimal Linux x86_64 termios FFI (zero external crate dependencies).

use std::io::{self, Read, Write};
use std::os::raw::{c_int, c_ulong, c_ushort};

use crate::banner::{prism_rule, render_banner, supports_truecolor};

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
    Enter,
    Esc,
    Backspace,
    Char(char),
    CtrlC,
    Eof,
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
            // Check for CSI escape sequence (arrow keys) with short VTIME timeout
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
                let third = if matches!(next, Some(b'[') | Some(b'O')) {
                    read_byte()
                } else {
                    None
                };
                unsafe {
                    tcsetattr(STDIN_FILENO, TCSANOW, &orig);
                }
                match (next, third) {
                    (Some(b'['), Some(b'A')) | (Some(b'O'), Some(b'A')) => return Key::Up,
                    (Some(b'['), Some(b'B')) | (Some(b'O'), Some(b'B')) => return Key::Down,
                    (None, _) => return Key::Esc,
                    _ => return Key::Esc,
                }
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
        loop {
            self.clear_and_banner(step, subtitle);
            self.print_section_header(title, desc);
            let mut out = io::stdout().lock();
            let _ = writeln!(out);
            for (i, (label, detail)) in items.iter().enumerate() {
                let num = i + 1;
                if i == idx {
                    let hi_bg = if self.truecolor {
                        "\x1b[48;2;16;62;118m\x1b[1;97m"
                    } else {
                        "\x1b[7;1m"
                    };
                    let _ = writeln!(out, "  {hi_bg} ❯ [{num:2}] {label} \x1b[0m");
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
                    let _ = writeln!(out, "     [{num:2}] {label}");
                    if !detail.is_empty() {
                        let _ = writeln!(out, "         {muted}{detail}\x1b[0m");
                    }
                }
            }
            let dim = if self.truecolor {
                "\x1b[38;2;120;130;148m"
            } else {
                "\x1b[90m"
            };
            let _ = writeln!(out, "\n  {dim}{nav_hint}\x1b[0m");
            let _ = out.flush();

            match read_key_raw() {
                Key::Up | Key::Char('k') => {
                    idx = if idx == 0 { items.len() - 1 } else { idx - 1 };
                }
                Key::Down | Key::Char('j') => {
                    idx = (idx + 1) % items.len();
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
