//! Document I/O, statistics, and find/replace helpers for Ringo Text Editor.

use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextStats {
    pub lines: usize,
    pub chars: usize,
    pub words: usize,
}

pub fn load_file_utf8(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| format!("{}: UTF-8 テキストとして読み込めません", path.display()))
}

pub fn save_file_utf8(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }
    fs::write(path, content.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn compute_stats(text: &str) -> TextStats {
    let lines = if text.is_empty() {
        1
    } else {
        text.bytes().filter(|&b| b == b'\n').count() + 1
    };
    let chars = text.chars().count();
    let words = text.split_whitespace().count();
    TextStats { lines, chars, words }
}

pub fn find_all_ranges(text: &str, needle: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    if case_sensitive {
        let mut start = 0;
        while let Some(pos) = text[start..].find(needle) {
            let abs = start + pos;
            let char_start = text[..abs].chars().count();
            let char_len = needle.chars().count();
            ranges.push((char_start, char_start + char_len));
            start = abs + needle.len();
        }
    } else {
        let hay_chars: Vec<char> = text.chars().collect();
        let needle_lower: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
        if needle_lower.is_empty() {
            return Vec::new();
        }
        let hay_lower: Vec<char> = hay_chars.iter().flat_map(|c| c.to_lowercase()).collect();
        let n_len = needle_lower.len();
        if hay_lower.len() >= n_len && hay_lower.len() == hay_chars.len() {
            let mut i = 0;
            while i + n_len <= hay_lower.len() {
                if hay_lower[i..i + n_len] == needle_lower[..] {
                    ranges.push((i, i + n_len));
                    i += n_len;
                } else {
                    i += 1;
                }
            }
        } else {
            // Fallback for rare Unicode case-expansion characters
            let lower_text = text.to_lowercase();
            let lower_needle = needle.to_lowercase();
            let mut start = 0;
            while let Some(pos) = lower_text[start..].find(&lower_needle) {
                let abs = start + pos;
                let char_start = lower_text[..abs].chars().count();
                let char_len = lower_needle.chars().count();
                ranges.push((char_start, char_start + char_len));
                start = abs + lower_needle.len();
            }
        }
    }
    ranges
}

pub fn replace_all(text: &str, needle: &str, replacement: &str, case_sensitive: bool) -> (String, usize) {
    if needle.is_empty() {
        return (text.to_string(), 0);
    }
    if case_sensitive {
        let count = text.matches(needle).count();
        (text.replace(needle, replacement), count)
    } else {
        let ranges = find_all_ranges(text, needle, false);
        if ranges.is_empty() {
            return (text.to_string(), 0);
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        let count = ranges.len();
        for (s, e) in ranges {
            if s > cursor {
                out.extend(&chars[cursor..s.min(chars.len())]);
            }
            out.push_str(replacement);
            cursor = e.min(chars.len());
        }
        if cursor < chars.len() {
            out.extend(&chars[cursor..]);
        }
        (out, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_and_find_replace() {
        let s = compute_stats("hello world\n日本語 テスト");
        assert_eq!(s.lines, 2);
        assert_eq!(s.words, 4);
        assert_eq!(find_all_ranges("Foo foo FOO", "foo", true), vec![(4, 7)]);
        assert_eq!(
            find_all_ranges("Foo foo FOO", "foo", false),
            vec![(0, 3), (4, 7), (8, 11)]
        );
        let (out, n) = replace_all("Foo foo FOO", "foo", "bar", false);
        assert_eq!(out, "bar bar bar");
        assert_eq!(n, 3);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("ringo-editor-test-{}", std::process::id()));
        let file = dir.join("sample.txt");
        save_file_utf8(&file, "こんにちは\nRingo\n").unwrap();
        let loaded = load_file_utf8(&file).unwrap();
        assert_eq!(loaded, "こんにちは\nRingo\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
