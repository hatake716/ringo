//! Terminal cell representation, attributes, and OSC 8 hyperlink table.

use std::collections::HashMap;

use bitflags::bitflags;

use crate::color::Color;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UnderlineStyle {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct CellFlags: u16 {
        const BOLD          = 1 << 0;
        const ITALIC        = 1 << 1;
        const FAINT         = 1 << 2;
        const BLINK         = 1 << 3;
        const INVERSE       = 1 << 4;
        const INVISIBLE     = 1 << 5;
        const STRIKETHROUGH = 1 << 6;
        const OVERLINE      = 1 << 7;
        const WIDE_CHAR     = 1 << 8;
        const WIDE_SPACER   = 1 << 9;
        const PROTECTED     = 1 << 10;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub extra: Option<Box<String>>,
    pub fg: Color,
    pub bg: Color,
    pub underline_color: Color,
    pub underline: UnderlineStyle,
    pub flags: CellFlags,
    pub hyperlink_id: u32,
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank(Color::Default, Color::Default)
    }
}

impl Cell {
    pub fn blank(fg: Color, bg: Color) -> Self {
        Self {
            ch: ' ',
            extra: None,
            fg,
            bg,
            underline_color: Color::Default,
            underline: UnderlineStyle::None,
            flags: CellFlags::empty(),
            hyperlink_id: 0,
        }
    }

    pub fn push_combining(&mut self, ch: char) {
        let extra = self.extra.get_or_insert_with(|| Box::new(String::new()));
        if extra.chars().count() < 16 {
            extra.push(ch);
        }
    }

    pub fn write_to_string(&self, out: &mut String) {
        if self.flags.contains(CellFlags::WIDE_SPACER) {
            return;
        }
        out.push(self.ch);
        if let Some(ref extra) = self.extra {
            out.push_str(extra);
        }
    }

    pub fn has_same_style(&self, other: &Self) -> bool {
        self.fg == other.fg
            && self.bg == other.bg
            && self.underline_color == other.underline_color
            && self.underline == other.underline
            && self.hyperlink_id == other.hyperlink_id
            && (self.flags & !(CellFlags::WIDE_CHAR | CellFlags::WIDE_SPACER | CellFlags::PROTECTED))
                == (other.flags
                    & !(CellFlags::WIDE_CHAR | CellFlags::WIDE_SPACER | CellFlags::PROTECTED))
    }

    pub fn is_empty(&self) -> bool {
        self.ch == ' ' && self.extra.is_none()
    }
}

#[derive(Clone, Debug, Default)]
pub struct CellStyle {
    pub fg: Color,
    pub bg: Color,
    pub underline_color: Color,
    pub underline: UnderlineStyle,
    pub flags: CellFlags,
    pub hyperlink_id: u32,
}

impl CellStyle {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn apply_to(&self, cell: &mut Cell, ch: char, wide: bool) {
        cell.ch = ch;
        cell.extra = None;
        cell.fg = self.fg;
        cell.bg = self.bg;
        cell.underline_color = self.underline_color;
        cell.underline = self.underline;
        cell.flags = if wide {
            self.flags | CellFlags::WIDE_CHAR
        } else {
            self.flags
        };
        cell.hyperlink_id = self.hyperlink_id;
    }
}

#[derive(Clone, Debug, Default)]
pub struct HyperlinkStore {
    next_id: u32,
    by_id: HashMap<u32, (String, String)>,
    by_key: HashMap<(String, String), u32>,
}

impl HyperlinkStore {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            by_id: HashMap::new(),
            by_key: HashMap::new(),
        }
    }

    pub fn insert(&mut self, params: String, uri: String) -> u32 {
        if uri.is_empty() {
            return 0;
        }
        let key = (params.clone(), uri.clone());
        if let Some(&id) = self.by_key.get(&key) {
            return id;
        }
        if self.by_id.len() > 8192 {
            self.clear();
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.by_id.insert(id, (params, uri));
        self.by_key.insert(key, id);
        id
    }

    pub fn get_uri(&self, id: u32) -> Option<&str> {
        self.by_id.get(&id).map(|(_, uri)| uri.as_str())
    }

    pub fn clear(&mut self) {
        self.by_id.clear();
        self.by_key.clear();
        self.next_id = 1;
    }
}
