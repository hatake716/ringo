//! Keyboard accelerator parsing, human label formatting, and mnemonic stripping.

pub const MOD_SHIFT: u32 = 0xffe1;
pub const MOD_CTRL: u32 = 0xffe3;
pub const MOD_ALT: u32 = 0xffe9;
pub const MOD_SUPER: u32 = 0xffeb;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub modifiers: Vec<u32>,
    pub keyval: u32,
}

fn modifier_keyval(name: &str) -> Option<u32> {
    match name {
        "ctrl" | "control" | "primary" => Some(MOD_CTRL),
        "shift" => Some(MOD_SHIFT),
        "alt" => Some(MOD_ALT),
        "super" => Some(MOD_SUPER),
        // `<Meta>` is intentionally rejected because its meaning varies across setups.
        _ => None,
    }
}

fn named_keyval(name: &str) -> Option<u32> {
    Some(match name {
        "f1" => 0xffbe,
        "f2" => 0xffbf,
        "f3" => 0xffc0,
        "f4" => 0xffc1,
        "f5" => 0xffc2,
        "f6" => 0xffc3,
        "f7" => 0xffc4,
        "f8" => 0xffc5,
        "f9" => 0xffc6,
        "f10" => 0xffc7,
        "f11" => 0xffc8,
        "f12" => 0xffc9,
        "return" => 0xff0d,
        "escape" => 0xff1b,
        "tab" => 0xff09,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "home" => 0xff50,
        "end" => 0xff57,
        "page_up" => 0xff55,
        "page_down" => 0xff56,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "space" => 0x020,
        "exclam" => 0x021,
        "quotedbl" => 0x022,
        "numbersign" => 0x023,
        "dollar" => 0x024,
        "percent" => 0x025,
        "ampersand" => 0x026,
        "apostrophe" => 0x027,
        "parenleft" => 0x028,
        "parenright" => 0x029,
        "asterisk" => 0x02a,
        "plus" => 0x02b,
        "comma" => 0x02c,
        "minus" => 0x02d,
        "period" => 0x02e,
        "slash" => 0x02f,
        "colon" => 0x03a,
        "semicolon" => 0x03b,
        "less" => 0x03c,
        "equal" => 0x03d,
        "greater" => 0x03e,
        "question" => 0x03f,
        "at" => 0x040,
        "bracketleft" => 0x05b,
        "backslash" => 0x05c,
        "bracketright" => 0x05d,
        "asciicircum" => 0x05e,
        "underscore" => 0x05f,
        "grave" => 0x060,
        "braceleft" => 0x07b,
        "bar" => 0x07c,
        "braceright" => 0x07d,
        "asciitilde" => 0x07e,
        "print" => 0xff61,
        "insert" => 0xff63,
        "menu" => 0xff67,
        "kp_0" => 0xffb0,
        "kp_1" => 0xffb1,
        "kp_2" => 0xffb2,
        "kp_3" => 0xffb3,
        "kp_4" => 0xffb4,
        "kp_5" => 0xffb5,
        "kp_6" => 0xffb6,
        "kp_7" => 0xffb7,
        "kp_8" => 0xffb8,
        "kp_9" => 0xffb9,
        "kp_decimal" => 0xffae,
        "kp_add" => 0xffab,
        "kp_subtract" => 0xffad,
        "kp_multiply" => 0xffaa,
        "kp_divide" => 0xffaf,
        "kp_enter" => 0xff8d,
        _ => return None,
    })
}

fn key_label(keyval: u32) -> Option<&'static str> {
    Some(match keyval {
        0xff0d => "Return",
        0xff1b => "Escape",
        0xff09 => "Tab",
        0xff08 => "Backspace",
        0xffff => "Delete",
        0xff50 => "Home",
        0xff57 => "End",
        0xff55 => "Page Up",
        0xff56 => "Page Down",
        0xff51 => "Left",
        0xff52 => "Up",
        0xff53 => "Right",
        0xff54 => "Down",
        0x020 => "Space",
        0x05c => "Backslash",
        0xff61 => "Print",
        0xff63 => "Insert",
        0xff67 => "Menu",
        0xff8d => "Enter (keypad)",
        0xffae => "KP\u{2009}.",
        0xffab => "KP\u{2009}+",
        0xffad => "KP\u{2009}-",
        0xffaa => "KP\u{2009}*",
        0xffaf => "KP\u{2009}/",
        0xffbe => "F1",
        0xffbf => "F2",
        0xffc0 => "F3",
        0xffc1 => "F4",
        0xffc2 => "F5",
        0xffc3 => "F6",
        0xffc4 => "F7",
        0xffc5 => "F8",
        0xffc6 => "F9",
        0xffc7 => "F10",
        0xffc8 => "F11",
        0xffc9 => "F12",
        0xffb0 => "KP\u{2009}0",
        0xffb1 => "KP\u{2009}1",
        0xffb2 => "KP\u{2009}2",
        0xffb3 => "KP\u{2009}3",
        0xffb4 => "KP\u{2009}4",
        0xffb5 => "KP\u{2009}5",
        0xffb6 => "KP\u{2009}6",
        0xffb7 => "KP\u{2009}7",
        0xffb8 => "KP\u{2009}8",
        0xffb9 => "KP\u{2009}9",
        _ => return None,
    })
}

fn parse_chord(part: &str) -> Option<Chord> {
    if part.is_empty() {
        return None;
    }

    let mut modifiers = Vec::new();
    let mut rest = part;
    while let Some(after_open) = rest.strip_prefix('<') {
        let Some(close_idx) = after_open.find('>') else {
            break;
        };
        let token = &after_open[..close_idx];
        if token.is_empty() || token.contains('<') {
            break;
        }
        let kv = modifier_keyval(&token.to_ascii_lowercase())?;
        if !modifiers.contains(&kv) {
            modifiers.push(kv);
        }
        rest = &after_open[close_idx + 1..];
    }

    let keyval = if rest.chars().count() == 1 {
        let ch = rest.chars().next()?;
        let lower = ch.to_ascii_lowercase() as u32;
        if !(0x21..=0x7e).contains(&lower) {
            return None;
        }
        lower
    } else {
        named_keyval(&rest.to_ascii_lowercase())?
    };

    Some(Chord { modifiers, keyval })
}

/// Parse a space-separated multi-chord GTK accelerator string (e.g. `"<Ctrl>K <Ctrl>C"`).
pub fn parse_accelerator(accel: &str) -> Option<Vec<Chord>> {
    if accel.is_empty() {
        return None;
    }
    let mut chords = Vec::new();
    for part in accel.split(' ') {
        chords.push(parse_chord(part)?);
    }
    Some(chords)
}

fn chord_label(chord: &Chord) -> String {
    const MOD_ORDER: &[(u32, &str)] = &[
        (MOD_SHIFT, "Shift"),
        (MOD_CTRL, "Ctrl"),
        (MOD_ALT, "Alt"),
        (MOD_SUPER, "Super"),
    ];
    let mut parts: Vec<String> = MOD_ORDER
        .iter()
        .filter(|(m, _)| chord.modifiers.contains(m))
        .map(|(_, label)| (*label).to_string())
        .collect();
    if let Some(lbl) = key_label(chord.keyval) {
        parts.push(lbl.to_string());
    } else {
        let ch = char::from_u32(chord.keyval).unwrap_or('?');
        parts.push(ch.to_ascii_uppercase().to_string());
    }
    parts.join("+")
}

/// Format an accelerator string into human-readable display text (e.g. `"Shift+Ctrl+N"`).
pub fn accelerator_label(accel: &str) -> Option<String> {
    let chords = parse_accelerator(accel)?;
    Some(
        chords
            .iter()
            .map(chord_label)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Normalize an accelerator into a canonical string for duplicate shortcut detection.
pub fn normalized_accelerator_key(accel: &str) -> Option<String> {
    let chords = parse_accelerator(accel)?;
    let normalized = chords
        .into_iter()
        .map(|mut chord| {
            chord.modifiers.sort_unstable();
            let mut parts: Vec<String> = chord.modifiers.iter().map(ToString::to_string).collect();
            parts.push(chord.keyval.to_string());
            parts.join("+")
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(normalized)
}

/// Strip trailing CJK-style `(_X)` / `(&X)` mnemonics (preserving `…` / `...`)
/// and inline `_` mnemonic markers.
pub fn strip_mnemonic(label: &str) -> String {
    let (stem, suffix) = if let Some(s) = label.strip_suffix('…') {
        (s, "…")
    } else if let Some(s) = label.strip_suffix("...") {
        (s, "...")
    } else {
        (label, "")
    };

    let stripped = strip_trailing_paren_mnemonic(stem)
        .map(|prefix| format!("{prefix}{suffix}"))
        .unwrap_or_else(|| label.to_string());

    let mut out = String::with_capacity(stripped.len());
    let mut chars = stripped.chars();
    while let Some(c) = chars.next() {
        if c == '_' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn strip_trailing_paren_mnemonic(stem: &str) -> Option<&str> {
    let before_close = stem.strip_suffix(')')?;
    let mut rev = before_close.char_indices().rev();
    let (_, key_ch) = rev.next()?;
    if key_ch == '_' || key_ch == '&' || key_ch == ')' {
        return None;
    }
    let (_, marker) = rev.next()?;
    if marker != '_' && marker != '&' {
        return None;
    }
    let (open_idx, open_paren) = rev.next()?;
    if open_paren != '(' {
        return None;
    }
    Some(before_close[..open_idx].trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_mnemonic_handles_cjk_ellipsis_and_inline_underscores() {
        assert_eq!(strip_mnemonic("_File"), "File");
        assert_eq!(strip_mnemonic("File (_F)"), "File");
        assert_eq!(strip_mnemonic("Save As (_S)…"), "Save As…");
        assert_eq!(strip_mnemonic("Open (_O)..."), "Open...");
        assert_eq!(strip_mnemonic("Quit (&Q)"), "Quit");
        assert_eq!(strip_mnemonic("保存(_S)…"), "保存…");
        assert_eq!(strip_mnemonic("__Underscore"), "_Underscore");
        assert_eq!(strip_mnemonic("Normal (info)"), "Normal (info)");
        assert_eq!(strip_mnemonic("Bad (__)"), "Bad (_)");
    }

    #[test]
    fn parse_accelerator_supports_multi_chord_and_keypad_and_rejects_meta() {
        assert_eq!(parse_accelerator("<Meta>A"), None);
        assert_eq!(parse_accelerator("<Ctrl><Meta>K"), None);
        assert_eq!(parse_accelerator(""), None);
        assert_eq!(parse_accelerator("<Ctrl>K "), None);
        assert_eq!(
            parse_accelerator("<"),
            Some(vec![Chord { modifiers: vec![], keyval: b'<' as u32 }])
        );
        assert_eq!(
            parse_accelerator("<Ctrl><"),
            Some(vec![Chord { modifiers: vec![MOD_CTRL], keyval: b'<' as u32 }])
        );

        let multi = parse_accelerator("<Ctrl>K <Ctrl>C").expect("valid multi-chord");
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[0], Chord { modifiers: vec![MOD_CTRL], keyval: b'k' as u32 });
        assert_eq!(multi[1], Chord { modifiers: vec![MOD_CTRL], keyval: b'c' as u32 });

        let kp = parse_accelerator("<Primary><Shift>kp_0").expect("valid kp_0");
        assert_eq!(
            kp,
            vec![Chord {
                modifiers: vec![MOD_CTRL, MOD_SHIFT],
                keyval: 0xffb0,
            }]
        );
    }

    #[test]
    fn accelerator_label_formats_modifiers_and_keypad() {
        assert_eq!(
            accelerator_label("<Super><Alt><Ctrl><Shift>n").as_deref(),
            Some("Shift+Ctrl+Alt+Super+N")
        );
        assert_eq!(
            accelerator_label("<Ctrl>kp_0").as_deref(),
            Some("Ctrl+KP\u{2009}0")
        );
        assert_eq!(
            accelerator_label("<Ctrl>kp_enter").as_deref(),
            Some("Ctrl+Enter (keypad)")
        );
        assert_eq!(
            accelerator_label("<Ctrl>K <Ctrl>C").as_deref(),
            Some("Ctrl+K Ctrl+C")
        );
    }
}
