//! Zero-dependency text VDF parser compatible with Python `vdf.loads`
//! for bounded reads of Steam `libraryfolders.vdf` and `appmanifest_*.acf`.

use std::fs::File;
use std::io::Read;
use std::path::Path;

pub const METADATA_LIMIT: usize = 4 * 1024 * 1024;
const MAX_NESTING_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfValue {
    Map(VdfMap),
    Str(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VdfMap {
    pub entries: Vec<(String, VdfValue)>,
}

impl VdfMap {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Case-insensitive lookup matching Python `dict` overwrite semantics
    /// (the last entry with a matching ASCII-case-insensitive key wins).
    pub fn get_ci(&self, key: &str) -> Option<&VdfValue> {
        for (k, v) in self.entries.iter().rev() {
            if k.eq_ignore_ascii_case(key) {
                return Some(v);
            }
        }
        None
    }

    pub fn get_ci_map(&self, key: &str) -> Option<&VdfMap> {
        match self.get_ci(key) {
            Some(VdfValue::Map(map)) => Some(map),
            _ => None,
        }
    }

    pub fn get_ci_str(&self, key: &str) -> Option<&str> {
        match self.get_ci(key) {
            Some(VdfValue::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    LBrace,
    RBrace,
    Str(String),
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        let stripped = input.strip_prefix('\u{feff}').unwrap_or(input);
        Self {
            bytes: stripped.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'/'
                && self.pos + 1 < self.bytes.len()
                && self.bytes[self.pos + 1] == b'/'
            {
                self.pos += 2;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn next_token(&mut self) -> Result<Option<Token>, String> {
        self.skip_ws_and_comments();
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        match self.bytes[self.pos] {
            b'{' => {
                self.pos += 1;
                Ok(Some(Token::LBrace))
            }
            b'}' => {
                self.pos += 1;
                Ok(Some(Token::RBrace))
            }
            b'"' => {
                self.pos += 1;
                let mut buf = Vec::new();
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    self.pos += 1;
                    if b == b'"' {
                        let s = String::from_utf8(buf)
                            .map_err(|_| "invalid UTF-8 in VDF quoted string".to_string())?;
                        return Ok(Some(Token::Str(s)));
                    }
                    if b == b'\\' && self.pos < self.bytes.len() {
                        let esc = self.bytes[self.pos];
                        self.pos += 1;
                        match esc {
                            b'n' => buf.push(b'\n'),
                            b't' => buf.push(b'\t'),
                            b'r' => buf.push(b'\r'),
                            b'\\' => buf.push(b'\\'),
                            b'"' => buf.push(b'"'),
                            other => {
                                buf.push(b'\\');
                                buf.push(other);
                            }
                        }
                    } else {
                        buf.push(b);
                    }
                }
                Err("unterminated quoted string in VDF".to_string())
            }
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if b.is_ascii_whitespace() || b == b'{' || b == b'}' || b == b'"' {
                        break;
                    }
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "invalid UTF-8 in VDF token".to_string())?
                    .to_string();
                Ok(Some(Token::Str(s)))
            }
        }
    }
}

fn parse_map(lexer: &mut Lexer<'_>, expect_rbrace: bool, depth: usize) -> Result<VdfMap, String> {
    if depth > MAX_NESTING_DEPTH {
        return Err("text VDF nesting too deep".to_string());
    }
    let mut map = VdfMap::new();
    while let Some(tok) = lexer.next_token()? {
        match tok {
            Token::RBrace => {
                if expect_rbrace {
                    return Ok(map);
                }
                return Err("unexpected '}' at top level".to_string());
            }
            Token::LBrace => {
                return Err("unexpected '{' where key expected".to_string());
            }
            Token::Str(key) => {
                let Some(val_tok) = lexer.next_token()? else {
                    return Err(format!("unexpected EOF after key {key:?}"));
                };
                match val_tok {
                    Token::LBrace => {
                        let sub = parse_map(lexer, true, depth + 1)?;
                        map.entries.push((key, VdfValue::Map(sub)));
                    }
                    Token::Str(val) => {
                        map.entries.push((key, VdfValue::Str(val)));
                    }
                    Token::RBrace => {
                        return Err(format!("unexpected '}}' after key {key:?}"));
                    }
                }
            }
        }
    }
    if expect_rbrace {
        return Err("unclosed '{' in VDF".to_string());
    }
    Ok(map)
}

pub fn loads(input: &str) -> Result<VdfMap, String> {
    let mut lexer = Lexer::new(input);
    parse_map(&mut lexer, false, 0)
}

/// Read and parse a user-owned VDF metadata file up to `METADATA_LIMIT`.
/// Returns an empty map if the file is unreadable, oversized, invalid UTF-8, or malformed.
pub fn read_metadata(path: &Path) -> VdfMap {
    let Ok(file) = File::open(path) else {
        return VdfMap::new();
    };
    let mut data = Vec::new();
    let mut limited = file.take((METADATA_LIMIT + 1) as u64);
    if limited.read_to_end(&mut data).is_err() || data.len() > METADATA_LIMIT {
        return VdfMap::new();
    }
    let Ok(text) = std::str::from_utf8(&data) else {
        return VdfMap::new();
    };
    loads(text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "steam-dual-gpu-vdf-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn parses_escaped_unicode_and_comments() {
        let src = "\u{feff}// comment\n\"LibraryFolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"/tmp/ゲーム \\\\ disk \\\"quoted\\\"\"\n\t}\n}\n";
        let root = loads(src).unwrap();
        let folders = root.get_ci_map("libraryfolders").unwrap();
        let entry = folders.get_ci_map("0").unwrap();
        assert_eq!(
            entry.get_ci_str("PATH"),
            Some(r#"/tmp/ゲーム \ disk "quoted""#)
        );
    }

    #[test]
    fn rejects_malformed_and_oversized_files_gracefully() {
        let malformed = unique_temp_path("malformed");
        std::fs::write(&malformed, "\"libraryfolders\"\n{\n\"broken").unwrap();
        assert!(read_metadata(&malformed).entries.is_empty());
        let _ = std::fs::remove_file(&malformed);

        let oversized = unique_temp_path("oversized");
        let mut f = File::create(&oversized).unwrap();
        f.write_all(&vec![b' '; METADATA_LIMIT + 1]).unwrap();
        assert!(read_metadata(&oversized).entries.is_empty());
        let _ = std::fs::remove_file(&oversized);
    }
}
