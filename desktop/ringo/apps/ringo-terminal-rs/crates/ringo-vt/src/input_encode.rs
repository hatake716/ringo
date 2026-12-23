//! Key, mouse, focus, and bracketed-paste input encoding (legacy xterm, modifyOtherKeys, Kitty).

use bitflags::bitflags;

use crate::modes::{DecModes, MouseEncoding, MouseMode};

bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct KeyMods: u8 {
        const SHIFT = 1 << 0;
        const ALT   = 1 << 1;
        const CTRL  = 1 << 2;
        const SUPER = 1 << 3;
    }
}

impl KeyMods {
    pub fn xterm_param(self) -> u8 {
        1 + (if self.contains(Self::SHIFT) { 1 } else { 0 })
            + (if self.contains(Self::ALT) { 2 } else { 0 })
            + (if self.contains(Self::CTRL) { 4 } else { 0 })
            + (if self.contains(Self::SUPER) { 8 } else { 0 })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub mods: KeyMods,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEventKind {
    Press,
    Release,
    Motion,
}

pub fn encode_key(event: KeyEvent, modes: &DecModes) -> Vec<u8> {
    let kitty_flags = modes.kitty_flags();
    let mods = event.mods;
    let mod_param = mods.xterm_param();
    let has_mods = mod_param > 1;

    // Kitty keyboard protocol disambiguate mode (flag 1)
    if (kitty_flags & 1) != 0 {
        match event.code {
            KeyCode::Escape if has_mods => {
                return format!("\x1b[27;{mod_param}u").into_bytes();
            }
            KeyCode::Enter if has_mods => {
                return format!("\x1b[13;{mod_param}u").into_bytes();
            }
            KeyCode::Tab if has_mods => {
                return format!("\x1b[9;{mod_param}u").into_bytes();
            }
            KeyCode::Backspace if has_mods => {
                return format!("\x1b[127;{mod_param}u").into_bytes();
            }
            KeyCode::Char(c) if (mods.contains(KeyMods::CTRL) || mods.contains(KeyMods::ALT) || mods.contains(KeyMods::SUPER)) => {
                return format!("\x1b[{};{mod_param}u", c.to_ascii_lowercase() as u32).into_bytes();
            }
            _ => {}
        }
    }

    match event.code {
        KeyCode::Enter => {
            if mods.contains(KeyMods::ALT) {
                b"\x1b\r".to_vec()
            } else if modes.modify_other_keys >= 2 && mods.contains(KeyMods::SHIFT) {
                format!("\x1b[27;{mod_param};13~").into_bytes()
            } else if modes.linefeed_newline {
                b"\r\n".to_vec()
            } else {
                b"\r".to_vec()
            }
        }
        KeyCode::Tab => {
            if mods.contains(KeyMods::SHIFT) {
                b"\x1b[Z".to_vec()
            } else if mods.contains(KeyMods::ALT) {
                b"\x1b\t".to_vec()
            } else {
                b"\t".to_vec()
            }
        }
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Backspace => {
            let base = if mods.contains(KeyMods::CTRL) { b"\x08".as_slice() } else { b"\x7f".as_slice() };
            if mods.contains(KeyMods::ALT) {
                let mut v = vec![0x1b];
                v.extend_from_slice(base);
                v
            } else {
                base.to_vec()
            }
        }
        KeyCode::Escape => {
            if mods.contains(KeyMods::ALT) {
                b"\x1b\x1b".to_vec()
            } else {
                b"\x1b".to_vec()
            }
        }
        KeyCode::Up => encode_arrow('A', mods, modes.cursor_keys_app),
        KeyCode::Down => encode_arrow('B', mods, modes.cursor_keys_app),
        KeyCode::Right => encode_arrow('C', mods, modes.cursor_keys_app),
        KeyCode::Left => encode_arrow('D', mods, modes.cursor_keys_app),
        KeyCode::Home => {
            if has_mods {
                format!("\x1b[1;{mod_param}H").into_bytes()
            } else if modes.cursor_keys_app {
                b"\x1bOH".to_vec()
            } else {
                b"\x1b[H".to_vec()
            }
        }
        KeyCode::End => {
            if has_mods {
                format!("\x1b[1;{mod_param}F").into_bytes()
            } else if modes.cursor_keys_app {
                b"\x1bOF".to_vec()
            } else {
                b"\x1b[F".to_vec()
            }
        }
        KeyCode::Insert => encode_tilde(2, mods),
        KeyCode::Delete => encode_tilde(3, mods),
        KeyCode::PageUp => encode_tilde(5, mods),
        KeyCode::PageDown => encode_tilde(6, mods),
        KeyCode::F(n) => match n {
            1 => encode_ss3('P', mods),
            2 => encode_ss3('Q', mods),
            3 => encode_ss3('R', mods),
            4 => encode_ss3('S', mods),
            5 => encode_tilde(15, mods),
            6 => encode_tilde(17, mods),
            7 => encode_tilde(18, mods),
            8 => encode_tilde(19, mods),
            9 => encode_tilde(20, mods),
            10 => encode_tilde(21, mods),
            11 => encode_tilde(23, mods),
            12 => encode_tilde(24, mods),
            _ => Vec::new(),
        },
        KeyCode::Char(c) => {
            let mut out = Vec::new();
            if mods.contains(KeyMods::ALT) {
                out.push(0x1b);
            }
            if mods.contains(KeyMods::CTRL) {
                let lc = c.to_ascii_lowercase();
                let ctrl = match lc {
                    ' ' | '@' | '2' => Some(0x00),
                    'a'..='z' => Some((lc as u8) - b'a' + 1),
                    '[' | '3' => Some(0x1b),
                    '\\' | '4' => Some(0x1c),
                    ']' | '5' => Some(0x1d),
                    '^' | '6' | '?' => Some(0x1e),
                    '_' | '7' | '/' => Some(0x1f),
                    '8' => Some(0x7f),
                    _ => None,
                };
                if let Some(b) = ctrl {
                    out.push(b);
                    return out;
                }
            }
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            out
        }
    }
}

fn encode_arrow(ch: char, mods: KeyMods, app: bool) -> Vec<u8> {
    let mod_param = mods.xterm_param();
    if mod_param > 1 {
        format!("\x1b[1;{mod_param}{ch}").into_bytes()
    } else if app {
        format!("\x1bO{ch}").into_bytes()
    } else {
        format!("\x1b[{ch}").into_bytes()
    }
}

fn encode_ss3(ch: char, mods: KeyMods) -> Vec<u8> {
    let mod_param = mods.xterm_param();
    if mod_param > 1 {
        format!("\x1b[1;{mod_param}{ch}").into_bytes()
    } else {
        format!("\x1bO{ch}").into_bytes()
    }
}

fn encode_tilde(num: u8, mods: KeyMods) -> Vec<u8> {
    let mod_param = mods.xterm_param();
    if mod_param > 1 {
        format!("\x1b[{num};{mod_param}~").into_bytes()
    } else {
        format!("\x1b[{num}~").into_bytes()
    }
}

pub fn encode_focus(focused: bool, modes: &DecModes) -> Vec<u8> {
    if !modes.focus_events {
        return Vec::new();
    }
    if focused {
        b"\x1b[I".to_vec()
    } else {
        b"\x1b[O".to_vec()
    }
}

pub fn encode_paste(text: &str, modes: &DecModes) -> Vec<u8> {
    if modes.bracketed_paste {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        // Strip embedded end-of-paste sequences to prevent injection.
        let sanitized = text.replace("\x1b[201~", "");
        out.extend_from_slice(sanitized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace('\n', "\r").into_bytes()
    }
}

pub fn encode_mouse(
    button: MouseButton,
    kind: MouseEventKind,
    col_0: usize,
    row_0: usize,
    mods: KeyMods,
    modes: &DecModes,
) -> Option<Vec<u8>> {
    match modes.mouse_mode {
        MouseMode::None => return None,
        MouseMode::X10 if kind != MouseEventKind::Press => return None,
        MouseMode::Normal if kind == MouseEventKind::Motion => return None,
        MouseMode::Button if kind == MouseEventKind::Motion && button == MouseButton::None => {
            return None;
        }
        _ => {}
    }

    let mut cb: u8 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
        MouseButton::WheelLeft => 66,
        MouseButton::WheelRight => 67,
    };
    if kind == MouseEventKind::Motion {
        cb |= 32;
    }
    if mods.contains(KeyMods::SHIFT) {
        cb |= 4;
    }
    if mods.contains(KeyMods::ALT) {
        cb |= 8;
    }
    if mods.contains(KeyMods::CTRL) {
        cb |= 16;
    }

    let cx = col_0 + 1;
    let cy = row_0 + 1;

    match modes.mouse_encoding {
        MouseEncoding::Sgr => {
            let suffix = if kind == MouseEventKind::Release { 'm' } else { 'M' };
            Some(format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes())
        }
        MouseEncoding::X10 | MouseEncoding::Utf8 => {
            if kind == MouseEventKind::Release {
                cb = (cb & !0x03) | 3;
            }
            let x = (cx.min(223) + 32) as u8;
            let y = (cy.min(223) + 32) as u8;
            Some(vec![0x1b, b'[', b'M', cb + 32, x, y])
        }
        MouseEncoding::Urxvt => {
            if kind == MouseEventKind::Release {
                cb = (cb & !0x03) | 3;
            }
            Some(format!("\x1b[{};{cx};{cy}M", cb + 32).into_bytes())
        }
    }
}
