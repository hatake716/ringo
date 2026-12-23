//! Order-preserving, duplicate-key-preserving text & binary VDF parser/serializer.
//! Compatible with Python `vdf.VDFDict` (`merge_duplicate_keys=False`).

#[derive(Debug, Clone, PartialEq)]
pub enum VdfValue {
    Map(VdfMap),
    Str(String),
    Int32(i32),
    Float32(f32),
    Pointer(u32),
    WideStr(Vec<u16>),
    Color(u32),
    UInt64(u64),
    Int64(i64),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VdfMap {
    pub entries: Vec<(String, VdfValue)>,
}

impl VdfMap {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Case-insensitive get. Returns Err on ambiguous duplicate keys.
    pub fn ci_get(&self, key: &str) -> Result<Option<&VdfValue>, String> {
        let mut found: Option<&VdfValue> = None;
        let mut count = 0usize;
        for (k, v) in &self.entries {
            if k.eq_ignore_ascii_case(key) {
                found = Some(v);
                count += 1;
            }
        }
        if count > 1 {
            return Err(format!(
                "ambiguous case-insensitive match for {key:?}: {count} keys"
            ));
        }
        Ok(found)
    }

    pub fn ci_get_map(&self, key: &str) -> Result<Option<&VdfMap>, String> {
        match self.ci_get(key)? {
            Some(VdfValue::Map(m)) => Ok(Some(m)),
            _ => Ok(None),
        }
    }

    pub fn ci_get_map_mut(&mut self, key: &str) -> Result<Option<&mut VdfMap>, String> {
        let mut idx: Option<usize> = None;
        let mut count = 0usize;
        for (i, (k, _)) in self.entries.iter().enumerate() {
            if k.eq_ignore_ascii_case(key) {
                idx = Some(i);
                count += 1;
            }
        }
        if count > 1 {
            return Err(format!(
                "ambiguous case-insensitive match for {key:?}: {count} keys"
            ));
        }
        if let Some(i) = idx {
            if let VdfValue::Map(ref mut m) = self.entries[i].1 {
                return Ok(Some(m));
            }
        }
        Ok(None)
    }

    /// Case-insensitive set: updates first existing key in-place, or appends new key.
    pub fn ci_set(&mut self, key: &str, value: VdfValue) {
        for (k, v) in &mut self.entries {
            if k.eq_ignore_ascii_case(key) {
                *v = value;
                return;
            }
        }
        self.entries.push((key.to_string(), value));
    }

    pub fn as_str_ci(&self, key: &str) -> Result<Option<String>, String> {
        match self.ci_get(key)? {
            Some(VdfValue::Str(s)) => Ok(Some(s.clone())),
            Some(VdfValue::Int32(n)) => Ok(Some(n.to_string())),
            Some(VdfValue::UInt64(n)) => Ok(Some(n.to_string())),
            Some(VdfValue::Int64(n)) => Ok(Some(n.to_string())),
            _ => Ok(None),
        }
    }
}

// ---- Binary VDF -------------------------------------------------------------

const TYPE_MAP: u8 = 0x00;
const TYPE_STR: u8 = 0x01;
const TYPE_INT32: u8 = 0x02;
const TYPE_FLOAT32: u8 = 0x03;
const TYPE_POINTER: u8 = 0x04;
const TYPE_WIDESTR: u8 = 0x05;
const TYPE_COLOR: u8 = 0x06;
const TYPE_UINT64: u8 = 0x07;
const TYPE_END: u8 = 0x08;
const TYPE_INT64: u8 = 0x0A;

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<String, String> {
    let start = *pos;
    let rel_end = data[start..]
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| "unterminated binary VDF string".to_string())?;
    *pos = start + rel_end + 1;
    Ok(String::from_utf8_lossy(&data[start..start + rel_end]).into_owned())
}

fn read_u32_le(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > data.len() {
        return Err("unexpected EOF reading u32".to_string());
    }
    let val = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(val)
}

fn read_u64_le(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    if *pos + 8 > data.len() {
        return Err("unexpected EOF reading u64".to_string());
    }
    let val = u64::from_le_bytes(data[*pos..*pos + 8].try_into().unwrap());
    *pos += 8;
    Ok(val)
}

fn parse_binary_map(
    data: &[u8],
    pos: &mut usize,
    key_table: Option<&[String]>,
    depth: usize,
) -> Result<VdfMap, String> {
    if depth > 128 {
        return Err("binary VDF nesting too deep".to_string());
    }
    let mut map = VdfMap::new();
    while *pos < data.len() {
        let tag = data[*pos];
        *pos += 1;
        if tag == TYPE_END {
            return Ok(map);
        }
        let key = if let Some(table) = key_table {
            let idx = read_u32_le(data, pos)? as usize;
            table
                .get(idx)
                .ok_or_else(|| format!("key_table index {idx} out of bounds"))?
                .clone()
        } else {
            read_cstr(data, pos)?
        };
        let value = match tag {
            TYPE_MAP => VdfValue::Map(parse_binary_map(data, pos, key_table, depth + 1)?),
            TYPE_STR => VdfValue::Str(read_cstr(data, pos)?),
            TYPE_INT32 => VdfValue::Int32(read_u32_le(data, pos)? as i32),
            TYPE_FLOAT32 => VdfValue::Float32(f32::from_bits(read_u32_le(data, pos)?)),
            TYPE_POINTER => VdfValue::Pointer(read_u32_le(data, pos)?),
            TYPE_WIDESTR => {
                let mut units = Vec::new();
                loop {
                    if *pos + 2 > data.len() {
                        return Err("unterminated wide string".to_string());
                    }
                    let u = u16::from_le_bytes([data[*pos], data[*pos + 1]]);
                    *pos += 2;
                    if u == 0 {
                        break;
                    }
                    units.push(u);
                }
                VdfValue::WideStr(units)
            }
            TYPE_COLOR => VdfValue::Color(read_u32_le(data, pos)?),
            TYPE_UINT64 => VdfValue::UInt64(read_u64_le(data, pos)?),
            TYPE_INT64 => VdfValue::Int64(read_u64_le(data, pos)? as i64),
            other => return Err(format!("unknown binary VDF type 0x{other:02x}")),
        };
        map.entries.push((key, value));
    }
    Ok(map)
}

pub fn binary_loads(data: &[u8], key_table: Option<&[String]>) -> Result<VdfMap, String> {
    let mut pos = 0;
    let map = parse_binary_map(data, &mut pos, key_table, 0)?;
    Ok(map)
}

fn dump_binary_map(map: &VdfMap, out: &mut Vec<u8>) {
    for (key, val) in &map.entries {
        match val {
            VdfValue::Map(sub) => {
                out.push(TYPE_MAP);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                dump_binary_map(sub, out);
            }
            VdfValue::Str(s) => {
                out.push(TYPE_STR);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                out.extend_from_slice(s.as_bytes());
                out.push(0);
            }
            VdfValue::Int32(n) => {
                out.push(TYPE_INT32);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                out.extend_from_slice(&n.to_le_bytes());
            }
            VdfValue::Float32(f) => {
                out.push(TYPE_FLOAT32);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                out.extend_from_slice(&f.to_bits().to_le_bytes());
            }
            VdfValue::Pointer(p) => {
                out.push(TYPE_POINTER);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                out.extend_from_slice(&p.to_le_bytes());
            }
            VdfValue::WideStr(units) => {
                out.push(TYPE_WIDESTR);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                for &u in units {
                    out.extend_from_slice(&u.to_le_bytes());
                }
                out.extend_from_slice(&0u16.to_le_bytes());
            }
            VdfValue::Color(c) => {
                out.push(TYPE_COLOR);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                out.extend_from_slice(&c.to_le_bytes());
            }
            VdfValue::UInt64(n) => {
                out.push(TYPE_UINT64);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                out.extend_from_slice(&n.to_le_bytes());
            }
            VdfValue::Int64(n) => {
                out.push(TYPE_INT64);
                out.extend_from_slice(key.as_bytes());
                out.push(0);
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
    }
    out.push(TYPE_END);
}

pub fn binary_dumps(map: &VdfMap) -> Vec<u8> {
    let mut out = Vec::new();
    dump_binary_map(map, &mut out);
    out
}

// ---- Text VDF ---------------------------------------------------------------

#[derive(Debug, PartialEq)]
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
        let input = input.strip_prefix('\u{feff}').unwrap_or(input);
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'/' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'/'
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
                            .map_err(|_| "invalid UTF-8 in VDF string".to_string())?;
                        return Ok(Some(Token::Str(s)));
                    }
                    if b == b'\\' && self.pos < self.bytes.len() {
                        let esc = self.bytes[self.pos];
                        self.pos += 1;
                        match esc {
                            b'n' => buf.push(b'\n'),
                            b't' => buf.push(b'\t'),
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

fn parse_text_map(lexer: &mut Lexer<'_>, expect_rbrace: bool, depth: usize) -> Result<VdfMap, String> {
    if depth > 128 {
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
                        let sub = parse_text_map(lexer, true, depth + 1)?;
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

pub fn text_loads(input: &str) -> Result<VdfMap, String> {
    let mut lexer = Lexer::new(input);
    parse_text_map(&mut lexer, false, 0)
}

fn escape_vdf_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
}

fn dump_text_map(map: &VdfMap, indent: usize, out: &mut String) {
    for (key, val) in &map.entries {
        for _ in 0..indent {
            out.push('\t');
        }
        escape_vdf_str(key, out);
        match val {
            VdfValue::Map(sub) => {
                out.push('\n');
                for _ in 0..indent {
                    out.push('\t');
                }
                out.push_str("{\n");
                dump_text_map(sub, indent + 1, out);
                for _ in 0..indent {
                    out.push('\t');
                }
                out.push_str("}\n");
            }
            VdfValue::Str(s) => {
                out.push_str("\t\t");
                escape_vdf_str(s, out);
                out.push('\n');
            }
            VdfValue::Int32(n) => {
                out.push_str("\t\t");
                escape_vdf_str(&n.to_string(), out);
                out.push('\n');
            }
            VdfValue::UInt64(n) => {
                out.push_str("\t\t");
                escape_vdf_str(&n.to_string(), out);
                out.push('\n');
            }
            VdfValue::Int64(n) => {
                out.push_str("\t\t");
                escape_vdf_str(&n.to_string(), out);
                out.push('\n');
            }
            VdfValue::Float32(f) => {
                out.push_str("\t\t");
                escape_vdf_str(&f.to_string(), out);
                out.push('\n');
            }
            VdfValue::Pointer(p) => {
                out.push_str("\t\t");
                escape_vdf_str(&p.to_string(), out);
                out.push('\n');
            }
            VdfValue::Color(c) => {
                out.push_str("\t\t");
                escape_vdf_str(&c.to_string(), out);
                out.push('\n');
            }
            VdfValue::WideStr(units) => {
                let s = String::from_utf16_lossy(units);
                out.push_str("\t\t");
                escape_vdf_str(&s, out);
                out.push('\n');
            }
        }
    }
}

pub fn text_dumps(map: &VdfMap) -> String {
    let mut out = String::new();
    dump_text_map(map, 0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_text_vdf_roundtrip_and_duplicates() {
        let src = r#"
"UserLocalConfigStore"
{
    "Software"
    {
        "Valve"
        {
            "Steam"
            {
                "apps"
                {
                    "123"
                    {
                        "LaunchOptions"		"foo \"bar\""
                    }
                    "dup"		"a"
                    "dup"		"b"
                }
            }
        }
    }
}
"#;
        let parsed = text_loads(src).unwrap();
        let dumped = text_dumps(&parsed);
        let reparsed = text_loads(&dumped).unwrap();
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn test_binary_vdf_roundtrip() {
        let mut sc = VdfMap::new();
        sc.entries.push(("appid".into(), VdfValue::Int32(-12345)));
        sc.entries
            .push(("AppName".into(), VdfValue::Str("My Game".into())));
        sc.entries
            .push(("LaunchOptions".into(), VdfValue::Str(String::new())));
        let mut shortcuts = VdfMap::new();
        shortcuts.entries.push(("0".into(), VdfValue::Map(sc)));
        let mut root = VdfMap::new();
        root.entries
            .push(("shortcuts".into(), VdfValue::Map(shortcuts)));

        let bytes = binary_dumps(&root);
        let reparsed = binary_loads(&bytes, None).unwrap();
        assert_eq!(root, reparsed);
    }
}
