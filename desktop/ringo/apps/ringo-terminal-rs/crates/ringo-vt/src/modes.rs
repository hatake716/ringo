//! DEC/ANSI modes, cursor style, mouse tracking, and Kitty Keyboard Protocol stack.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseMode {
    #[default]
    None,
    X10,
    Normal,
    Button,
    Any,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseEncoding {
    #[default]
    X10,
    Utf8,
    Sgr,
    Urxvt,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorStyle {
    pub shape: CursorShape,
    pub blink: bool,
}

impl Default for CursorStyle {
    fn default() -> Self {
        Self {
            shape: CursorShape::Block,
            blink: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecModes {
    pub cursor_keys_app: bool,     // DECCKM (1)
    pub keypad_app: bool,          // DECKPAM / DECKPNM
    pub auto_wrap: bool,           // DECAWM (7)
    pub cursor_visible: bool,      // DECTCEM (25)
    pub origin_mode: bool,         // DECOM (6)
    pub reverse_video: bool,       // DECSCNM (5)
    pub insert_mode: bool,         // IRM (4)
    pub linefeed_newline: bool,    // LNM (20)
    pub bracketed_paste: bool,     // 2004
    pub focus_events: bool,        // 1004
    pub sync_output: bool,         // 2026
    pub grapheme_cluster: bool,    // 2027
    pub mouse_mode: MouseMode,     // 9, 1000, 1002, 1003
    pub mouse_encoding: MouseEncoding, // 1005, 1006, 1015
    pub alt_screen: bool,          // 47, 1047, 1049
    pub modify_other_keys: u8,     // CSI > 4 ; Pm m (0, 1, 2)
    pub cursor_style: CursorStyle, // DECSCUSR
    pub kitty_flags_primary: Vec<u8>,
    pub kitty_flags_alt: Vec<u8>,
}

impl Default for DecModes {
    fn default() -> Self {
        Self {
            cursor_keys_app: false,
            keypad_app: false,
            auto_wrap: true,
            cursor_visible: true,
            origin_mode: false,
            reverse_video: false,
            insert_mode: false,
            linefeed_newline: false,
            bracketed_paste: false,
            focus_events: false,
            sync_output: false,
            grapheme_cluster: false,
            mouse_mode: MouseMode::None,
            mouse_encoding: MouseEncoding::X10,
            alt_screen: false,
            modify_other_keys: 0,
            cursor_style: CursorStyle::default(),
            kitty_flags_primary: Vec::new(),
            kitty_flags_alt: Vec::new(),
        }
    }
}

impl DecModes {
    pub fn kitty_flags(&self) -> u8 {
        let stack = if self.alt_screen {
            &self.kitty_flags_alt
        } else {
            &self.kitty_flags_primary
        };
        stack.last().copied().unwrap_or(0)
    }

    pub fn kitty_push(&mut self, flags: u8) {
        let stack = if self.alt_screen {
            &mut self.kitty_flags_alt
        } else {
            &mut self.kitty_flags_primary
        };
        if stack.len() >= 16 {
            stack.remove(0);
        }
        stack.push(flags & 0x1f);
    }

    pub fn kitty_pop(&mut self, count: usize) {
        let stack = if self.alt_screen {
            &mut self.kitty_flags_alt
        } else {
            &mut self.kitty_flags_primary
        };
        let n = count.max(1).min(stack.len());
        stack.truncate(stack.len() - n);
    }

    pub fn kitty_set(&mut self, flags: u8, mode: u8) {
        let flags = flags & 0x1f;
        let stack = if self.alt_screen {
            &mut self.kitty_flags_alt
        } else {
            &mut self.kitty_flags_primary
        };
        if stack.is_empty() {
            stack.push(0);
        }
        let top = stack.last_mut().unwrap();
        match mode {
            1 => *top = flags,
            2 => *top |= flags,
            3 => *top &= !flags,
            _ => {}
        }
    }

    /// Returns DECRPM status: 1=set, 2=reset, 0=not recognized.
    pub fn decrqm(&self, mode: u16) -> u8 {
        let known = match mode {
            1 => self.cursor_keys_app,
            5 => self.reverse_video,
            6 => self.origin_mode,
            7 => self.auto_wrap,
            9 => self.mouse_mode == MouseMode::X10,
            25 => self.cursor_visible,
            47 | 1047 | 1049 => self.alt_screen,
            1000 => self.mouse_mode == MouseMode::Normal,
            1002 => self.mouse_mode == MouseMode::Button,
            1003 => self.mouse_mode == MouseMode::Any,
            1004 => self.focus_events,
            1005 => self.mouse_encoding == MouseEncoding::Utf8,
            1006 => self.mouse_encoding == MouseEncoding::Sgr,
            1015 => self.mouse_encoding == MouseEncoding::Urxvt,
            2004 => self.bracketed_paste,
            2026 => self.sync_output,
            2027 => self.grapheme_cluster,
            _ => return 0,
        };
        if known { 1 } else { 2 }
    }

    pub fn summary_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.alt_screen { out.push("alt-screen (1049)".into()); }
        if self.cursor_keys_app { out.push("DECCKM (1)".into()); }
        if self.auto_wrap { out.push("DECAWM (7)".into()); }
        if !self.cursor_visible { out.push("cursor-hidden (25)".into()); }
        if self.bracketed_paste { out.push("bracketed-paste (2004)".into()); }
        if self.focus_events { out.push("focus-events (1004)".into()); }
        if self.sync_output { out.push("sync-output (2026)".into()); }
        if self.mouse_mode != MouseMode::None {
            out.push(format!("mouse: {:?}/{:?}", self.mouse_mode, self.mouse_encoding));
        }
        if self.kitty_flags() != 0 {
            out.push(format!("kitty-kbd: 0b{:05b}", self.kitty_flags()));
        }
        if self.modify_other_keys != 0 {
            out.push(format!("modifyOtherKeys: {}", self.modify_other_keys));
        }
        out
    }
}
