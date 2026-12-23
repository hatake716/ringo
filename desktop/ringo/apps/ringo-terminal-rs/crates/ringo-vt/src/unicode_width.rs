//! Fast East Asian Width, Emoji, and combining mark display-width calculation.

/// Returns the terminal cell width (0, 1, or 2) of a Unicode scalar value.
pub fn char_width(ch: char) -> usize {
    let cp = ch as u32;

    // Fast ASCII path
    if cp < 0x7f {
        return if cp < 0x20 { 0 } else { 1 };
    }
    if cp == 0x7f || (0x80..0xa0).contains(&cp) {
        return 0;
    }

    // Zero-width joiners, variation selectors, soft hyphen, format chars
    if matches!(
        cp,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }

    // Combining diacritical marks and common non-spacing marks
    if is_combining(cp) {
        return 0;
    }

    // East Asian Wide / Fullwidth / Emoji
    if is_wide(cp) {
        return 2;
    }

    1
}

/// Returns the total terminal cell width of a UTF-8 string.
pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

pub fn is_combining(cp: u32) -> bool {
    matches!(
        cp,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0711
            | 0x0730..=0x074A
            | 0x07A6..=0x07B0
            | 0x07EB..=0x07F3
            | 0x0816..=0x0819
            | 0x081B..=0x0823
            | 0x0825..=0x0827
            | 0x0829..=0x082D
            | 0x0859..=0x085B
            | 0x0900..=0x0902
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x0981
            | 0x09BC
            | 0x09C1..=0x09C4
            | 0x09CD
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x1160..=0x11FF // Hangul Jamo medial/final
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x2CEF..=0x2CF1
            | 0x2DE0..=0x2DFF
            | 0x302A..=0x302D
            | 0x3099..=0x309A // Japanese combining voiced/semi-voiced marks
            | 0xA66F..=0xA672
            | 0xA674..=0xA67D
            | 0xFE20..=0xFE2F
    )
}

fn is_wide(cp: u32) -> bool {
    matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E // CJK Radicals, Kangxi, Symbols & Punctuation
            | 0x3040..=0x3098 // Hiragana
            | 0x309B..=0x30FF // Hiragana/Katakana
            | 0x3100..=0x3247 // Bopomofo, Hangul Compat, Enclosed CJK
            | 0x3250..=0x4DBF // Enclosed CJK + Extension A
            | 0x4E00..=0xA4CF // CJK Unified Ideographs + Yi
            | 0xA960..=0xA97C
            | 0xAC00..=0xD7A3 // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6B
            | 0xFF01..=0xFF60 // Fullwidth Forms
            | 0xFFE0..=0xFFE6
            | 0x16FE0..=0x16FE4
            | 0x17000..=0x187F7
            | 0x18800..=0x18CD5
            | 0x1F004
            | 0x1F0CF
            | 0x1F170..=0x1F171
            | 0x1F17E..=0x1F17F
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F200..=0x1F202
            | 0x1F210..=0x1F23B
            | 0x1F240..=0x1F248
            | 0x1F250..=0x1F251
            | 0x1F300..=0x1F64F // Misc Symbols & Pictographs, Emoticons
            | 0x1F680..=0x1F6FF // Transport & Map
            | 0x1F900..=0x1F9FF // Supplemental Symbols & Pictographs
            | 0x1FA70..=0x1FAFF // Symbols & Pictographs Extended-A
            | 0x20000..=0x2FFFD // CJK Ext B..F
            | 0x30000..=0x3FFFD // CJK Ext G+
    )
}
