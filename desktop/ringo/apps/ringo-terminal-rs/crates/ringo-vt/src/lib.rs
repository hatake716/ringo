//! Pure-Rust VT/terminal emulation engine modeled on Ghostty's `src/terminal/`.
//! Zero GUI dependencies.

pub mod cell;
pub mod color;
pub mod grid;
pub mod input_encode;
pub mod kitty_gfx;
pub mod modes;
pub mod parser;
pub mod terminal;
pub mod unicode_width;

pub use cell::{Cell, CellFlags, HyperlinkStore, UnderlineStyle};
pub use color::{Color, Rgb, XTERM_256_PALETTE};
pub use grid::{Grid, GridPoint, PromptMark, PromptMarkKind, Row, SearchMatch, Selection, SelectionKind};
pub use input_encode::{encode_focus, encode_key, encode_mouse, encode_paste, KeyCode, KeyEvent, KeyMods, MouseButton, MouseEventKind};
pub use kitty_gfx::{KittyGfxStore, KittyImage, KittyPlacement};
pub use modes::{CursorShape, CursorStyle, DecModes, MouseEncoding, MouseMode};
pub use parser::{Parser, Perform};
pub use terminal::{Terminal, TerminalEvent};
pub use unicode_width::{char_width, str_width};
