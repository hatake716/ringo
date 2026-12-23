//! Native Rust replacement for Ringo's Python test suites and runtime runner.

pub mod accent_assets;
pub mod accent_runtime;
pub mod appearance_apply;
pub mod dock_panel_runtime;
pub mod gtk4_settings_ini;
pub mod gtk_palette;
pub mod gtk_source_compat;
pub mod normalize_app_icons;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum TestOutcome {
    Pass,
    Skip(String),
}

pub type TestResult = Result<TestOutcome, String>;

#[macro_export]
macro_rules! vskip {
    ($($arg:tt)*) => {
        return Ok($crate::verify::TestOutcome::Skip(format!($($arg)*)))
    };
}

#[macro_export]
macro_rules! vfail {
    ($($arg:tt)*) => {
        return Err(format!($($arg)*))
    };
}

#[macro_export]
macro_rules! vassert {
    ($cond:expr) => {
        if !$cond {
            return Err(format!("assertion failed: {}", stringify!($cond)));
        }
    };
    ($cond:expr, $($arg:tt)*) => {
        if !$cond {
            return Err(format!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! vassert_eq {
    ($left:expr, $right:expr) => {
        match (&$left, &$right) {
            (l, r) if *l == *r => {}
            (l, r) => {
                return Err(format!(
                    "assertion failed: {} == {}\n  left:  {l:?}\n  right: {r:?}",
                    stringify!($left),
                    stringify!($right)
                ));
            }
        }
    };
    ($left:expr, $right:expr, $($arg:tt)*) => {
        match (&$left, &$right) {
            (l, r) if *l == *r => {}
            (l, r) => {
                return Err(format!(
                    "{}\n  left:  {l:?}\n  right: {r:?}",
                    format!($($arg)*)
                ));
            }
        }
    };
}

#[macro_export]
macro_rules! vassert_ne {
    ($left:expr, $right:expr) => {
        match (&$left, &$right) {
            (l, r) if *l != *r => {}
            (l, _r) => {
                return Err(format!(
                    "assertion failed: {} != {}\n  value: {l:?}",
                    stringify!($left),
                    stringify!($right)
                ));
            }
        }
    };
    ($left:expr, $right:expr, $($arg:tt)*) => {
        match (&$left, &$right) {
            (l, r) if *l != *r => {}
            (l, r) => {
                return Err(format!("{}\n  value: {l:?}", format!($($arg)*)));
            }
        }
    };
}

pub struct Suite {
    name: &'static str,
    passed: usize,
    skipped: usize,
    failed: usize,
}

impl Suite {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            passed: 0,
            skipped: 0,
            failed: 0,
        }
    }

    pub fn run<F>(&mut self, test_name: &str, f: F)
    where
        F: FnOnce() -> TestResult,
    {
        match f() {
            Ok(TestOutcome::Pass) => {
                self.passed += 1;
                println!("PASS: {}::{}", self.name, test_name);
            }
            Ok(TestOutcome::Skip(reason)) => {
                self.skipped += 1;
                println!("SKIP: {}::{} ({reason})", self.name, test_name);
            }
            Err(msg) => {
                self.failed += 1;
                eprintln!("FAIL: {}::{} — {msg}", self.name, test_name);
            }
        }
    }

    pub fn finish(self) -> i32 {
        println!(
            "{}: {} passed, {} skipped, {} failed",
            self.name, self.passed, self.skipped, self.failed
        );
        if self.failed == 0 { 0 } else { 1 }
    }
}

/// RAII temporary directory (avoids depending on `tempfile` outside dev-dependencies).
pub struct ScopedTempDir {
    path: PathBuf,
}

impl ScopedTempDir {
    pub fn new(prefix: &str) -> Result<Self, String> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("{prefix}{pid}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("create_dir {}: {e}", candidate.display())),
            }
        }
        Err("could not allocate unique temp directory".to_string())
    }

    pub fn new_in(parent: &Path, prefix: &str) -> Result<Self, String> {
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!("{prefix}{pid}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("create_dir {}: {e}", candidate.display())),
            }
        }
        Err("could not allocate unique temp directory".to_string())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScopedTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Multi-call mock dispatcher for `gsettings`, `systemctl`, and `gdbus`.
/// When `ringo-verify` is symlinked under one of those names, it runs in mock
/// mode instead of parsing test runner subcommands.
pub fn maybe_run_mock_argv0() -> Option<i32> {
    let argv0 = std::env::args_os().next()?;
    let base = Path::new(&argv0).file_name()?.to_string_lossy();
    if !matches!(base.as_ref(), "gsettings" | "systemctl" | "gdbus") {
        return None;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = std::env::var("FAKE_MOCK_MODE").unwrap_or_else(|_| "appearance".to_string());

    let code = match mode.as_str() {
        "appearance" => run_mock_appearance(&base, &args),
        "accent" => run_mock_accent(&base, &args),
        "matugen_gs" => run_mock_matugen_gs(&base, &args),
        _ => {
            eprintln!("unknown FAKE_MOCK_MODE: {mode}");
            2
        }
    };
    Some(code)
}

fn append_json_line(path: &str, items: &[String]) {
    if path.is_empty() {
        return;
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        if let Ok(line) = serde_json::to_string(items) {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn run_mock_appearance(name: &str, args: &[String]) -> i32 {
    if let Ok(log) = std::env::var("FAKE_LOG") {
        let mut entry = Vec::with_capacity(args.len() + 1);
        entry.push(name.to_string());
        entry.extend(args.iter().cloned());
        append_json_line(&log, &entry);
    }
    match name {
        "gsettings" => {
            if std::env::var("FAKE_GSETTINGS_FAIL").is_ok_and(|v| !v.is_empty()) {
                eprintln!("No such schema \u{201c}org.gnome.desktop.interface\u{201d}");
                return 1;
            }
            let cs = std::env::var("FAKE_COLOR_SCHEME").unwrap_or_else(|_| "default".to_string());
            println!("'{cs}'");
        }
        "gdbus" => {
            if args.iter().any(|a| a == "org.freedesktop.DBus.NameHasOwner") {
                let owner = std::env::var("FAKE_FCITX_OWNER").unwrap_or_else(|_| "true".to_string());
                println!("({owner},)");
            } else {
                println!("()");
            }
        }
        "systemctl" => {}
        _ => {}
    }
    0
}

fn run_mock_accent(name: &str, args: &[String]) -> i32 {
    if let Ok(log) = std::env::var("FAKE_LOG") {
        append_json_line(&log, args);
    }
    match name {
        "gsettings" => {
            let icon_file = std::env::var("FAKE_ICON_FILE").unwrap_or_else(|_| "/dev/null".to_string());
            if args.len() >= 4 && args[0] == "set" && args[2] == "icon-theme" {
                let _ = fs::write(&icon_file, &args[3]);
                return 0;
            }
            if args.len() >= 3 && args[0] == "get" && args[2] == "icon-theme" {
                let val = fs::read_to_string(&icon_file)
                    .ok()
                    .unwrap_or_else(|| "Ringo-Icons-Light".to_string());
                println!("\"{val}\"");
            } else {
                let joined = args.join(" ");
                if joined.contains("accent-color") {
                    let accent = std::env::var("FAKE_ACCENT").unwrap_or_else(|_| "blue".to_string());
                    println!("\"{accent}\"");
                } else if joined.contains("color-scheme") {
                    println!("\"prefer-light\"");
                } else {
                    println!("\"\"");
                }
            }
        }
        "gdbus" => {
            let joined = args.join(" ");
            if joined.contains("NameHasOwner") {
                let owner = std::env::var("FAKE_OWNER").unwrap_or_else(|_| "true".to_string());
                if owner == "true" {
                    println!("(true,)");
                } else {
                    println!("(false,)");
                }
            } else {
                println!("()");
            }
        }
        "systemctl" => {}
        _ => {}
    }
    0
}

fn run_mock_matugen_gs(name: &str, args: &[String]) -> i32 {
    match name {
        "gsettings" => {
            let sf = match std::env::var("FAKE_GS_FILE") {
                Ok(p) => PathBuf::from(p),
                Err(_) => return 1,
            };
            let raw_text = fs::read_to_string(&sf).unwrap_or_else(|_| "{}".to_string());
            let mut data: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&raw_text).unwrap_or_default();
            let mut raw = args;
            if raw.len() >= 2 && raw[0] == "--schemadir" {
                raw = &raw[2..];
            }
            if raw.len() >= 3 && raw[0] == "get" {
                let k = format!("{} {}", raw[1], raw[2]);
                let v = data
                    .get(&k)
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                println!("'{v}'");
            } else if raw.len() >= 4 && raw[0] == "set" {
                let k = format!("{} {}", raw[1], raw[2]);
                data.insert(k, serde_json::Value::String(raw[3].clone()));
                if let Ok(out) = serde_json::to_string(&data) {
                    let _ = fs::write(&sf, out);
                }
            }
        }
        "gdbus" | "systemctl" => {
            println!("(false,)");
        }
        _ => {}
    }
    0
}

/// Ordered INI parser matching Python's
/// `configparser.RawConfigParser(interpolation=None, strict=False, delimiters=("=",))`
/// with `optionxform = str`.
#[derive(Debug, Clone, Default)]
pub struct RawIni {
    order: Vec<String>,
    sections: BTreeMap<String, (Vec<String>, BTreeMap<String, String>)>,
}

impl RawIni {
    pub fn parse(text: &str) -> Self {
        let mut ini = Self::default();
        let mut current: Option<String> = None;
        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r');
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('[') {
                if let Some(end) = rest.rfind(']') {
                    let sec = rest[..end].to_string();
                    ini.ensure_section(&sec);
                    current = Some(sec);
                    continue;
                }
            }
            if let Some(eq) = line.find('=') {
                if let Some(ref sec) = current {
                    let key = line[..eq].trim().to_string();
                    let val = line[eq + 1..].trim().to_string();
                    ini.set(sec, &key, &val);
                }
            }
        }
        ini
    }

    pub fn parse_with_toplevel(text: &str) -> Self {
        Self::parse(&format!("[TopLevel]\n{text}"))
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Ok(Self::parse(&text))
    }

    pub fn from_file_with_toplevel(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Ok(Self::parse_with_toplevel(&text))
    }

    fn ensure_section(&mut self, section: &str) {
        if !self.sections.contains_key(section) {
            self.order.push(section.to_string());
            self.sections
                .insert(section.to_string(), (Vec::new(), BTreeMap::new()));
        }
    }

    pub fn has_section(&self, section: &str) -> bool {
        self.sections.contains_key(section)
    }

    pub fn sections(&self) -> &[String] {
        &self.order
    }

    pub fn options(&self, section: &str) -> Vec<&str> {
        self.sections
            .get(section)
            .map(|(keys, _)| keys.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    pub fn items(&self, section: &str) -> Vec<(&str, &str)> {
        self.sections
            .get(section)
            .map(|(keys, map)| {
                keys.iter()
                    .filter_map(|k| map.get(k).map(|v| (k.as_str(), v.as_str())))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.sections
            .get(section)
            .and_then(|(_, map)| map.get(key))
            .map(String::as_str)
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        self.ensure_section(section);
        let (keys, map) = self.sections.get_mut(section).unwrap();
        if !map.contains_key(key) {
            keys.push(key.to_string());
        }
        map.insert(key.to_string(), value.to_string());
    }

    pub fn remove_option(&mut self, section: &str, key: &str) -> bool {
        if let Some((keys, map)) = self.sections.get_mut(section) {
            if map.remove(key).is_some() {
                keys.retain(|k| k != key);
                return true;
            }
        }
        false
    }

    pub fn to_string_no_spaces(&self) -> String {
        let mut out = String::new();
        for (idx, sec) in self.order.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push('[');
            out.push_str(sec);
            out.push_str("]\n");
            if let Some((keys, map)) = self.sections.get(sec) {
                for k in keys {
                    if let Some(v) = map.get(k) {
                        out.push_str(k);
                        out.push('=');
                        out.push_str(v);
                        out.push('\n');
                    }
                }
            }
        }
        out
    }

    pub fn to_string_without_toplevel(&self) -> String {
        let s = self.to_string_no_spaces();
        s.strip_prefix("[TopLevel]\n").unwrap_or(&s).to_string()
    }
}

pub fn which(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            if let Ok(meta) = fs::metadata(&candidate) {
                if meta.permissions().mode() & 0o111 != 0 {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub fn find_binary(env_var: &str, fallback_name: &str) -> Option<PathBuf> {
    if let Ok(val) = std::env::var(env_var) {
        if !val.is_empty() {
            return Some(PathBuf::from(val));
        }
    }
    which(fallback_name)
}

pub fn run_cmd_capture(cmd: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new(cmd)
        .args(args)
        .output()
        .map_err(|e| format!("spawn {}: {e}", cmd.display()))
}

pub fn light_rgb(n: (u8, u8, u8)) -> (u8, u8, u8) {
    let f = |c: u8| ((c as f64) * 0.72 + 255.0 * 0.28).round_ties_even() as u8;
    (f(n.0), f(n.1), f(n.2))
}

pub fn readable_rgb(n: (u8, u8, u8), mode: &str) -> (u8, u8, u8) {
    if mode == "light" {
        let f = |c: u8| ((c as f64) * 0.60).round_ties_even() as u8;
        (f(n.0), f(n.1), f(n.2))
    } else {
        let f = |c: u8| ((c as f64) * 0.65 + 255.0 * 0.35).round_ties_even() as u8;
        (f(n.0), f(n.1), f(n.2))
    }
}

pub fn hex_to_rgb(s: &str) -> Result<(u8, u8, u8), String> {
    let h = s.strip_prefix('#').unwrap_or(s);
    if h.len() != 6 {
        return Err(format!("invalid hex color: {s:?}"));
    }
    let r = u8::from_str_radix(&h[0..2], 16).map_err(|e| format!("invalid hex {s:?}: {e}"))?;
    let g = u8::from_str_radix(&h[2..4], 16).map_err(|e| format!("invalid hex {s:?}: {e}"))?;
    let b = u8::from_str_radix(&h[4..6], 16).map_err(|e| format!("invalid hex {s:?}: {e}"))?;
    Ok((r, g, b))
}

pub fn rgb_to_hex(c: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

pub fn srgb_channel(c: u8) -> f64 {
    let v = c as f64 / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn luminance(c: (u8, u8, u8)) -> f64 {
    0.2126 * srgb_channel(c.0) + 0.7152 * srgb_channel(c.1) + 0.0722 * srgb_channel(c.2)
}

pub fn wcag_contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub fn percent_encode_all(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn file_uri(path: &Path) -> String {
    let s = path.to_string_lossy();
    let mut out = String::from("file://");
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapEntry {
    Dir,
    Link(PathBuf),
    File {
        bytes: Vec<u8>,
        ino: u64,
        mtime_ns: i128,
        mode: u32,
    },
}

pub fn snapshot_dir(top: &Path) -> BTreeMap<String, SnapEntry> {
    fn walk(top: &Path, dir: &Path, out: &mut BTreeMap<String, SnapEntry>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
        entries.sort();
        for p in entries {
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            let rel = match p.strip_prefix(top) {
                Ok(r) => r.to_string_lossy().into_owned(),
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&p).unwrap_or_default();
                out.insert(rel, SnapEntry::Link(target));
            } else if meta.is_file() {
                let bytes = fs::read(&p).unwrap_or_default();
                let mtime_ns = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
                out.insert(
                    rel,
                    SnapEntry::File {
                        bytes,
                        ino: meta.ino(),
                        mtime_ns,
                        mode: meta.mode() & 0o777,
                    },
                );
            } else if meta.is_dir() {
                out.insert(rel, SnapEntry::Dir);
                walk(top, &p, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(top, top, &mut out);
    out
}

pub fn contents_dir(top: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(top: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.filter_map(|x| x.ok()) {
            let p = e.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_file() {
                if let Ok(rel) = p.strip_prefix(top) {
                    if let Ok(bytes) = fs::read(&p) {
                        out.insert(rel.to_string_lossy().into_owned(), bytes);
                    }
                }
            } else if meta.is_dir() {
                walk(top, &p, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(top, top, &mut out);
    out
}

pub fn copy_dir_deref(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("create_dir_all {}: {e}", dst.display()))?;
    let rd = fs::read_dir(src).map_err(|e| format!("read_dir {}: {e}", src.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("read_dir entry: {e}"))?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        let meta = fs::metadata(&sp).map_err(|e| format!("stat {}: {e}", sp.display()))?;
        if meta.is_dir() {
            copy_dir_deref(&sp, &dp)?;
        } else {
            fs::copy(&sp, &dp)
                .map_err(|e| format!("copy {} -> {}: {e}", sp.display(), dp.display()))?;
        }
    }
    Ok(())
}

pub fn walk_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
        entries.sort();
        for p in entries {
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if meta.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

pub fn write_file_mkdir(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn link_mock_bins(bin_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(bin_dir)
        .map_err(|e| format!("create_dir_all {}: {e}", bin_dir.display()))?;
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    for name in ["gsettings", "systemctl", "gdbus"] {
        let dst = bin_dir.join(name);
        let _ = fs::remove_file(&dst);
        std::os::unix::fs::symlink(&exe, &dst)
            .map_err(|e| format!("symlink {} -> {}: {e}", exe.display(), dst.display()))?;
    }
    Ok(())
}

pub const NATIVE_ACCENTS: &[(&str, (u8, u8, u8))] = &[
    ("blue", (0x35, 0x84, 0xe4)),
    ("purple", (0x91, 0x41, 0xac)),
    ("pink", (0xd5, 0x61, 0x99)),
    ("red", (0xe6, 0x2d, 0x42)),
    ("orange", (0xed, 0x5b, 0x00)),
    ("yellow", (0xc8, 0x88, 0x00)),
    ("green", (0x3a, 0x94, 0x4a)),
    ("teal", (0x21, 0x90, 0xa4)),
    ("slate", (0x6f, 0x83, 0x96)),
];

pub fn native_rgb(name: &str) -> (u8, u8, u8) {
    NATIVE_ACCENTS
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, v)| *v)
        .expect("unknown native accent")
}
