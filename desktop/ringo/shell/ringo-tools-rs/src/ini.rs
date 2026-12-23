//! Line-preserving, lossless byte-level INI editor. Preserves comments, key order, duplicate keys, blank lines,
//! nested KDE `[Colors:Header][Inactive]` sections, CRLF/LF endings, and non-UTF-8 bytes.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct Span {
    pub name: Option<String>,
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn body_start(&self) -> usize {
        if self.name.is_none() {
            self.start
        } else {
            self.start + 1
        }
    }
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &bytes[start..end]
}

fn line_ending(line: &[u8]) -> &'static [u8] {
    if line.ends_with(b"\r\n") {
        b"\r\n"
    } else if line.ends_with(b"\n") {
        b"\n"
    } else {
        b""
    }
}

fn strip_line_ending(line: &[u8]) -> &[u8] {
    let end_len = line_ending(line).len();
    &line[..line.len() - end_len]
}

fn split_lines_keepends(data: &[u8]) -> Vec<Vec<u8>> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut i = 0;
    let mut start = 0;
    while i < data.len() {
        if data[i] == b'\r' {
            if i + 1 < data.len() && data[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            lines.push(data[start..i].to_vec());
            start = i;
        } else if data[i] == b'\n' {
            i += 1;
            lines.push(data[start..i].to_vec());
            start = i;
        } else {
            i += 1;
        }
    }
    if start < data.len() {
        lines.push(data[start..].to_vec());
    }
    lines
}

fn section_name(line: &[u8]) -> Option<String> {
    let t = trim_ascii(line);
    if t.len() >= 2 && t[0] == b'[' && t[t.len() - 1] == b']' {
        Some(String::from_utf8_lossy(&t[1..t.len() - 1]).into_owned())
    } else {
        None
    }
}

fn key_of(line: &[u8]) -> Option<&[u8]> {
    let t = trim_ascii(line);
    if t.is_empty() || matches!(t[0], b'#' | b';' | b'[') {
        return None;
    }
    let eq = t.iter().position(|&b| b == b'=')?;
    Some(trim_ascii(&t[..eq]))
}

pub fn value_of_line(line: &[u8]) -> Option<Vec<u8>> {
    let eq = line.iter().position(|&b| b == b'=')?;
    let val = trim_ascii(&line[eq + 1..]);
    if val.len() >= 2 && val[0] == b'"' && val[val.len() - 1] == b'"' {
        Some(val[1..val.len() - 1].to_vec())
    } else {
        Some(val.to_vec())
    }
}

fn is_blank_line(line: &[u8]) -> bool {
    trim_ascii(line).is_empty()
}

#[derive(Debug, Clone)]
pub struct IniText {
    pub lines: Vec<Vec<u8>>,
    pub newline: &'static [u8],
}

impl IniText {
    pub fn from_bytes(data: &[u8]) -> Self {
        let newline: &'static [u8] = if data.windows(2).any(|w| w == b"\r\n") {
            b"\r\n"
        } else {
            b"\n"
        };
        Self {
            lines: split_lines_keepends(data),
            newline,
        }
    }

    pub fn from_str_text(text: &str) -> Self {
        Self::from_bytes(text.as_bytes())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let total: usize = self.lines.iter().map(|l| l.len()).sum();
        let mut out = Vec::with_capacity(total);
        for l in &self.lines {
            out.extend_from_slice(l);
        }
        out
    }

    pub fn spans(&self) -> Vec<Span> {
        let mut spans = Vec::new();
        let mut current = Span {
            name: None,
            start: 0,
            end: 0,
        };
        for (idx, line) in self.lines.iter().enumerate() {
            if let Some(name) = section_name(line) {
                current.end = idx;
                spans.push(current);
                current = Span {
                    name: Some(name),
                    start: idx,
                    end: idx,
                };
            }
        }
        current.end = self.lines.len();
        spans.push(current);
        spans
    }

    fn matching(&self, section: Option<&str>) -> Vec<Span> {
        self.spans()
            .into_iter()
            .filter(|s| s.name.as_deref() == section)
            .collect()
    }

    fn ensure_last_line_terminated(&mut self) {
        if let Some(last) = self.lines.last_mut() {
            if line_ending(last).is_empty() {
                last.extend_from_slice(self.newline);
            }
        }
    }

    fn insert_line(&mut self, index: usize, raw_no_nl: &[u8]) {
        if index > 0 && line_ending(&self.lines[index - 1]).is_empty() {
            self.lines[index - 1].extend_from_slice(self.newline);
        }
        let mut new_line = Vec::with_capacity(raw_no_nl.len() + self.newline.len());
        new_line.extend_from_slice(raw_no_nl);
        new_line.extend_from_slice(self.newline);
        self.lines.insert(index, new_line);
    }

    fn append_section(&mut self, section: &str) -> Span {
        self.ensure_last_line_terminated();
        if let Some(last) = self.lines.last() {
            if !is_blank_line(last) {
                self.lines.push(self.newline.to_vec());
            }
        }
        let mut header = Vec::with_capacity(section.len() + 4);
        header.push(b'[');
        header.extend_from_slice(section.as_bytes());
        header.push(b']');
        header.extend_from_slice(self.newline);
        self.lines.push(header);
        let len = self.lines.len();
        Span {
            name: Some(section.to_string()),
            start: len - 1,
            end: len,
        }
    }

    pub fn has_section(&self, section: &str) -> bool {
        !self.matching(Some(section)).is_empty()
    }

    pub fn line_of(&self, section: Option<&str>, key: &str) -> Option<Vec<u8>> {
        let mut found: Option<Vec<u8>> = None;
        for span in self.matching(section) {
            for line in &self.lines[span.body_start()..span.end] {
                if key_of(line) == Some(key.as_bytes()) {
                    found = Some(strip_line_ending(line).to_vec());
                }
            }
        }
        found
    }

    pub fn get(&self, section: Option<&str>, key: &str) -> Option<String> {
        let line = self.line_of(section, key)?;
        let val = value_of_line(&line)?;
        Some(String::from_utf8_lossy(&val).into_owned())
    }

    pub fn set(&mut self, section: Option<&str>, key: &str, value: &str) {
        let raw = format!("{key}={value}");
        let val_bytes = value.as_bytes();
        self.put_with(section, key, raw.as_bytes(), |line| {
            value_of_line(line).as_deref() == Some(val_bytes)
        });
    }

    pub fn put_line(&mut self, section: Option<&str>, key: &str, raw_no_nl: &[u8]) {
        self.put_with(section, key, raw_no_nl, |line| {
            strip_line_ending(line) == raw_no_nl
        });
    }

    fn put_with<F>(&mut self, section: Option<&str>, key: &str, raw_no_nl: &[u8], same: F)
    where
        F: Fn(&[u8]) -> bool,
    {
        let spans = self.matching(section);
        let mut found = false;
        for span in &spans {
            for idx in span.body_start()..span.end {
                let is_match = key_of(&self.lines[idx]) == Some(key.as_bytes());
                if !is_match {
                    continue;
                }
                found = true;
                if !same(&self.lines[idx]) {
                    let le = line_ending(&self.lines[idx]);
                    let mut updated = Vec::with_capacity(raw_no_nl.len() + le.len());
                    updated.extend_from_slice(raw_no_nl);
                    updated.extend_from_slice(le);
                    self.lines[idx] = updated;
                }
            }
        }
        if found {
            return;
        }
        let span = match spans.into_iter().last() {
            Some(s) => s,
            None => self.append_section(section.expect("None root span always exists")),
        };
        let mut insert_at = span.body_start();
        for idx in span.body_start()..span.end {
            if !is_blank_line(&self.lines[idx]) {
                insert_at = idx + 1;
            }
        }
        self.insert_line(insert_at, raw_no_nl);
    }

    pub fn remove(&mut self, section: Option<&str>, key: &str) {
        let spans = self.matching(section);
        for span in spans.into_iter().rev() {
            for idx in (span.body_start()..span.end).rev() {
                if key_of(&self.lines[idx]) == Some(key.as_bytes()) {
                    self.lines.remove(idx);
                }
            }
        }
    }

    pub fn drop_if_empty(&mut self, section: &str) {
        let spans = self.matching(Some(section));
        for span in spans.into_iter().rev() {
            let has_non_blank = self.lines[span.body_start()..span.end]
                .iter()
                .any(|l| !is_blank_line(l));
            if !has_non_blank {
                self.lines.drain(span.start..span.end);
            }
        }
    }

    pub fn groups<F>(&self, wanted: F) -> Vec<(String, Vec<Vec<u8>>)>
    where
        F: Fn(&str) -> bool,
    {
        let mut result = Vec::new();
        for span in self.spans() {
            let Some(name) = span.name else {
                continue;
            };
            if !wanted(&name) {
                continue;
            }
            let mut body: Vec<Vec<u8>> = self.lines[span.start + 1..span.end]
                .iter()
                .map(|l| strip_line_ending(l).to_vec())
                .collect();
            while body.last().is_some_and(|l| is_blank_line(l)) {
                body.pop();
            }
            result.push((name, body));
        }
        result
    }

    pub fn replace_groups<F>(&mut self, wanted: F, groups: &[(String, Vec<Vec<u8>>)])
    where
        F: Fn(&str) -> bool,
    {
        let targets: Vec<Span> = self
            .spans()
            .into_iter()
            .filter(|s| s.name.as_deref().is_some_and(&wanted))
            .collect();

        let mut block: Vec<Vec<u8>> = Vec::new();
        for (name, body) in groups {
            let mut h = Vec::with_capacity(name.len() + 4);
            h.push(b'[');
            h.extend_from_slice(name.as_bytes());
            h.push(b']');
            h.extend_from_slice(self.newline);
            block.push(h);
            for line in body {
                let mut row = Vec::with_capacity(line.len() + self.newline.len());
                row.extend_from_slice(line);
                row.extend_from_slice(self.newline);
                block.push(row);
            }
            block.push(self.newline.to_vec());
        }

        if !targets.is_empty() {
            let insert_at = targets[0].start;
            for span in targets.into_iter().rev() {
                self.lines.drain(span.start..span.end);
            }
            if insert_at > 0 && line_ending(&self.lines[insert_at - 1]).is_empty() {
                self.lines[insert_at - 1].extend_from_slice(self.newline);
            }
            self.lines.splice(insert_at..insert_at, block);
        } else if !block.is_empty() {
            self.ensure_last_line_terminated();
            if let Some(last) = self.lines.last() {
                if !is_blank_line(last) {
                    self.lines.push(self.newline.to_vec());
                }
            }
            self.lines.extend(block);
        }
    }
}

#[derive(Debug, Clone)]
pub struct Skip(pub String);

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Skip {}

pub fn read_ini(path: &Path) -> Result<IniText, Skip> {
    let data = fs::read(path).map_err(|e| Skip(e.to_string()))?;
    if data.contains(&0) {
        return Err(Skip("NUL を含むので設定ファイルとして読めない".to_string()));
    }
    Ok(IniText::from_bytes(&data))
}

fn path_writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(cstr) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(cstr.as_ptr(), libc::W_OK) == 0 }
}

pub fn writable_target(path: &Path) -> Result<PathBuf, Skip> {
    let target = fs::canonicalize(path).map_err(|e| Skip(e.to_string()))?;
    let _ = fs::metadata(&target).map_err(|e| Skip(e.to_string()))?;
    if !path_writable(&target) {
        return Err(Skip("書き込みできない (読み取り専用)".to_string()));
    }
    Ok(target)
}

pub fn replace_bytes(target: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| "missing parent".to_string())?;
    let base = target
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let short: String = base.chars().take(64).collect();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();

    let mut attempt = 0u32;
    let tmp_path = loop {
        let candidate = parent.join(format!(".{short}.{pid}.{nonce}.{attempt}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(mut file) => {
                let write_res = (|| -> Result<(), String> {
                    file.write_all(data).map_err(|e| e.to_string())?;
                    file.flush().map_err(|e| e.to_string())?;
                    file.sync_all().map_err(|e| e.to_string())?;
                    Ok(())
                })();
                if let Err(err) = write_res {
                    let _ = fs::remove_file(&candidate);
                    return Err(err);
                }
                break candidate;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 64 => {
                attempt += 1;
            }
            Err(e) => return Err(e.to_string()),
        }
    };

    if let Err(err) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.to_string());
    }
    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.to_string());
    }
    Ok(())
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), Skip> {
    let target = writable_target(path)?;
    let meta = fs::metadata(&target).map_err(|e| Skip(e.to_string()))?;
    let mode = meta.permissions().mode() & 0o7777;
    replace_bytes(&target, data, mode).map_err(Skip)
}

pub fn open_ini(path: &Path) -> Result<Option<IniText>, Skip> {
    let lmeta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => {
            // Broken symlink still existed for is_symlink check
            if lmeta.file_type().is_symlink() {
                return read_ini(path).map(Some);
            }
            return Ok(None);
        }
    };
    if meta.len() == 0 && !path_writable(path) {
        // Empty read-only bind mount target created by Flatpak xdg-config overrides
        return Ok(None);
    }
    read_ini(path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_comments_crlf_duplicates_and_non_utf8_bytes() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"; comment with raw bytes: \xff\xfe\r\n");
        raw.extend_from_slice(b"Theme = \"old\"\r\n");
        raw.extend_from_slice(b"Theme=older\r\n\r\n");
        raw.extend_from_slice(b"[Settings]\r\n");
        raw.extend_from_slice(b"# keep me\r\n");
        raw.extend_from_slice(b"gtk-theme-name=WhiteSur-Dark\r\n");
        raw.extend_from_slice(b"Vertical Candidate List=True\r\n");

        let mut ini = IniText::from_bytes(&raw);
        ini.set(None, "Theme", "ringo-glass-light");
        ini.set(Some("Settings"), "gtk-theme-name", "Ringo-Light");
        ini.set(Some("NewSection"), "Key", "Val");

        let out = ini.to_bytes();
        assert!(out.windows(2).any(|w| w == b"\r\n"));
        assert!(out.windows(4).any(|w| w == b"\xff\xfe\r\n"));
        assert_eq!(ini.get(None, "Theme").as_deref(), Some("ringo-glass-light"));
        assert_eq!(
            ini.get(Some("Settings"), "Vertical Candidate List").as_deref(),
            Some("True")
        );
        assert_eq!(ini.get(Some("NewSection"), "Key").as_deref(), Some("Val"));
    }

    #[test]
    fn rejects_nul_byte() {
        let td = tempfile::tempdir().unwrap();
        let p = td.path().join("bad.conf");
        fs::write(&p, b"[General]\nKey=Val\x00\n").unwrap();
        assert!(read_ini(&p).is_err());
    }
}
