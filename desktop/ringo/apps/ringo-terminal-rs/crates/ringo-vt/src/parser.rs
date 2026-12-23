//! Streaming VT500 / Paul Williams state machine parser with UTF-8 decoding and CSI subparams.

const MAX_PARAMS: usize = 32;
const MAX_SUBPARAMS: usize = 8;
const MAX_INTERMEDIATES: usize = 4;
const MAX_STRING_LEN: usize = 64 * 1024 * 1024; // Allow large Kitty Graphics payloads

#[derive(Clone, Debug, Default)]
pub struct CsiParams {
    items: Vec<[u16; MAX_SUBPARAMS]>,
    lens: Vec<u8>,
}

impl CsiParams {
    pub fn clear(&mut self) {
        self.items.clear();
        self.lens.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u16]> {
        self.items
            .iter()
            .zip(self.lens.iter())
            .map(|(arr, &l)| &arr[..l as usize])
    }

    pub fn get(&self, idx: usize) -> Option<u16> {
        self.items.get(idx).map(|arr| arr[0])
    }

    pub fn get_or(&self, idx: usize, default: u16) -> u16 {
        match self.items.get(idx) {
            Some(arr) if arr[0] > 0 => arr[0],
            _ => default,
        }
    }

    pub fn get_sub(&self, idx: usize, sub: usize) -> Option<u16> {
        let l = *self.lens.get(idx)? as usize;
        if sub < l {
            Some(self.items[idx][sub])
        } else {
            None
        }
    }

    pub fn sub_len(&self, idx: usize) -> usize {
        self.lens.get(idx).copied().unwrap_or(0) as usize
    }

    fn push_digit(&mut self, b: u8, new_param: bool, new_sub: bool) {
        if self.items.is_empty() || new_param {
            if self.items.len() >= MAX_PARAMS {
                return;
            }
            self.items.push([0; MAX_SUBPARAMS]);
            self.lens.push(1);
        } else if new_sub {
            let l = self.lens.last_mut().unwrap();
            if (*l as usize) < MAX_SUBPARAMS {
                *l += 1;
            } else {
                return;
            }
        }
        if let Some(d) = b.checked_sub(b'0').filter(|&d| d <= 9) {
            let arr = self.items.last_mut().unwrap();
            let si = (*self.lens.last().unwrap() as usize).saturating_sub(1);
            arr[si] = arr[si].saturating_mul(10).saturating_add(d as u16);
        }
    }

    fn push_sep(&mut self, is_sub: bool) {
        if self.items.is_empty() {
            if self.items.len() >= MAX_PARAMS {
                return;
            }
            self.items.push([0; MAX_SUBPARAMS]);
            self.lens.push(1);
        }
        if is_sub {
            let l = self.lens.last_mut().unwrap();
            if (*l as usize) < MAX_SUBPARAMS {
                *l += 1;
            }
        } else if self.items.len() < MAX_PARAMS {
            self.items.push([0; MAX_SUBPARAMS]);
            self.lens.push(1);
        }
    }
}

pub trait Perform {
    fn print(&mut self, ch: char);
    fn execute(&mut self, byte: u8);
    fn esc_dispatch(&mut self, intermediates: &[u8], final_byte: u8);
    fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], final_byte: u8);
    fn osc_dispatch(&mut self, payload: &str);
    fn dcs_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], final_byte: u8, payload: &[u8]);
    fn apc_dispatch(&mut self, payload: &str);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsPassthrough,
    DcsIgnore,
    OscString,
    OscEsc,
    ApcString,
    ApcEsc,
    SosPmIgnore,
    SosPmEsc,
}

#[derive(Default)]
struct Utf8Decoder {
    buf: [u8; 4],
    len: u8,
    expected: u8,
}

impl Utf8Decoder {
    fn reset(&mut self) {
        self.len = 0;
        self.expected = 0;
    }

    fn feed(&mut self, byte: u8) -> Option<char> {
        if self.expected == 0 {
            if byte < 0x80 {
                return Some(byte as char);
            } else if byte & 0xe0 == 0xc0 {
                self.buf[0] = byte;
                self.len = 1;
                self.expected = 2;
            } else if byte & 0xf0 == 0xe0 {
                self.buf[0] = byte;
                self.len = 1;
                self.expected = 3;
            } else if byte & 0xf8 == 0xf0 {
                self.buf[0] = byte;
                self.len = 1;
                self.expected = 4;
            } else {
                return Some('\u{FFFD}');
            }
            None
        } else if byte & 0xc0 == 0x80 {
            self.buf[self.len as usize] = byte;
            self.len += 1;
            if self.len == self.expected {
                let s = std::str::from_utf8(&self.buf[..self.len as usize]);
                let ch = s.ok().and_then(|t| t.chars().next()).unwrap_or('\u{FFFD}');
                self.reset();
                Some(ch)
            } else {
                None
            }
        } else {
            self.reset();
            Some('\u{FFFD}')
        }
    }
}

pub struct Parser {
    state: State,
    utf8: Utf8Decoder,
    params: CsiParams,
    intermediates: Vec<u8>,
    dcs_final: u8,
    string_buf: Vec<u8>,
    dcs_esc_pending: bool,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            utf8: Utf8Decoder::default(),
            params: CsiParams::default(),
            intermediates: Vec::with_capacity(MAX_INTERMEDIATES),
            dcs_final: 0,
            string_buf: Vec::new(),
            dcs_esc_pending: false,
        }
    }

    pub fn advance<P: Perform>(&mut self, performer: &mut P, bytes: &[u8]) {
        for &b in bytes {
            self.advance_byte(performer, b);
        }
    }

    fn reset_params(&mut self) {
        self.params.clear();
        self.intermediates.clear();
    }

    fn advance_byte<P: Perform>(&mut self, performer: &mut P, b: u8) {
        match self.state {
            State::Ground => {
                if self.utf8.expected > 0 {
                    if let Some(ch) = self.utf8.feed(b) {
                        performer.print(ch);
                        // If the byte was not a continuation byte, process it normally.
                        if b & 0xc0 != 0x80 && b != 0x1b {
                            self.advance_byte(performer, b);
                        } else if b == 0x1b {
                            self.state = State::Escape;
                            self.reset_params();
                        }
                    }
                    return;
                }
                match b {
                    0x1b => {
                        self.state = State::Escape;
                        self.reset_params();
                    }
                    0x00..=0x1a | 0x1c..=0x1f => performer.execute(b),
                    0x20..=0x7e => performer.print(b as char),
                    0x7f => {}
                    0x80..=0xff => {
                        if let Some(ch) = self.utf8.feed(b) {
                            performer.print(ch);
                        }
                    }
                }
            }
            State::Escape => match b {
                0x1b => self.reset_params(),
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => performer.execute(b),
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                    self.state = State::EscapeIntermediate;
                }
                b'[' => {
                    self.reset_params();
                    self.state = State::CsiEntry;
                }
                b']' => {
                    self.string_buf.clear();
                    self.state = State::OscString;
                }
                b'P' => {
                    self.reset_params();
                    self.string_buf.clear();
                    self.dcs_esc_pending = false;
                    self.state = State::DcsEntry;
                }
                b'_' => {
                    self.string_buf.clear();
                    self.state = State::ApcString;
                }
                b'X' | b'^' => {
                    self.state = State::SosPmIgnore;
                }
                b'\\' => {
                    self.state = State::Ground;
                }
                0x30..=0x7e => {
                    performer.esc_dispatch(&self.intermediates, b);
                    self.state = State::Ground;
                }
                _ => self.state = State::Ground,
            },
            State::EscapeIntermediate => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => performer.execute(b),
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                }
                0x30..=0x7e => {
                    performer.esc_dispatch(&self.intermediates, b);
                    self.state = State::Ground;
                }
                _ => self.state = State::Ground,
            },
            State::CsiEntry => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => performer.execute(b),
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                    self.state = State::CsiIntermediate;
                }
                b'0'..=b'9' => {
                    self.params.push_digit(b, false, false);
                    self.state = State::CsiParam;
                }
                b';' => {
                    self.params.push_sep(false);
                    self.state = State::CsiParam;
                }
                b':' => {
                    self.params.push_sep(true);
                    self.state = State::CsiParam;
                }
                0x3c..=0x3f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                    self.state = State::CsiParam;
                }
                0x40..=0x7e => {
                    performer.csi_dispatch(&self.params, &self.intermediates, b);
                    self.state = State::Ground;
                }
                _ => self.state = State::CsiIgnore,
            },
            State::CsiParam => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => performer.execute(b),
                b'0'..=b'9' => self.params.push_digit(b, false, false),
                b';' => self.params.push_sep(false),
                b':' => self.params.push_sep(true),
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                    self.state = State::CsiIntermediate;
                }
                0x3c..=0x3f => self.state = State::CsiIgnore,
                0x40..=0x7e => {
                    performer.csi_dispatch(&self.params, &self.intermediates, b);
                    self.state = State::Ground;
                }
                _ => self.state = State::CsiIgnore,
            },
            State::CsiIntermediate => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => performer.execute(b),
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                }
                0x30..=0x3f => self.state = State::CsiIgnore,
                0x40..=0x7e => {
                    performer.csi_dispatch(&self.params, &self.intermediates, b);
                    self.state = State::Ground;
                }
                _ => self.state = State::CsiIgnore,
            },
            State::CsiIgnore => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                0x40..=0x7e => self.state = State::Ground,
                _ => {}
            },
            State::DcsEntry => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                    self.state = State::DcsIntermediate;
                }
                b'0'..=b'9' => {
                    self.params.push_digit(b, false, false);
                    self.state = State::DcsParam;
                }
                b';' => {
                    self.params.push_sep(false);
                    self.state = State::DcsParam;
                }
                0x3c..=0x3f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                    self.state = State::DcsParam;
                }
                0x40..=0x7e => {
                    self.dcs_final = b;
                    self.state = State::DcsPassthrough;
                }
                _ => self.state = State::DcsIgnore,
            },
            State::DcsParam => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                b'0'..=b'9' => self.params.push_digit(b, false, false),
                b';' => self.params.push_sep(false),
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                    self.state = State::DcsIntermediate;
                }
                0x40..=0x7e => {
                    self.dcs_final = b;
                    self.state = State::DcsPassthrough;
                }
                _ => self.state = State::DcsIgnore,
            },
            State::DcsIntermediate => match b {
                0x1b => {
                    self.state = State::Escape;
                    self.reset_params();
                }
                0x20..=0x2f => {
                    if self.intermediates.len() < MAX_INTERMEDIATES {
                        self.intermediates.push(b);
                    }
                }
                0x40..=0x7e => {
                    self.dcs_final = b;
                    self.state = State::DcsPassthrough;
                }
                _ => self.state = State::DcsIgnore,
            },
            State::DcsPassthrough => {
                if self.dcs_esc_pending {
                    self.dcs_esc_pending = false;
                    if b == b'\\' {
                        performer.dcs_dispatch(
                            &self.params,
                            &self.intermediates,
                            self.dcs_final,
                            &self.string_buf,
                        );
                        self.string_buf.clear();
                        self.state = State::Ground;
                    } else {
                        self.state = State::Escape;
                        self.reset_params();
                        self.advance_byte(performer, b);
                    }
                } else if b == 0x1b {
                    self.dcs_esc_pending = true;
                } else if b == 0x9c {
                    performer.dcs_dispatch(
                        &self.params,
                        &self.intermediates,
                        self.dcs_final,
                        &self.string_buf,
                    );
                    self.string_buf.clear();
                    self.state = State::Ground;
                } else if self.string_buf.len() < MAX_STRING_LEN {
                    self.string_buf.push(b);
                }
            }
            State::DcsIgnore => {
                if b == 0x1b {
                    self.state = State::SosPmEsc;
                } else if b == 0x9c {
                    self.state = State::Ground;
                }
            }
            State::OscString => match b {
                0x07 | 0x9c => {
                    if let Ok(s) = std::str::from_utf8(&self.string_buf) {
                        performer.osc_dispatch(s);
                    } else {
                        let s = String::from_utf8_lossy(&self.string_buf);
                        performer.osc_dispatch(&s);
                    }
                    self.string_buf.clear();
                    self.state = State::Ground;
                }
                0x1b => self.state = State::OscEsc,
                _ => {
                    if self.string_buf.len() < MAX_STRING_LEN {
                        self.string_buf.push(b);
                    }
                }
            },
            State::OscEsc => {
                if b == b'\\' {
                    let s = String::from_utf8_lossy(&self.string_buf);
                    performer.osc_dispatch(&s);
                    self.string_buf.clear();
                    self.state = State::Ground;
                } else {
                    self.string_buf.clear();
                    self.state = State::Escape;
                    self.reset_params();
                    self.advance_byte(performer, b);
                }
            }
            State::ApcString => match b {
                0x07 | 0x9c => {
                    let s = String::from_utf8_lossy(&self.string_buf);
                    performer.apc_dispatch(&s);
                    self.string_buf.clear();
                    self.state = State::Ground;
                }
                0x1b => self.state = State::ApcEsc,
                _ => {
                    if self.string_buf.len() < MAX_STRING_LEN {
                        self.string_buf.push(b);
                    }
                }
            },
            State::ApcEsc => {
                if b == b'\\' {
                    let s = String::from_utf8_lossy(&self.string_buf);
                    performer.apc_dispatch(&s);
                    self.string_buf.clear();
                    self.state = State::Ground;
                } else {
                    self.string_buf.clear();
                    self.state = State::Escape;
                    self.reset_params();
                    self.advance_byte(performer, b);
                }
            }
            State::SosPmIgnore => match b {
                0x1b => self.state = State::SosPmEsc,
                0x07 | 0x9c => self.state = State::Ground,
                _ => {}
            },
            State::SosPmEsc => {
                if b == b'\\' {
                    self.state = State::Ground;
                } else {
                    self.state = State::Escape;
                    self.reset_params();
                    self.advance_byte(performer, b);
                }
            }
        }
    }
}
