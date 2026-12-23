//! Strata's qwen35 pre-tokenizer. Each branch below is one ordered alternative
//! of QWEN35_PATTERN in terminal/tools/strata_tokenizer.py.
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Other,
    Letter,
    Mark,
    Number,
    Space,
}

fn class(c: char) -> Class {
    if c.is_ascii_alphabetic() {
        return Class::Letter;
    }
    if c.is_ascii_digit() {
        return Class::Number;
    }
    if c.is_whitespace() {
        return Class::Space;
    }
    if c.is_ascii() {
        return Class::Other;
    }
    match c.general_category_group() {
        GeneralCategoryGroup::Letter => Class::Letter,
        GeneralCategoryGroup::Mark => Class::Mark,
        GeneralCategoryGroup::Number => Class::Number,
        _ => Class::Other,
    }
}

fn word(c: char) -> bool {
    matches!(class(c), Class::Letter | Class::Mark)
}

fn piece_len(text: &str) -> usize {
    let mut chars = text.char_indices().peekable();
    let (_, first) = chars.next().unwrap();
    if first == '\'' {
        let tail = &text.as_bytes()[1..];
        if let Some(c) = tail.first() {
            match c.to_ascii_lowercase() {
                b's' | b't' | b'm' | b'd' => return 2,
                b'r' | b'v' if tail.get(1).is_some_and(|c| c.eq_ignore_ascii_case(&b'e')) => {
                    return 3
                }
                b'l' if tail.get(1).is_some_and(|c| c.eq_ignore_ascii_case(&b'l')) => return 3,
                _ => {}
            }
        }
    }

    let category = class(first);
    // An optional non-letter/non-number can prefix the run, including a mark.
    if matches!(category, Class::Letter | Class::Mark)
        || (first != '\r'
            && first != '\n'
            && category != Class::Number
            && chars.peek().is_some_and(|(_, c)| word(*c)))
    {
        return chars
            .find(|(_, c)| !word(*c))
            .map_or(text.len(), |(i, _)| i);
    }
    if category == Class::Number {
        return first.len_utf8();
    }

    if category == Class::Other
        || (first == ' ' && chars.peek().is_some_and(|(_, c)| class(*c) == Class::Other))
    {
        while chars.peek().is_some_and(|(_, c)| class(*c) == Class::Other) {
            chars.next();
        }
        while chars.peek().is_some_and(|(_, c)| *c == '\r' || *c == '\n') {
            chars.next();
        }
        return chars.peek().map_or(text.len(), |(i, _)| *i);
    }

    // Whitespace through the final CR/LF wins. Otherwise, before non-space
    // leave the final whitespace for the next match (the reference lookahead).
    let mut newline_end = if matches!(first, '\r' | '\n') { 1 } else { 0 };
    let mut last = 0;
    let mut end = first.len_utf8();
    for (i, c) in chars {
        if !c.is_whitespace() {
            break;
        }
        last = i;
        end = i + c.len_utf8();
        if matches!(c, '\r' | '\n') {
            newline_end = end;
        }
    }
    if newline_end > 0 {
        newline_end
    } else if end < text.len() && last > 0 {
        last
    } else {
        end
    }
}

pub fn pieces(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let (part, rest) = text.split_at(piece_len(text));
        text = rest;
        Some(part)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen35_boundaries() {
        let s = "I'LL  e\u{301}_漢\r\n\t\u{3000}A123 !\r\n";
        let expected = [
            "I",
            "'LL",
            " ",
            " e\u{301}",
            "_漢",
            "\r\n",
            "\t",
            "\u{3000}A",
            "1",
            "2",
            "3",
            " !\r\n",
        ];
        assert_eq!(pieces(s).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn reference_unicode_classes() {
        // FNV-1a over all Unicode scalar values in order. The reference
        // class bytes are 1=L, 2=M, 3=N, 4=space, 0=other as matched by
        // Python regex==2026.9.10 on the actual Strata installation.
        let mut hash = 0xcbf29ce484222325_u64;
        for c in (0..=0x10ffff).filter_map(char::from_u32) {
            hash = (hash ^ class(c) as u64).wrapping_mul(0x100000001b3);
        }
        assert_eq!(hash, 0xee914602487074c9);
    }
}
