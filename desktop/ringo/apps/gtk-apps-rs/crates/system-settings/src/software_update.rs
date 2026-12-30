//! Software Update (`ソフトウェアアップデート`) panel for Ringo System Settings.
//!
//! Provides a unified 3-item UI across all host modes (`ThinClient`, `DevRepo`,
//! `LegacyFullCopy`):
//! 1. System Update (recommended): mode-aware OS + Flatpak update -> `nixos-rebuild switch`
//! 2. Flatpak (user & system apps)
//! 3. Rollback (`nixos-rebuild switch --rollback`)
//!
//! While running, displays a determinate progress seek bar (0%..100%) and a live
//! terminal console view streaming the raw command output via a Linux PTY.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use serde_json::Value;

use crate::helpers;

const DEFAULT_NIXOS_DIR: &str = "/etc/nixos";
const ACTIVE_SP_CONFIG_PATH: &str = "/etc/ringo/sp-mode-active.json";
const SUDO_BIN: &str = "/run/wrappers/bin/sudo";
const NIX_BIN: &str = "/run/current-system/sw/bin/nix";
const NIXOS_REBUILD_BIN: &str = "/run/current-system/sw/bin/nixos-rebuild";
const FLATPAK_BIN: &str = "/run/current-system/sw/bin/flatpak";
const PACKAGE_UPDATE_BIN: &str = "/run/current-system/sw/bin/package-update";
const PYTHON3_BIN: &str = "/run/current-system/sw/bin/python3";
const KERNEL_OSRELEASE_PATH: &str = "/proc/sys/kernel/osrelease";
const NEXT_BOOT_MODULES_DIR: &str = "/nix/var/nix/profiles/system/kernel-modules/lib/modules";

const MAX_TERMINAL_LINES: i32 = 4000;

/// Sensitive password wrapper that scrubs its backing buffer on drop.
struct SecretPassword {
    bytes: Vec<u8>,
}

impl SecretPassword {
    fn new(raw: String) -> Self {
        Self {
            bytes: raw.into_bytes(),
        }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes).unwrap_or("")
    }
}

impl Drop for SecretPassword {
    fn drop(&mut self) {
        for b in &mut self.bytes {
            // SAFETY: `b` points to a valid mutable byte owned exclusively by `self`.
            unsafe {
                std::ptr::write_volatile(b, 0);
            }
        }
        self.bytes.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostMode {
    DevRepo,
    ThinClient,
    LegacyFullCopy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateTarget {
    SystemUpdate,
    Flatpak,
    Rollback,
}

impl UpdateTarget {
    pub const ALL: &'static [UpdateTarget] = &[
        UpdateTarget::SystemUpdate,
        UpdateTarget::Flatpak,
        UpdateTarget::Rollback,
    ];

    fn for_mode(_mode: HostMode) -> &'static [UpdateTarget] {
        Self::ALL
    }

    pub fn title(self) -> &'static str {
        match self {
            UpdateTarget::SystemUpdate => "システムアップデート（推奨）",
            UpdateTarget::Flatpak => "Flatpak",
            UpdateTarget::Rollback => "前の世代へ戻す（ロールバック）",
        }
    }

    fn subtitle_for_mode(self, mode: HostMode) -> &'static str {
        match self {
            UpdateTarget::SystemUpdate => match mode {
                HostMode::ThinClient => {
                    "検証済み Ringo (stable) チャネル・Flatpak アプリを一括更新し、ビルド成功後に安全に nixos-rebuild switch まで反映"
                }
                HostMode::DevRepo => {
                    "Ringo v4 カーネル同期・nixpkgs・home-manager・Ringo独自パッケージ・Flatpak アプリを一括更新し、ビルド成功後に安全に nixos-rebuild switch まで反映"
                }
                HostMode::LegacyFullCopy => {
                    "GitHub (hatake716/ringo) の最新構成・Ringo独自パッケージ・Flatpak アプリを一括更新し、ビルド成功後に安全に nixos-rebuild switch まで反映"
                }
            },
            UpdateTarget::Flatpak => "user / system の Flatpak アプリを最新へ更新",
            UpdateTarget::Rollback => {
                "アップデート後に不具合がある場合は、直前の正常な NixOS システム世代へ即座に戻します"
            }
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            UpdateTarget::SystemUpdate => "emblem-synchronizing-symbolic",
            UpdateTarget::Flatpak => "system-software-install-symbolic",
            UpdateTarget::Rollback => "edit-undo-symbolic",
        }
    }

    pub fn button_label(self) -> &'static str {
        match self {
            UpdateTarget::SystemUpdate => "システムを更新",
            UpdateTarget::Flatpak => "アップデート",
            UpdateTarget::Rollback => "ロールバック",
        }
    }

    pub fn is_primary(self) -> bool {
        matches!(self, UpdateTarget::SystemUpdate)
    }

    pub fn is_destructive(self) -> bool {
        matches!(self, UpdateTarget::Rollback)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SystemSummary {
    nixos_dir: PathBuf,
    host_mode: HostMode,
    flake_target: String,
    profile_label: String,
    nixpkgs_label: String,
    kernel_label: String,
    ringo_packages_label: String,
}

fn parse_kernel_source_label(raw: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let version = val.get("version")?.as_str()?.trim();
    let local_version = val.get("localVersion")?.as_str()?.trim();
    if version.is_empty() || local_version.is_empty() {
        return None;
    }
    Some(format!("{version}{local_version}"))
}

fn format_kernel_summary(
    running: Option<&str>,
    next_boot: Option<&str>,
    configured: Option<&str>,
) -> String {
    let run = running.map(str::trim).filter(|s| !s.is_empty());
    let next = next_boot.map(str::trim).filter(|s| !s.is_empty());
    let cfg = configured.map(str::trim).filter(|s| !s.is_empty());

    match (run, next, cfg) {
        (Some(r), Some(n), Some(c)) if r == n && n == c => r.to_string(),
        (Some(r), Some(n), Some(c)) if r != n && n == c => {
            format!("稼働中 {r} → 次回起動 {n}")
        }
        (Some(r), Some(n), Some(c)) if r != n => {
            format!("稼働中 {r} → 次回起動 {n}（構成 {c}）")
        }
        (Some(r), _, Some(c)) if r != c => {
            format!("稼働中 {r}（構成 {c}）")
        }
        (Some(r), Some(n), None) if r != n => {
            format!("稼働中 {r} → 次回起動 {n}")
        }
        (Some(r), _, _) => r.to_string(),
        (None, Some(n), Some(c)) if n != c => format!("次回起動 {n}（構成 {c}）"),
        (None, Some(n), _) => n.to_string(),
        (None, None, Some(c)) => format!("構成 {c}"),
        (None, None, None) => "不明".to_string(),
    }
}

fn read_next_boot_kernel_version(modules_dir: &Path) -> Option<String> {
    let mut entries: Vec<String> = std::fs::read_dir(modules_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    entries.sort();
    entries.pop()
}

fn collect_kernel_summary(dir: &Path) -> String {
    let running = std::fs::read_to_string(KERNEL_OSRELEASE_PATH).ok();
    let next_boot = read_next_boot_kernel_version(Path::new(NEXT_BOOT_MODULES_DIR));
    let configured = std::fs::read_to_string(dir.join("pkgs/linux-ringo/source.json"))
        .ok()
        .as_deref()
        .and_then(parse_kernel_source_label);
    format_kernel_summary(
        running.as_deref(),
        next_boot.as_deref(),
        configured.as_deref(),
    )
}

fn nixos_dir() -> PathBuf {
    std::env::var_os("RINGO_NIXOS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_NIXOS_DIR))
}

fn resolve_executable(preferred: &str, fallback: &str) -> String {
    if Path::new(preferred).is_file() {
        preferred.to_string()
    } else {
        fallback.to_string()
    }
}

fn resolve_flake_target_from_json(
    overrides_raw: Option<&str>,
    active_raw: Option<&str>,
) -> (&'static str, &'static str) {
    for raw in [overrides_raw, active_raw].into_iter().flatten() {
        if let Ok(val) = serde_json::from_str::<Value>(raw) {
            if let Some(enabled) = val.get("spModeEnabled").and_then(Value::as_bool) {
                return if enabled {
                    ("#ringo-sp", "SPモード (#ringo-sp)")
                } else {
                    ("#ringo", "標準 8 GB (#ringo)")
                };
            }
        }
    }
    ("#nixos", "既定構成 (#nixos)")
}

fn parse_flake_lock_summary(raw: &str) -> Option<(String, Option<i64>)> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let locked = val.get("nodes")?.get("nixpkgs")?.get("locked")?;
    let rev = locked.get("rev")?.as_str()?;
    let short_rev: String = rev.chars().take(7).collect();
    let last_modified = locked.get("lastModified").and_then(Value::as_i64);
    Some((short_rev, last_modified))
}

fn format_unix_date(ts: i64) -> Option<String> {
    let dt = glib::DateTime::from_unix_local(ts).ok()?;
    dt.format("%Y-%m-%d").ok().map(|s| s.to_string())
}

fn parse_ringo_upstream_short_rev(raw: Option<&str>) -> Option<String> {
    let val: Value = serde_json::from_str(raw?).ok()?;
    let rev = val.get("rev")?.as_str()?.trim();
    if rev.len() < 7 {
        return None;
    }
    Some(rev.chars().take(7).collect())
}

fn parse_ringo_packages_summary(
    update_config_raw: Option<&str>,
    sources_raw: Option<&str>,
    upstream_raw: Option<&str>,
) -> String {
    let total_pkgs = update_config_raw
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("packages").and_then(Value::as_object).map(|m| m.len()))
        .unwrap_or(0);

    let tracked: BTreeMap<String, String> = sources_raw
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|obj| {
            obj.into_iter()
                .filter_map(|(name, entry)| {
                    let ver = entry.get("version").and_then(Value::as_str)?.to_string();
                    Some((name, ver))
                })
                .collect()
        })
        .unwrap_or_default();

    let rev_prefix = parse_ringo_upstream_short_rev(upstream_raw)
        .map(|short| format!("ringo@{short} · "))
        .unwrap_or_default();

    if total_pkgs == 0 && tracked.is_empty() {
        return "情報なし".to_string();
    }
    if tracked.is_empty() {
        return format!("{rev_prefix}登録 {total_pkgs} 件（自動更新対象なし）");
    }
    let preview: Vec<String> = tracked
        .iter()
        .take(3)
        .map(|(name, ver)| format!("{name} {ver}"))
        .collect();
    let suffix = if tracked.len() > 3 {
        format!(" 他 {} 件", tracked.len() - 3)
    } else {
        String::new()
    };
    format!(
        "{rev_prefix}全 {total_pkgs} 件 / 自動更新 {} 件（{}{suffix}）",
        tracked.len(),
        preview.join(", ")
    )
}

fn format_non_thin_channel_label(
    host_mode: HostMode,
    update_config_raw: Option<&str>,
    sources_raw: Option<&str>,
    upstream_raw: Option<&str>,
) -> String {
    let base = parse_ringo_packages_summary(update_config_raw, sources_raw, upstream_raw);
    if host_mode == HostMode::DevRepo && base != "情報なし" && !base.starts_with("ringo@") {
        format!("開発元 · {base}")
    } else {
        base
    }
}

fn detect_host_mode(dir: &Path) -> HostMode {
    if dir.join("public-sync/sync.py").is_file() {
        return HostMode::DevRepo;
    }
    if let Ok(lock_raw) = std::fs::read_to_string(dir.join("flake.lock")) {
        if let Ok(val) = serde_json::from_str::<Value>(&lock_raw) {
            if val.get("nodes").and_then(|n| n.get("ringo")).is_some() {
                return HostMode::ThinClient;
            }
        }
    }
    if let Ok(flake_raw) = std::fs::read_to_string(dir.join("flake.nix")) {
        if flake_raw.contains("ringo.lib.mkHost") || flake_raw.contains("inputs.ringo") {
            return HostMode::ThinClient;
        }
    }
    HostMode::LegacyFullCopy
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ThinClientLockSummary {
    ringo_label: String,
    nixpkgs_label: String,
}

fn parse_thin_client_lock_summary(raw: &str) -> Option<ThinClientLockSummary> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let nodes = val.get("nodes")?.as_object()?;
    let root_name = val.get("root").and_then(Value::as_str).unwrap_or("root");
    let ringo_key = nodes
        .get(root_name)
        .and_then(|r| r.get("inputs"))
        .and_then(|i| i.get("ringo"))
        .and_then(Value::as_str)
        .unwrap_or("ringo");
    let ringo_node = nodes.get(ringo_key)?;
    let channel = ringo_node
        .get("original")
        .and_then(|o| o.get("ref"))
        .and_then(Value::as_str)
        .unwrap_or("stable");

    let ringo_locked = ringo_node.get("locked");
    let ringo_type = ringo_locked
        .and_then(|l| l.get("type"))
        .and_then(Value::as_str);
    let ringo_label = if ringo_type == Some("path") {
        format!("{channel} · ISO 初期版（未更新）")
    } else if let Some(rev) = ringo_locked.and_then(|l| l.get("rev")).and_then(Value::as_str) {
        let short: String = rev.chars().take(7).collect();
        let ts = ringo_locked
            .and_then(|l| l.get("lastModified"))
            .and_then(Value::as_i64)
            .filter(|&t| t > 100_000_000);
        match ts.and_then(format_unix_date) {
            Some(date) => format!("{channel} · {date} ({short})"),
            None => format!("{channel} · {short}"),
        }
    } else {
        channel.to_string()
    };

    let nixpkgs_key = ringo_node
        .get("inputs")
        .and_then(|i| i.get("nixpkgs"))
        .and_then(Value::as_str)
        .unwrap_or("nixpkgs");
    let nixpkgs_locked = nodes.get(nixpkgs_key).and_then(|n| n.get("locked"));
    let nixpkgs_type = nixpkgs_locked
        .and_then(|l| l.get("type"))
        .and_then(Value::as_str);
    let nixpkgs_label = if nixpkgs_type == Some("path") {
        "ISO 同梱版（初回アップデートで最新同期）".to_string()
    } else if let Some(rev) = nixpkgs_locked
        .and_then(|l| l.get("rev"))
        .and_then(Value::as_str)
    {
        let short: String = rev.chars().take(7).collect();
        let ts = nixpkgs_locked
            .and_then(|l| l.get("lastModified"))
            .and_then(Value::as_i64)
            .filter(|&t| t > 100_000_000);
        match ts.and_then(format_unix_date) {
            Some(date) => format!("{date} ({short})"),
            None => short,
        }
    } else {
        "不明".to_string()
    };

    Some(ThinClientLockSummary {
        ringo_label,
        nixpkgs_label,
    })
}

fn format_flake_lock_diff(old_raw: &str, new_raw: &str) -> Vec<String> {
    let Ok(old_val) = serde_json::from_str::<Value>(old_raw) else {
        return Vec::new();
    };
    let Ok(new_val) = serde_json::from_str::<Value>(new_raw) else {
        return Vec::new();
    };

    let resolve_node_rev = |val: &Value, key: &str| -> Option<String> {
        let nodes = val.get("nodes")?.as_object()?;
        let root_name = val.get("root").and_then(Value::as_str).unwrap_or("root");
        let root_inputs = nodes.get(root_name).and_then(|r| r.get("inputs"));
        let ringo_key = root_inputs
            .and_then(|i| i.get("ringo"))
            .and_then(Value::as_str)
            .unwrap_or("ringo");
        let ringo_inputs = nodes.get(ringo_key).and_then(|r| r.get("inputs"));

        let target_key = if key == "ringo" {
            root_inputs
                .and_then(|i| i.get("ringo"))
                .and_then(Value::as_str)
                .unwrap_or("ringo")
        } else {
            ringo_inputs
                .and_then(|i| i.get(key))
                .and_then(Value::as_str)
                .or_else(|| root_inputs.and_then(|i| i.get(key)).and_then(Value::as_str))
                .unwrap_or(key)
        };

        let locked = nodes.get(target_key)?.get("locked")?;
        if locked.get("type").and_then(Value::as_str) == Some("path") {
            return Some("ISO初期版".to_string());
        }
        let rev = locked.get("rev")?.as_str()?;
        Some(rev.chars().take(12).collect())
    };

    let mut diffs = Vec::new();
    for key in ["ringo", "nixpkgs", "nixpkgs-kernel", "home-manager"] {
        let old_rev = resolve_node_rev(&old_val, key);
        let new_rev = resolve_node_rev(&new_val, key);
        if let (Some(o), Some(n)) = (old_rev, new_rev) {
            if o != n {
                diffs.push(format!("{key}: {o} → {n}"));
            }
        }
    }
    diffs
}

fn collect_system_summary() -> SystemSummary {
    let dir = nixos_dir();
    let host_mode = detect_host_mode(&dir);
    let overrides_raw = std::fs::read_to_string(dir.join("sp-mode-overrides.json")).ok();
    let active_raw = std::fs::read_to_string(ACTIVE_SP_CONFIG_PATH).ok();
    let (flake_target, profile_label) =
        resolve_flake_target_from_json(overrides_raw.as_deref(), active_raw.as_deref());

    let lock_raw = std::fs::read_to_string(dir.join("flake.lock")).ok();
    let kernel_label = collect_kernel_summary(&dir);
    if host_mode == HostMode::ThinClient {
        let thin_sum = lock_raw.as_deref().and_then(parse_thin_client_lock_summary);
        let nixpkgs_label = thin_sum
            .as_ref()
            .map(|s| s.nixpkgs_label.clone())
            .unwrap_or_else(|| "不明".to_string());
        let ringo_packages_label = thin_sum
            .map(|s| s.ringo_label)
            .unwrap_or_else(|| "stable (inputs.ringo)".to_string());
        return SystemSummary {
            nixos_dir: dir,
            host_mode,
            flake_target: flake_target.to_string(),
            profile_label: profile_label.to_string(),
            nixpkgs_label,
            kernel_label,
            ringo_packages_label,
        };
    }

    let nixpkgs_label = lock_raw
        .as_deref()
        .and_then(parse_flake_lock_summary)
        .map(|(rev, ts)| match ts.and_then(format_unix_date) {
            Some(date) => format!("{date} ({rev})"),
            None => rev,
        })
        .unwrap_or_else(|| "不明".to_string());

    let cfg_raw = std::fs::read_to_string(dir.join("pkgs/update-config.json")).ok();
    let src_raw = std::fs::read_to_string(dir.join("pkgs/sources.json")).ok();
    let upstream_raw = std::fs::read_to_string(dir.join(".ringo-upstream.json")).ok();
    let ringo_packages_label = format_non_thin_channel_label(
        host_mode,
        cfg_raw.as_deref(),
        src_raw.as_deref(),
        upstream_raw.as_deref(),
    );

    SystemSummary {
        nixos_dir: dir,
        host_mode,
        flake_target: flake_target.to_string(),
        profile_label: profile_label.to_string(),
        nixpkgs_label,
        kernel_label,
        ringo_packages_label,
    }
}

// ============================================================================
// Streaming UTF-8 decoder & ANSI terminal parser
// ============================================================================

#[derive(Default)]
struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

impl Utf8StreamDecoder {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&self.pending[..valid_up_to]) {
                            out.push_str(valid);
                        }
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            out.push('\u{FFFD}');
                            self.pending.drain(..valid_up_to + invalid_len);
                        }
                        None => {
                            self.pending.drain(..valid_up_to);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn flush(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let s = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        s
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AnsiStyle {
    fg: Option<u8>, // 0..=15 standard + bright ANSI colors
    bold: bool,
    dim: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TerminalEvent {
    Append { text: String, style: AnsiStyle },
    Newline,
    CarriageReturn,
    ClearCurrentLine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AnsiParseState {
    Normal,
    Esc,
    Csi(Vec<u8>),
    Osc { saw_esc: bool },
}

struct AnsiStreamParser {
    state: AnsiParseState,
    style: AnsiStyle,
}

impl AnsiStreamParser {
    fn new() -> Self {
        Self {
            state: AnsiParseState::Normal,
            style: AnsiStyle::default(),
        }
    }

    fn feed(&mut self, text: &str) -> Vec<TerminalEvent> {
        let mut events = Vec::new();
        let mut buf = String::new();
        let mut buf_style = self.style;

        let flush_buf = |buf: &mut String, style: AnsiStyle, events: &mut Vec<TerminalEvent>| {
            if !buf.is_empty() {
                events.push(TerminalEvent::Append {
                    text: std::mem::take(buf),
                    style,
                });
            }
        };

        for ch in text.chars() {
            match &mut self.state {
                AnsiParseState::Normal => match ch {
                    '\x1b' => {
                        flush_buf(&mut buf, buf_style, &mut events);
                        self.state = AnsiParseState::Esc;
                    }
                    '\r' => {
                        flush_buf(&mut buf, buf_style, &mut events);
                        events.push(TerminalEvent::CarriageReturn);
                    }
                    '\n' => {
                        flush_buf(&mut buf, buf_style, &mut events);
                        events.push(TerminalEvent::Newline);
                    }
                    '\x08' => {
                        // Backspace: drop last buffered char if present.
                        buf.pop();
                    }
                    c if c.is_control() && c != '\t' => {}
                    c => {
                        if buf.is_empty() {
                            buf_style = self.style;
                        } else if buf_style != self.style {
                            flush_buf(&mut buf, buf_style, &mut events);
                            buf_style = self.style;
                        }
                        buf.push(c);
                    }
                },
                AnsiParseState::Esc => match ch {
                    '[' => {
                        self.state = AnsiParseState::Csi(Vec::new());
                    }
                    ']' => {
                        self.state = AnsiParseState::Osc { saw_esc: false };
                    }
                    '(' | ')' | '*' | '+' => {
                        // Charset designation; ignore the next byte safely by returning to Normal.
                        self.state = AnsiParseState::Normal;
                    }
                    _ => {
                        self.state = AnsiParseState::Normal;
                    }
                },
                AnsiParseState::Csi(params) => {
                    if ch.is_ascii() {
                        let b = ch as u8;
                        if (0x40..=0x7E).contains(&b) {
                            let raw = std::mem::take(params);
                            self.state = AnsiParseState::Normal;
                            self.apply_csi(&raw, b, &mut events);
                        } else if params.len() < 64 {
                            params.push(b);
                        }
                    } else {
                        self.state = AnsiParseState::Normal;
                    }
                }
                AnsiParseState::Osc { saw_esc } => {
                    if ch == '\x07' {
                        self.state = AnsiParseState::Normal;
                    } else if *saw_esc && ch == '\\' {
                        self.state = AnsiParseState::Normal;
                    } else {
                        *saw_esc = ch == '\x1b';
                    }
                }
            }
        }
        flush_buf(&mut buf, buf_style, &mut events);
        events
    }

    fn apply_csi(&mut self, params: &[u8], final_byte: u8, events: &mut Vec<TerminalEvent>) {
        let param_str = std::str::from_utf8(params).unwrap_or("");
        match final_byte {
            b'm' => {
                if param_str.is_empty() {
                    self.style = AnsiStyle::default();
                    return;
                }
                let nums: Vec<u32> = param_str
                    .split(';')
                    .map(|p| p.parse::<u32>().unwrap_or(0))
                    .collect();
                let mut i = 0;
                while i < nums.len() {
                    match nums[i] {
                        0 => self.style = AnsiStyle::default(),
                        1 => self.style.bold = true,
                        2 => self.style.dim = true,
                        22 => {
                            self.style.bold = false;
                            self.style.dim = false;
                        }
                        30..=37 => self.style.fg = Some((nums[i] - 30) as u8),
                        39 => self.style.fg = None,
                        90..=97 => self.style.fg = Some((nums[i] - 90 + 8) as u8),
                        38 | 48 => {
                            // Extended color: 38;5;N or 38;2;R;G;B
                            if i + 1 < nums.len() && nums[i + 1] == 5 {
                                i += 2;
                            } else if i + 1 < nums.len() && nums[i + 1] == 2 {
                                i += 4;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
            }
            b'K' => {
                // Erase in line (EL): 0 = cursor to end, 2 = whole line.
                let mode = param_str.parse::<u32>().unwrap_or(0);
                if mode == 2 || mode == 0 {
                    events.push(TerminalEvent::ClearCurrentLine);
                }
            }
            b'G' => {
                // Cursor Horizontal Absolute: move to column 1 -> treat as CR.
                let col = param_str.parse::<u32>().unwrap_or(1);
                if col <= 1 {
                    events.push(TerminalEvent::CarriageReturn);
                }
            }
            _ => {}
        }
    }
}

fn push_plain_events(parser: &mut AnsiStreamParser, out: &mut String, text: &str) {
    for ev in parser.feed(text) {
        match ev {
            TerminalEvent::Append { text, .. } => out.push_str(&text),
            TerminalEvent::Newline | TerminalEvent::CarriageReturn => out.push('\n'),
            TerminalEvent::ClearCurrentLine => {}
        }
    }
}

/// Strip ANSI escapes and return plain printable text for progress/line parsing.
fn strip_ansi(text: &str) -> String {
    let mut parser = AnsiStreamParser::new();
    let mut out = String::new();
    push_plain_events(&mut parser, &mut out, text);
    out
}

// ============================================================================
// Progress estimation engine
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhaseKind {
    Flatpak,
    KernelSync,
    NixFlakeUpdate,
    RingoSync,
    PackageUpdate,
    NixosRebuild,
}

#[derive(Clone, Debug)]
struct ProgressTracker {
    phase_start: f64,
    phase_end: f64,
    phase_kind: PhaseKind,
    overall: f64,
    phase_sub: f64,
    expected_builds: Option<u64>,
    expected_fetches: Option<u64>,
    seen_builds: u64,
    seen_fetches: u64,
    line_ticks: u64,
}

impl ProgressTracker {
    fn new() -> Self {
        Self {
            phase_start: 0.0,
            phase_end: 0.05,
            phase_kind: PhaseKind::Flatpak,
            overall: 0.0,
            phase_sub: 0.0,
            expected_builds: None,
            expected_fetches: None,
            seen_builds: 0,
            seen_fetches: 0,
            line_ticks: 0,
        }
    }

    fn begin_phase(&mut self, start: f64, end: f64, kind: PhaseKind) -> f64 {
        self.phase_start = start.clamp(0.0, 1.0);
        self.phase_end = end.clamp(self.phase_start, 1.0);
        self.phase_kind = kind;
        self.phase_sub = 0.0;
        self.expected_builds = None;
        self.expected_fetches = None;
        self.seen_builds = 0;
        self.seen_fetches = 0;
        self.line_ticks = 0;
        self.overall = self.overall.max(self.phase_start);
        self.overall
    }

    fn finish_phase(&mut self) -> f64 {
        self.phase_sub = 1.0;
        self.overall = self.overall.max(self.phase_end);
        self.overall
    }

    fn complete(&mut self) -> f64 {
        self.overall = 1.0;
        1.0
    }

    fn feed_line(&mut self, raw_line: &str) -> f64 {
        let line = raw_line.trim();
        if line.is_empty() {
            return self.overall;
        }
        self.line_ticks += 1;

        let candidate = match self.phase_kind {
            PhaseKind::Flatpak => self.estimate_flatpak(line),
            PhaseKind::KernelSync => self.estimate_kernel_sync(line),
            PhaseKind::NixFlakeUpdate => self.estimate_flake_update(line),
            PhaseKind::RingoSync => self.estimate_ringo_sync(line),
            PhaseKind::PackageUpdate => self.estimate_package_update(line),
            PhaseKind::NixosRebuild => self.estimate_nixos_rebuild(line),
        };

        if let Some(sub) = candidate {
            self.phase_sub = self.phase_sub.max(sub.clamp(0.0, 0.99));
        } else {
            // Gently nudge progress on activity so the bar never looks frozen during long steps.
            let cap = match self.phase_kind {
                PhaseKind::NixosRebuild => 0.84,
                _ => 0.90,
            };
            let step = if self.phase_sub < 0.3 { 0.008 } else { 0.002 };
            if self.phase_sub < cap {
                self.phase_sub = (self.phase_sub + step).min(cap);
            }
        }

        let mapped = self.phase_start + (self.phase_end - self.phase_start) * self.phase_sub;
        self.overall = self.overall.max(mapped.clamp(0.0, 0.995));
        self.overall
    }

    fn estimate_flatpak(&self, line: &str) -> Option<f64> {
        let lower = line.to_ascii_lowercase();
        if lower.contains("nothing to do") || lower.contains("updates complete") {
            return Some(0.98);
        }
        if let Some(pct) = extract_percentage(line) {
            return Some((f64::from(pct.min(100)) / 100.0).clamp(0.05, 0.98));
        }
        if lower.starts_with("looking for updates") {
            return Some(0.10);
        }
        if lower.starts_with("updating ") {
            return Some((self.phase_sub + 0.08).min(0.92));
        }
        None
    }

    fn estimate_kernel_sync(&self, line: &str) -> Option<f64> {
        if line.contains("最新です")
            || line.contains("同期しました")
            || line.contains("スキップしました")
        {
            return Some(0.96);
        }
        None
    }

    fn estimate_flake_update(&self, line: &str) -> Option<f64> {
        let lower = line.to_ascii_lowercase();
        if lower.contains("updated input 'nixpkgs'") {
            return Some(0.55);
        }
        if lower.contains("updated input 'home-manager'") {
            return Some(0.88);
        }
        if lower.contains("fetching") || lower.contains("downloading") {
            return Some((self.phase_sub + 0.06).min(0.75));
        }
        if lower.contains("evaluating") || lower.contains("updating lock file") {
            return Some((self.phase_sub + 0.12).min(0.85));
        }
        None
    }

    fn estimate_ringo_sync(&self, line: &str) -> Option<f64> {
        if line.contains("同期完了")
            || line.contains("既に最新です")
            || line.contains("スキップしました")
        {
            return Some(0.96);
        }
        if line.contains("更新対象:") || line.contains("git add -N") {
            return Some(0.85);
        }
        None
    }

    fn estimate_package_update(&self, line: &str) -> Option<f64> {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("validated ") {
            return Some(0.25);
        }
        if lower.starts_with("updated:") || lower.starts_with("no source-lock changes") {
            return Some(0.95);
        }
        if lower.ends_with("(current)") || lower.ends_with("(older)") || lower.ends_with("(update)") {
            return Some((self.phase_sub + 0.25).clamp(0.45, 0.70));
        }
        if lower.contains("prefetch") || lower.contains("downloading") {
            return Some((self.phase_sub + 0.15).min(0.85));
        }
        None
    }

    fn estimate_nixos_rebuild(&mut self, line: &str) -> Option<f64> {
        let lower = line.to_ascii_lowercase();

        if lower.contains("done. the new configuration") || lower.contains("finished switching") {
            return Some(0.99);
        }
        if lower.contains("starting the following units")
            || lower.contains("restarting the following units")
            || lower.contains("reloading user units")
            || lower.contains("reloading the following units")
        {
            return Some(0.94);
        }
        if lower.contains("setting up /etc") || lower.contains("updating systemd-boot") || lower.contains("installing the boot loader") {
            return Some(0.90);
        }
        if lower.contains("activating the configuration") {
            return Some(0.85);
        }
        if lower.contains("building the system configuration") {
            return Some(0.06);
        }

        // Parse "these N derivations will be built:"
        if let Some(n) = extract_count_between(&lower, "these ", " derivation") {
            self.expected_builds = Some(n.max(1));
            return Some(0.14);
        }
        if lower.contains("this derivation will be built") {
            self.expected_builds = Some(1);
            return Some(0.14);
        }

        // Parse "these N paths will be fetched"
        if let Some(n) = extract_count_between(&lower, "these ", " path") {
            self.expected_fetches = Some(n.max(1));
            return Some(0.14);
        }
        if lower.contains("this path will be fetched") {
            self.expected_fetches = Some(1);
            return Some(0.14);
        }

        // Parse Nix 2.x TTY status line: e.g. "[3/12 built, 5/20 copied (120.5/400.0 MiB)]"
        if let Some(ratio) = parse_nix_bracket_ratio(line) {
            return Some(0.15 + 0.67 * ratio);
        }

        if lower.starts_with("copying path ") || lower.starts_with("fetching path ") {
            self.seen_fetches += 1;
            let denom = self.expected_fetches.unwrap_or(self.seen_fetches.max(10));
            let frac = (self.seen_fetches as f64 / denom as f64).clamp(0.0, 1.0);
            let upper = if self.expected_builds.unwrap_or(0) > 0 {
                0.45
            } else {
                0.78
            };
            return Some(0.15 + (upper - 0.15) * frac);
        }

        if lower.starts_with("building '/nix/store/") || lower.starts_with("building /nix/store/") {
            self.seen_builds += 1;
            let denom = self.expected_builds.unwrap_or(self.seen_builds.max(8));
            let frac = (self.seen_builds as f64 / denom as f64).clamp(0.0, 1.0);
            let base = if self.expected_fetches.unwrap_or(0) > 0 {
                0.45
            } else {
                0.18
            };
            return Some(base + (0.82 - base) * frac);
        }

        if let Some(pct) = extract_percentage(line) {
            let frac = f64::from(pct.min(100)) / 100.0;
            return Some(0.12 + 0.70 * frac);
        }

        None
    }
}

fn extract_percentage(line: &str) -> Option<u32> {
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'%' && idx > 0 {
            let mut start = idx;
            while start > 0 && bytes[start - 1].is_ascii_digit() {
                start -= 1;
            }
            if start < idx && idx - start <= 3 {
                if let Ok(val) = line[start..idx].parse::<u32>() {
                    if val <= 100 {
                        return Some(val);
                    }
                }
            }
        }
    }
    None
}

fn extract_count_between(haystack: &str, prefix: &str, suffix: &str) -> Option<u64> {
    let start = haystack.find(prefix)? + prefix.len();
    let rest = &haystack[start..];
    let end = rest.find(suffix)?;
    rest[..end].trim().parse::<u64>().ok()
}

fn parse_nix_bracket_ratio(line: &str) -> Option<f64> {
    let open = line.find('[')?;
    let close = line[open..].find(']')? + open;
    let inner = &line[open + 1..close];
    if !inner.contains("built") && !inner.contains("copied") && !inner.contains("downloaded") {
        return None;
    }

    let mut done_sum: u64 = 0;
    let mut total_sum: u64 = 0;
    for part in inner.split(',') {
        let p = part.trim();
        let is_counter = p.contains("built") || p.contains("copied") || p.contains("downloaded");
        if !is_counter {
            continue;
        }
        let first_tok = p.split_whitespace().next()?;
        let nums: Vec<u64> = first_tok
            .split('/')
            .filter_map(|t| t.parse::<u64>().ok())
            .collect();
        match nums.as_slice() {
            // Format: done/total or running/done/total
            [done, total] if *total > 0 => {
                done_sum += (*done).min(*total);
                total_sum += *total;
            }
            [_running, done, total] if *total > 0 => {
                done_sum += (*done).min(*total);
                total_sum += *total;
            }
            _ => {}
        }
    }

    if total_sum > 0 {
        Some((done_sum as f64 / total_sum as f64).clamp(0.0, 1.0))
    } else {
        None
    }
}

/// Extract the last `/nix/store/...` output path printed by `nix build --print-out-paths`.
fn extract_built_store_path(output: &str) -> Option<String> {
    output
        .split(['\n', '\r'])
        .rev()
        .map(str::trim)
        .find(|line| {
            line.starts_with("/nix/store/")
                && !line.ends_with(".drv")
                && !line.contains(char::is_whitespace)
                && line.len() > "/nix/store/".len() + 33
        })
        .map(str::to_string)
}

fn looks_like_network_error(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "could not resolve host",
        "temporary failure in name resolution",
        "failed to lookup address",
        "name or service not known",
        "network is unreachable",
        "no route to host",
        "connection refused",
        "connection timed out",
        "error sending request",
        "dns error",
        "unable to download",
        "could not download",
        "could not connect to server",
        "failed to connect",
        "host unreachable",
        "unable to access 'https://",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

fn format_step_error(base_msg: String, output: &str) -> String {
    if looks_like_network_error(output) {
        format!("{base_msg}\nWi-Fi や有線 LAN などのネットワーク接続を確認してから再実行してください。")
    } else {
        base_msg
    }
}

/// Returns true when `package-update sync-ringo` skipped overwriting because this
/// checkout is the upstream development repository (`public-sync/` detected).
fn sync_ringo_skipped_dev_repo(output: &str) -> bool {
    output.contains("開発元リポジトリ")
}

/// Parse `package-update check` stdout lines (`<name>: <cur> -> <cand> (<status>)`)
/// and return package names whose status is `"update"`.
fn parse_package_update_check_output(output: &str) -> Vec<String> {
    let mut names = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            continue;
        }
        if rest.trim().ends_with("(update)") {
            names.push(name.to_string());
        }
    }
    names
}

// ============================================================================
// Linux PTY command execution
// ============================================================================

struct PtyPair {
    master: Option<File>,
    slave_fd: RawFd,
}

impl PtyPair {
    fn open(rows: u16, cols: u16) -> io::Result<Self> {
        unsafe {
            let master_fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            if master_fd < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::grantpt(master_fd) != 0 {
                let err = io::Error::last_os_error();
                libc::close(master_fd);
                return Err(err);
            }
            if libc::unlockpt(master_fd) != 0 {
                let err = io::Error::last_os_error();
                libc::close(master_fd);
                return Err(err);
            }

            let mut name_buf = [0i8; 256];
            if libc::ptsname_r(master_fd, name_buf.as_mut_ptr(), name_buf.len()) != 0 {
                let err = io::Error::last_os_error();
                libc::close(master_fd);
                return Err(err);
            }

            let slave_fd = libc::open(name_buf.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            if slave_fd < 0 {
                let err = io::Error::last_os_error();
                libc::close(master_fd);
                return Err(err);
            }

            let ws = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let _ = libc::ioctl(master_fd, libc::TIOCSWINSZ, &ws);

            // Disable slave echo and ONLCR so output is clean and stdin is never echoed.
            let mut termios: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(slave_fd, &mut termios) == 0 {
                termios.c_lflag &= !libc::ECHO;
                termios.c_oflag &= !libc::ONLCR;
                let _ = libc::tcsetattr(slave_fd, libc::TCSANOW, &termios);
            }

            let _ = CStr::from_ptr(name_buf.as_ptr());

            Ok(Self {
                master: Some(File::from_raw_fd(master_fd)),
                slave_fd,
            })
        }
    }

    fn dup_slave_stdio(&self) -> io::Result<(Stdio, Stdio)> {
        unsafe {
            let out_fd = libc::fcntl(self.slave_fd, libc::F_DUPFD_CLOEXEC, 0);
            if out_fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let err_fd = libc::fcntl(self.slave_fd, libc::F_DUPFD_CLOEXEC, 0);
            if err_fd < 0 {
                let err = io::Error::last_os_error();
                libc::close(out_fd);
                return Err(err);
            }
            Ok((Stdio::from_raw_fd(out_fd), Stdio::from_raw_fd(err_fd)))
        }
    }

    fn close_slave(mut self) -> File {
        if self.slave_fd >= 0 {
            unsafe {
                libc::close(self.slave_fd);
            }
            self.slave_fd = -1;
        }
        self.master.take().expect("pty master already taken")
    }
}

impl Drop for PtyPair {
    fn drop(&mut self) {
        if self.slave_fd >= 0 {
            unsafe {
                libc::close(self.slave_fd);
            }
            self.slave_fd = -1;
        }
    }
}

struct CmdRunOutput {
    exit_code: i32,
    plain_output: String,
}

#[allow(clippy::too_many_arguments)]
fn run_command_in_pty<F>(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    stdin_payload: Option<&str>,
    clear_xdg_state: bool,
    cancel: &Arc<AtomicBool>,
    active_pid: &Arc<Mutex<Option<i32>>>,
    mut on_chunk: F,
) -> Result<CmdRunOutput, String>
where
    F: FnMut(&[u8]) + Send + 'static,
{
    if cancel.load(Ordering::Relaxed) {
        return Err("ユーザーにより中止されました。".to_string());
    }

    let pty = PtyPair::open(32, 108)
        .map_err(|e| format!("擬似端末 (PTY) の作成に失敗しました: {e}"))?;
    let (stdout_stdio, stderr_stdio) = pty
        .dup_slave_stdio()
        .map_err(|e| format!("PTY ファイル記述子の複製に失敗しました: {e}"))?;

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdout(stdout_stdio)
        .stderr(stderr_stdio)
        .stdin(if stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env("TERM", "xterm-256color")
        .env("CLICOLOR_FORCE", "1");

    if clear_xdg_state {
        cmd.env_remove("XDG_STATE_HOME");
    }

    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    // Put child into its own process group so cancellation can signal the entire tree.
    unsafe {
        cmd.pre_exec(|| {
            let _ = libc::setpgid(0, 0);
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{program} を起動できませんでした: {e}"))?;

    // CRITICAL: Drop `cmd` immediately so its owned stdout/stderr PTY slave FDs
    // are closed in the parent process. Otherwise the PTY master never observes
    // EOF/EIO after the child exits and `reader_handle.join()` deadlocks forever.
    drop(cmd);
    let mut master = pty.close_slave();

    let pid = child.id() as i32;
    if let Ok(mut slot) = active_pid.lock() {
        *slot = Some(pid);
    }

    if let Some(payload) = stdin_payload {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(payload.as_bytes());
            let _ = stdin.write_all(b"\n");
            let _ = stdin.flush();
            // Explicitly drop stdin so `sudo -S` receives EOF promptly.
            drop(stdin);
        }
    }

    let child_exited = Arc::new(AtomicBool::new(false));
    let reader_exited = Arc::clone(&child_exited);
    let reader_handle = std::thread::spawn(move || {
        let mut decoder = Utf8StreamDecoder::default();
        let mut ansi_parser = AnsiStreamParser::new();
        let mut collected = String::new();
        let mut buf = [0u8; 4096];
        let master_fd = master.as_raw_fd();
        let mut idle_polls_after_exit = 0u32;

        loop {
            let mut pfd = libc::pollfd {
                fd: master_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 25) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if rc == 0 {
                if reader_exited.load(Ordering::Acquire) {
                    idle_polls_after_exit += 1;
                    if idle_polls_after_exit >= 2 {
                        break;
                    }
                }
                continue;
            }

            if (pfd.revents & libc::POLLIN) != 0 {
                idle_polls_after_exit = 0;
                match master.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let slice = &buf[..n];
                        on_chunk(slice);
                        let decoded = decoder.push(slice);
                        push_plain_events(&mut ansi_parser, &mut collected, &decoded);
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if err.raw_os_error() == Some(libc::EIO) => {
                        // Normal EOF condition on Linux PTY master when slave closes.
                        break;
                    }
                    Err(_) => break,
                }
            } else if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                break;
            }
        }
        let rem = decoder.flush();
        if !rem.is_empty() {
            push_plain_events(&mut ansi_parser, &mut collected, &rem);
        }
        collected
    });

    let mut sent_term = false;
    let mut term_at: Option<Instant> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    if !sent_term {
                        sent_term = true;
                        term_at = Some(Instant::now());
                        unsafe {
                            let _ = libc::kill(-pid, libc::SIGTERM);
                            let _ = libc::kill(pid, libc::SIGTERM);
                        }
                    } else if term_at.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                        unsafe {
                            let _ = libc::kill(-pid, libc::SIGKILL);
                            let _ = libc::kill(pid, libc::SIGKILL);
                        }
                        let _ = child.kill();
                    }
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                child_exited.store(true, Ordering::Release);
                if let Ok(mut slot) = active_pid.lock() {
                    *slot = None;
                }
                let _ = reader_handle.join();
                return Err(format!("プロセス待機エラー: {e}"));
            }
        }
    };

    child_exited.store(true, Ordering::Release);
    if let Ok(mut slot) = active_pid.lock() {
        *slot = None;
    }

    let plain_output = reader_handle.join().unwrap_or_default();

    if cancel.load(Ordering::Relaxed) {
        return Err("ユーザーにより中止されました。".to_string());
    }

    Ok(CmdRunOutput {
        exit_code: status.code().unwrap_or(1),
        plain_output,
    })
}

fn check_sudo_nopasswd() -> bool {
    let sudo = resolve_executable(SUDO_BIN, "sudo");
    Command::new(sudo)
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn verify_sudo_password(password: &str) -> Result<(), String> {
    let sudo = resolve_executable(SUDO_BIN, "sudo");
    let mut child = Command::new(&sudo)
        .args(["-k", "-S", "-p", "", "-v"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{sudo} を起動できませんでした: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(password.as_bytes());
        let _ = stdin.write_all(b"\n");
        let _ = stdin.flush();
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("認証結果の確認に失敗しました: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        Err("パスワードが正しくありません。もう一度入力してください。".to_string())
    }
}

// ============================================================================
// Worker orchestration (4 update workflows -> nixos-rebuild switch)
// ============================================================================

enum WorkerEvent {
    Phase { label: String, fraction: f64 },
    Output { bytes: Vec<u8>, fraction: f64 },
    Line { text: String },
    Finished { ok: bool, summary: String },
}

struct JobContext {
    nixos_dir: PathBuf,
    host_mode: HostMode,
    flake_target: String,
    password: Option<SecretPassword>,
    cancel: Arc<AtomicBool>,
    active_pid: Arc<Mutex<Option<i32>>>,
    tx: mpsc::Sender<WorkerEvent>,
    tracker: Arc<Mutex<ProgressTracker>>,
    resolved_pkg_upd: Mutex<Option<(String, bool, bool)>>,
}

struct StageDirGuard {
    path: PathBuf,
}

impl StageDirGuard {
    fn create(prefix: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("一時ステージングディレクトリの作成に失敗しました: {e}"))?;
        Ok(Self { path: dir })
    }
}

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn available_disk_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

fn format_gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn format_mib(bytes: u64) -> String {
    format!("{:.0} MiB", bytes as f64 / (1024.0 * 1024.0))
}

fn copy_host_flake_for_staging(src: &Path, dst: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("ステージ作成失敗 ({}): {e}", dst.display()))?;
    let rd = std::fs::read_dir(src)
        .map_err(|e| format!("ホスト設定ディレクトリを読み取れません ({}): {e}", src.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("ディレクトリ走査エラー: {e}"))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | "__pycache__" | "result"
        ) || name_str.starts_with("result-")
            || name_str.starts_with(".ringo-")
            || name_str.ends_with(".backup")
            || name_str.ends_with('~')
        {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let meta = std::fs::symlink_metadata(&src_path)
            .map_err(|e| format!("メタデータ取得失敗 ({}): {e}", src_path.display()))?;
        let ftype = meta.file_type();
        if ftype.is_symlink() {
            if let Ok(target) = std::fs::read_link(&src_path) {
                let resolved = if target.is_absolute() {
                    target
                } else {
                    src_path.parent().unwrap_or(src).join(target)
                };
                if resolved.is_dir() {
                    copy_host_flake_for_staging(&resolved, &dst_path)?;
                } else if resolved.is_file() {
                    std::fs::copy(&resolved, &dst_path)
                        .map_err(|e| format!("コピー失敗 ({}): {e}", resolved.display()))?;
                    let _ = std::fs::set_permissions(&dst_path, std::fs::Permissions::from_mode(0o644));
                }
            }
        } else if ftype.is_dir() {
            copy_host_flake_for_staging(&src_path, &dst_path)?;
        } else if ftype.is_file() {
            std::fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("コピー失敗 ({}): {e}", src_path.display()))?;
            let mode = (meta.permissions().mode() & 0o777) | 0o600;
            let _ = std::fs::set_permissions(&dst_path, std::fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn detect_heavy_local_builds(dry_run_output: &str) -> Vec<String> {
    const HEAVY_KEYWORDS: &[&str] = &[
        "linux-ringo",
        "ringo-shell-rs",
        "system-settings-rs",
        "gtk-apps-rs",
        "ringo-files-rs",
        "ringo-terminal-rs",
        "services-rs",
        "chromium-unwrapped",
        "webkitgtk",
    ];
    // Synthetic NixOS wrappers, initrd, kernel module closures, and fish completion
    // derivations are evaluated locally on the host in milliseconds even when their
    // underlying packages are fetched from the binary cache.
    const SYNTHETIC_SUFFIXES: &[&str] = &[
        "_fish-completions",
        "-fish-completions",
        "-modules",
        "-modules-shrunk",
    ];
    const SYNTHETIC_PREFIXES: &[&str] = &["initrd-", "unit-"];
    let mut in_builds = false;
    let mut hits = Vec::new();
    for raw_line in dry_run_output.lines() {
        let line = raw_line.trim();
        let lower = line.to_ascii_lowercase();
        if lower.contains("will be built:") {
            in_builds = true;
            continue;
        }
        if in_builds && (line.is_empty() || lower.contains("will be fetched")) {
            in_builds = false;
            continue;
        }
        if in_builds && line.starts_with("/nix/store/") && line.ends_with(".drv") {
            let base = Path::new(line)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(line);
            let pkg_label = base
                .split_once('-')
                .map(|(_, rest)| rest.trim_end_matches(".drv"))
                .unwrap_or(base);
            let is_synthetic = SYNTHETIC_SUFFIXES.iter().any(|s| pkg_label.ends_with(s))
                || SYNTHETIC_PREFIXES.iter().any(|p| pkg_label.starts_with(p));
            if !is_synthetic
                && HEAVY_KEYWORDS.iter().any(|kw| pkg_label.contains(kw))
                && !hits.iter().any(|x| x == pkg_label)
            {
                hits.push(pkg_label.to_string());
            }
        }
    }
    hits
}

fn resolve_xdg_state_home() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".local/state");
    }
    PathBuf::from("/tmp")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrebuildCheckOutcome {
    Ready {
        prebuild_lock: PathBuf,
        prebuild_sources: Option<PathBuf>,
    },
    Skipped(&'static str),
}

fn read_prebuild_epoch(state_dir: &Path, pre_lock: &Path) -> Option<u64> {
    if let Ok(raw) = std::fs::read_to_string(state_dir.join("timestamp_epoch")) {
        if let Ok(epoch) = raw.trim().parse::<u64>() {
            return Some(epoch);
        }
    }
    std::fs::metadata(pre_lock)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn parse_numeric_version_key(v: &str) -> Vec<u64> {
    let mut parts = Vec::new();
    let mut cur: Option<u64> = None;
    for b in v.bytes() {
        if b.is_ascii_digit() {
            let d = (b - b'0') as u64;
            cur = Some(cur.unwrap_or(0).saturating_mul(10).saturating_add(d));
        } else if let Some(n) = cur.take() {
            parts.push(n);
        }
    }
    if let Some(n) = cur {
        parts.push(n);
    }
    parts
}

fn prebuild_sources_are_compatible(cur_path: &Path, pre_path: &Path) -> bool {
    let Ok(cur_raw) = std::fs::read_to_string(cur_path) else {
        return false;
    };
    let Ok(pre_raw) = std::fs::read_to_string(pre_path) else {
        return false;
    };
    let Ok(Value::Object(cur_map)) = serde_json::from_str::<Value>(&cur_raw) else {
        return false;
    };
    let Ok(Value::Object(pre_map)) = serde_json::from_str::<Value>(&pre_raw) else {
        return false;
    };
    if cur_map.len() != pre_map.len() || !cur_map.keys().all(|k| pre_map.contains_key(k)) {
        return false;
    }
    for (name, cur_entry) in &cur_map {
        let cur_ver = cur_entry.get("version").and_then(Value::as_str).unwrap_or("");
        let pre_ver = pre_map
            .get(name)
            .and_then(|v| v.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if parse_numeric_version_key(pre_ver) < parse_numeric_version_key(cur_ver) {
            return false;
        }
    }
    true
}

fn validate_fresh_prebuild_lock(
    nixos_dir: &Path,
    state_dir: &Path,
    now_epoch: u64,
    max_age_secs: u64,
) -> PrebuildCheckOutcome {
    if std::env::var("RINGO_FORCE_LATEST_NIXPKGS").ok().as_deref() == Some("1") {
        return PrebuildCheckOutcome::Skipped("forced-latest");
    }
    let pre_lock = state_dir.join("flake.lock");
    if !pre_lock.is_file() {
        return PrebuildCheckOutcome::Skipped("missing-lock");
    }
    let Some(ts) = read_prebuild_epoch(state_dir, &pre_lock) else {
        return PrebuildCheckOutcome::Skipped("missing-timestamp");
    };
    if now_epoch.saturating_sub(ts) > max_age_secs {
        return PrebuildCheckOutcome::Skipped("stale");
    }
    if let Ok(tl) = std::fs::read_to_string(state_dir.join("toplevel")) {
        let trimmed = tl.trim();
        if !trimmed.is_empty() && !Path::new(trimmed).exists() {
            return PrebuildCheckOutcome::Skipped("missing-toplevel");
        }
    }

    let cur_lock = nixos_dir.join("flake.lock");
    let Ok(cur_raw) = std::fs::read_to_string(&cur_lock) else {
        return PrebuildCheckOutcome::Skipped("missing-current-lock");
    };
    let Ok(pre_raw) = std::fs::read_to_string(&pre_lock) else {
        return PrebuildCheckOutcome::Skipped("unreadable-prebuild-lock");
    };
    let Ok(cur_val) = serde_json::from_str::<Value>(&cur_raw) else {
        return PrebuildCheckOutcome::Skipped("invalid-current-lock");
    };
    let Ok(pre_val) = serde_json::from_str::<Value>(&pre_raw) else {
        return PrebuildCheckOutcome::Skipped("invalid-prebuild-lock");
    };
    let Some(cur_nodes) = cur_val.get("nodes").and_then(Value::as_object) else {
        return PrebuildCheckOutcome::Skipped("invalid-current-nodes");
    };
    let Some(pre_nodes) = pre_val.get("nodes").and_then(Value::as_object) else {
        return PrebuildCheckOutcome::Skipped("invalid-prebuild-nodes");
    };
    if !pre_nodes.contains_key("nixpkgs") || !pre_nodes.contains_key("home-manager") {
        return PrebuildCheckOutcome::Skipped("missing-core-inputs");
    }

    for (name, cnode) in cur_nodes {
        let Some(c_locked) = cnode.get("locked").and_then(Value::as_object) else {
            continue;
        };
        let Some(p_locked) = pre_nodes
            .get(name)
            .and_then(|n| n.get("locked"))
            .and_then(Value::as_object)
        else {
            return PrebuildCheckOutcome::Skipped("missing-input-in-prebuild");
        };
        let c_lm = c_locked.get("lastModified").and_then(Value::as_u64).unwrap_or(0);
        let p_lm = p_locked.get("lastModified").and_then(Value::as_u64).unwrap_or(0);
        if p_lm < c_lm {
            return PrebuildCheckOutcome::Skipped("downgrade-rejected");
        }
    }

    let pre_sources_cand = state_dir.join("sources.json");
    let cur_sources = nixos_dir.join("pkgs/sources.json");
    let prebuild_sources = (pre_sources_cand.is_file()
        && cur_sources.is_file()
        && prebuild_sources_are_compatible(&cur_sources, &pre_sources_cand))
    .then_some(pre_sources_cand);

    PrebuildCheckOutcome::Ready {
        prebuild_lock: pre_lock,
        prebuild_sources,
    }
}

fn write_file_atomic_writable(src_file: &Path, dst_file: &Path) -> Result<(), String> {
    let bytes = std::fs::read(src_file)
        .map_err(|e| format!("{} の読み取りに失敗しました: {e}", src_file.display()))?;
    let parent = dst_file.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        dst_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("tmp"),
        std::process::id()
    ));
    let mut f = File::create(&tmp)
        .map_err(|e| format!("一時ファイル {} の作成に失敗しました: {e}", tmp.display()))?;
    f.write_all(&bytes)
        .map_err(|e| format!("{} の書き込みに失敗しました: {e}", tmp.display()))?;
    f.sync_all()
        .map_err(|e| format!("{} の同期に失敗しました: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dst_file)
        .map_err(|e| format!("{} の置換に失敗しました: {e}", dst_file.display()))?;
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
fn try_apply_fresh_prebuild_lock(
    nixos_dir: &Path,
    state_dir: &Path,
    now_epoch: u64,
    max_age_secs: u64,
) -> Result<Option<PathBuf>, String> {
    match validate_fresh_prebuild_lock(nixos_dir, state_dir, now_epoch, max_age_secs) {
        PrebuildCheckOutcome::Ready {
            prebuild_lock,
            prebuild_sources,
        } => {
            write_file_atomic_writable(&prebuild_lock, &nixos_dir.join("flake.lock"))?;
            if let Some(src_path) = prebuild_sources {
                let _ = write_file_atomic_writable(&src_path, &nixos_dir.join("pkgs/sources.json"));
            }
            Ok(Some(prebuild_lock))
        }
        PrebuildCheckOutcome::Skipped(_) => Ok(None),
    }
}

fn is_github_locked_ringo(lock_path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(lock_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("nodes")
        .and_then(|n| n.get("ringo"))
        .and_then(|r| r.get("locked"))
        .and_then(|l| l.get("type"))
        .and_then(Value::as_str)
        == Some("github")
}

impl JobContext {
    fn emit_line(&self, line: impl Into<String>) {
        let _ = self.tx.send(WorkerEvent::Line { text: line.into() });
    }

    fn begin_phase(&self, start: f64, end: f64, kind: PhaseKind, label: impl Into<String>) {
        let frac = self
            .tracker
            .lock()
            .map(|mut t| t.begin_phase(start, end, kind))
            .unwrap_or(start);
        let _ = self.tx.send(WorkerEvent::Phase {
            label: label.into(),
            fraction: frac,
        });
    }

    fn finish_phase(&self, label: impl Into<String>) {
        let frac = self
            .tracker
            .lock()
            .map(|mut t| t.finish_phase())
            .unwrap_or(0.0);
        let _ = self.tx.send(WorkerEvent::Phase {
            label: label.into(),
            fraction: frac,
        });
    }

    fn run_cmd(
        &self,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        as_root: bool,
    ) -> Result<CmdRunOutput, String> {
        let (actual_prog, actual_args, stdin_payload) = if as_root {
            let sudo = resolve_executable(SUDO_BIN, "sudo");
            let mut full_args = Vec::with_capacity(args.len() + 6);
            // Always set HOME=/root (-H) so root never writes root-owned state into user $HOME.
            full_args.push("-H".to_string());
            if self.password.is_some() {
                // Use `-k` so `sudo` always consumes the password line from stdin
                // and never forwards it to the child command's stdin.
                full_args.push("-k".to_string());
                full_args.push("-S".to_string());
                full_args.push("-p".to_string());
                full_args.push(String::new());
            } else {
                full_args.push("-n".to_string());
            }
            full_args.push(program.to_string());
            full_args.extend(args.iter().cloned());
            (sudo, full_args, self.password.as_ref().map(|p| p.as_str()))
        } else {
            (program.to_string(), args.to_vec(), None)
        };

        let display_cmd = if as_root {
            format!("$ sudo {program} {}", args.join(" "))
        } else {
            format!("$ {program} {}", args.join(" "))
        };
        self.emit_line(format!("\x1b[1;36m{display_cmd}\x1b[0m"));

        let tx_chunk = self.tx.clone();
        let tracker_chunk = Arc::clone(&self.tracker);
        let mut line_decoder = Utf8StreamDecoder::default();
        let mut partial_line = String::new();

        run_command_in_pty(
            &actual_prog,
            &actual_args,
            cwd,
            stdin_payload,
            as_root,
            &self.cancel,
            &self.active_pid,
            move |chunk| {
                let decoded = line_decoder.push(chunk);
                let mut latest_frac = tracker_chunk
                    .lock()
                    .map(|t| t.overall)
                    .unwrap_or(0.0);

                for ch in decoded.chars() {
                    if ch == '\n' || ch == '\r' {
                        let clean = strip_ansi(&partial_line);
                        partial_line.clear();
                        if !clean.trim().is_empty() {
                            if let Ok(mut tr) = tracker_chunk.lock() {
                                latest_frac = tr.feed_line(&clean);
                            }
                        }
                    } else {
                        partial_line.push(ch);
                    }
                }

                let _ = tx_chunk.send(WorkerEvent::Output {
                    bytes: chunk.to_vec(),
                    fraction: latest_frac,
                });
            },
        )
    }

    fn step_flatpak(&self, user_range: (f64, f64), sys_range: (f64, f64)) -> Result<(), String> {
        let flatpak = resolve_executable(FLATPAK_BIN, "flatpak");

        self.begin_phase(
            user_range.0,
            user_range.1,
            PhaseKind::Flatpak,
            "Flatpak（ユーザー）を更新中…",
        );
        self.emit_line("\n\x1b[1;34m==> Flatpak（ユーザー）を更新\x1b[0m");
        let res_user = self.run_cmd(
            &flatpak,
            &[
                "update".into(),
                "--user".into(),
                "--noninteractive".into(),
            ],
            None,
            false,
        )?;
        if res_user.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "Flatpak（ユーザー）の更新に失敗しました（終了コード: {}）",
                    res_user.exit_code
                ),
                &res_user.plain_output,
            ));
        }
        self.finish_phase("Flatpak（ユーザー）の更新完了");

        self.begin_phase(
            sys_range.0,
            sys_range.1,
            PhaseKind::Flatpak,
            "Flatpak（システム）を更新中…",
        );
        self.emit_line("\n\x1b[1;34m==> Flatpak（システム）を更新\x1b[0m");
        let res_sys = self.run_cmd(
            &flatpak,
            &[
                "update".into(),
                "--system".into(),
                "--noninteractive".into(),
            ],
            None,
            true,
        )?;
        if res_sys.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "Flatpak（システム）の更新に失敗しました（終了コード: {}）",
                    res_sys.exit_code
                ),
                &res_sys.plain_output,
            ));
        }
        self.finish_phase("Flatpak（システム）の更新完了");
        Ok(())
    }

    fn step_nixpkgs(&self, range: (f64, f64)) -> Result<Option<PathBuf>, String> {
        let mid = range.0 + (range.1 - range.0) * 0.82;
        self.begin_phase(
            range.0,
            mid,
            PhaseKind::NixFlakeUpdate,
            "nixpkgs と home-manager（flake.lock）を更新中…",
        );
        self.emit_line("\n\x1b[1;34m==> nixpkgs と home-manager を更新\x1b[0m");

        let lock_path = self.nixos_dir.join("flake.lock");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let backup_path = std::env::temp_dir().join(format!(
            "ringo-flake.lock.backup-{}-{nanos}",
            std::process::id()
        ));
        let backup = if lock_path.is_file() {
            std::fs::copy(&lock_path, &backup_path)
                .map_err(|e| format!("flake.lock のバックアップ作成に失敗しました: {e}"))?;
            self.emit_line(format!(
                "  flake.lock バックアップ: {}",
                backup_path.display()
            ));
            Some(backup_path)
        } else {
            None
        };

        let nix = resolve_executable(NIX_BIN, "nix");
        let needs_root = !is_dir_writable(&self.nixos_dir);
        let prebuild_state_dir = resolve_xdg_state_home().join("ringo/prebuild/latest");
        let now_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        const PREBUILD_MAX_AGE_SECS: u64 = 72 * 3600;
        let used_prebuild = match validate_fresh_prebuild_lock(
            &self.nixos_dir,
            &prebuild_state_dir,
            now_epoch,
            PREBUILD_MAX_AGE_SECS,
        ) {
            PrebuildCheckOutcome::Ready {
                prebuild_lock,
                prebuild_sources,
            } => {
                self.commit_staged_flake_lock(&prebuild_lock)?;
                if let Some(src_path) = prebuild_sources {
                    let dst_sources = self.nixos_dir.join("pkgs/sources.json");
                    if is_dir_writable(&self.nixos_dir.join("pkgs")) {
                        let _ = write_file_atomic_writable(&src_path, &dst_sources);
                    } else {
                        let _ = self.run_cmd(
                            "/bin/sh",
                            &[
                                "-c".into(),
                                "set -eu; tmp=\"$2.tmp.$$\"; trap 'rm -f \"$tmp\"' EXIT; cp \"$1\" \"$tmp\"; sync \"$tmp\"; chmod 0644 \"$tmp\"; mv -f \"$tmp\" \"$2\"; trap - EXIT".into(),
                                "ringo-sources-commit".into(),
                                src_path.to_string_lossy().into_owned(),
                                dst_sources.to_string_lossy().into_owned(),
                            ],
                            None,
                            true,
                        );
                    }
                }
                self.emit_line(
                    "\x1b[32m  週次先行ビルド (ringo-weekly-prebuild) の検証済みロックを再利用します（新規 nix flake update をスキップ）。\x1b[0m",
                );
                true
            }
            PrebuildCheckOutcome::Skipped(_) => false,
        };

        if !used_prebuild {
            let res = self.run_cmd(
                &nix,
                &[
                    "flake".into(),
                    "update".into(),
                    "nixpkgs".into(),
                    "home-manager".into(),
                ],
                Some(&self.nixos_dir),
                needs_root,
            )?;
            if res.exit_code != 0 {
                if let Some(ref bp) = backup {
                    self.emit_line(format!(
                        "\x1b[33mバックアップは保持されています: {}\x1b[0m",
                        bp.display()
                    ));
                }
                return Err(format_step_error(
                    format!(
                        "nix flake update に失敗しました（終了コード: {}）",
                        res.exit_code
                    ),
                    &res.plain_output,
                ));
            }
        }

        self.begin_phase(
            mid,
            range.1,
            PhaseKind::NixFlakeUpdate,
            "flake.lock の変更差分を確認中…",
        );
        if let Some(ref bp) = backup {
            if let Some((pkg_upd, _)) = self.resolve_package_update_bin(false)? {
                let _ = self.run_cmd(
                    &pkg_upd,
                    &[
                        "--root".into(),
                        self.nixos_dir.to_string_lossy().into_owned(),
                        "flake-diff".into(),
                        bp.to_string_lossy().into_owned(),
                        lock_path.to_string_lossy().into_owned(),
                    ],
                    Some(&self.nixos_dir),
                    false,
                );
            }
        }
        self.finish_phase("nixpkgs の更新完了");
        Ok(backup)
    }

    /// Resolve `package-update`, caching `(path, supports_sync_ringo, supports_update_all)`
    /// so `--help` is spawned at most once per update job.
    fn resolve_package_update_bin(
        &self,
        require_sync_ringo: bool,
    ) -> Result<Option<(String, bool)>, String> {
        if let Ok(guard) = self.resolved_pkg_upd.lock() {
            if let Some((ref bin, has_sync, has_all)) = *guard {
                if !require_sync_ringo || has_sync {
                    return Ok(Some((bin.clone(), has_all)));
                }
            }
        }

        let probe = |bin: &str| -> Option<(bool, bool)> {
            let out = Command::new(bin)
                .arg("--help")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            Some((text.contains("sync-ringo"), text.contains("--all")))
        };

        let mut cache_and_return = |bin: String, has_sync: bool, has_all: bool| {
            if let Ok(mut guard) = self.resolved_pkg_upd.lock() {
                *guard = Some((bin.clone(), has_sync, has_all));
            }
            Ok(Some((bin, has_all)))
        };

        if Path::new(PACKAGE_UPDATE_BIN).is_file() {
            if let Some((has_sync, has_all)) = probe(PACKAGE_UPDATE_BIN) {
                if !require_sync_ringo || has_sync {
                    return cache_and_return(PACKAGE_UPDATE_BIN.to_string(), has_sync, has_all);
                }
            }
        }
        if let Some((has_sync, has_all)) = probe("package-update") {
            if !require_sync_ringo || has_sync {
                return cache_and_return("package-update".to_string(), has_sync, has_all);
            }
        }
        // Fallback: build .#package-update-rs from the checkout (matches update.sh)
        let nix = resolve_executable(NIX_BIN, "nix");
        let out = self.run_cmd(
            &nix,
            &[
                "build".into(),
                "--no-link".into(),
                "--print-out-paths".into(),
                "--no-update-lock-file".into(),
                ".#package-update-rs".into(),
            ],
            Some(&self.nixos_dir),
            false,
        )?;
        if out.exit_code != 0 {
            return Err("package-update-rs のビルドに失敗しました".to_string());
        }
        let Some(built_dir) = extract_built_store_path(&out.plain_output) else {
            return Ok(None);
        };
        let bin_path = format!("{built_dir}/bin/package-update");
        let (has_sync, has_all) = probe(&bin_path).unwrap_or((true, false));
        cache_and_return(bin_path, has_sync, has_all)
    }

    fn step_ringo_sync(&self, range: (f64, f64)) -> Result<bool, String> {
        self.begin_phase(
            range.0,
            range.1,
            PhaseKind::RingoSync,
            "GitHub (hatake716/ringo) から Ringo 独自パッケージを同期中…",
        );
        self.emit_line(
            "\n\x1b[1;34m==> GitHub (hatake716/ringo) から Ringo 独自パッケージを同期\x1b[0m",
        );

        let (pkg_upd, _) = self
            .resolve_package_update_bin(true)?
            .ok_or_else(|| "package-update コマンドが見つかりませんでした".to_string())?;
        let root_str = self.nixos_dir.to_string_lossy().into_owned();
        let needs_root = !is_dir_writable(&self.nixos_dir);

        let sync_res = self.run_cmd(
            &pkg_upd,
            &["--root".into(), root_str, "sync-ringo".into()],
            Some(&self.nixos_dir),
            needs_root,
        )?;
        if sync_res.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "GitHub (hatake716/ringo) からの Ringo 独自パッケージ同期に失敗しました（終了コード: {}）",
                    sync_res.exit_code
                ),
                &sync_res.plain_output,
            ));
        }
        let synced_upstream = !sync_ringo_skipped_dev_repo(&sync_res.plain_output);
        self.finish_phase("Ringo 独自パッケージの同期完了");
        Ok(synced_upstream)
    }

    fn step_ringo_source_locks(&self, range: (f64, f64)) -> Result<(), String> {
        let p1 = range.0 + (range.1 - range.0) * 0.25;
        let p2 = range.0 + (range.1 - range.0) * 0.60;

        self.begin_phase(
            range.0,
            range.1,
            PhaseKind::PackageUpdate,
            "Ringo独自パッケージの整合性検証・更新確認中…",
        );
        self.emit_line("\n\x1b[1;34m==> Ringo独自パッケージ（sources.json）を検証・更新\x1b[0m");

        let (pkg_upd, supports_update_all) = self
            .resolve_package_update_bin(false)?
            .ok_or_else(|| "package-update コマンドが見つかりませんでした".to_string())?;
        let root_str = self.nixos_dir.to_string_lossy().into_owned();

        if supports_update_all {
            let needs_root = !is_dir_writable(&self.nixos_dir.join("pkgs"));
            let all_res = self.run_cmd(
                &pkg_upd,
                &[
                    "--root".into(),
                    root_str,
                    "update".into(),
                    "--all".into(),
                ],
                Some(&self.nixos_dir),
                needs_root,
            )?;
            if all_res.exit_code != 0 {
                return Err(format_step_error(
                    format!(
                        "独自パッケージの検証・更新に失敗しました（終了コード: {}）",
                        all_res.exit_code
                    ),
                    &all_res.plain_output,
                ));
            }
            self.finish_phase("Ringo独自パッケージの更新確認完了");
            return Ok(());
        }

        // Legacy fallback when the active package-update binary predates `update --all`.
        self.begin_phase(
            range.0,
            p1,
            PhaseKind::PackageUpdate,
            "Ringo独自パッケージの整合性を検証中…",
        );
        let val_res = self.run_cmd(
            &pkg_upd,
            &["--root".into(), root_str.clone(), "validate".into()],
            Some(&self.nixos_dir),
            false,
        )?;
        if val_res.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "独自パッケージ台帳の検証に失敗しました（終了コード: {}）",
                    val_res.exit_code
                ),
                &val_res.plain_output,
            ));
        }

        self.begin_phase(
            p1,
            p2,
            PhaseKind::PackageUpdate,
            "Ringo独自パッケージの外部リリース候補を確認中…",
        );
        let check_res = self.run_cmd(
            &pkg_upd,
            &["--root".into(), root_str.clone(), "check".into()],
            Some(&self.nixos_dir),
            false,
        )?;
        if check_res.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "独自パッケージの更新確認に失敗しました（終了コード: {}）",
                    check_res.exit_code
                ),
                &check_res.plain_output,
            ));
        }

        let upgradable = parse_package_update_check_output(&check_res.plain_output);
        self.begin_phase(
            p2,
            range.1,
            PhaseKind::PackageUpdate,
            "Ringo独自パッケージのソースロックを更新中…",
        );
        if upgradable.is_empty() {
            self.emit_line(
                "\x1b[32m  外部リリース固定対象（sources.json）は最新です。同期済みの独自パッケージを含めて再ビルドへ進みます。\x1b[0m",
            );
        } else {
            self.emit_line(format!(
                "\x1b[32m  更新対象を検出: {}\x1b[0m",
                upgradable.join(", ")
            ));
            let needs_root = !is_dir_writable(&self.nixos_dir.join("pkgs"));
            let mut args = vec!["--root".into(), root_str, "update".into()];
            args.extend(upgradable);
            let upd_res = self.run_cmd(&pkg_upd, &args, Some(&self.nixos_dir), needs_root)?;
            if upd_res.exit_code != 0 {
                return Err(format_step_error(
                    format!(
                        "独自パッケージの更新に失敗しました（終了コード: {}）",
                        upd_res.exit_code
                    ),
                    &upd_res.plain_output,
                ));
            }
        }
        self.finish_phase("Ringo独自パッケージの更新確認完了");
        Ok(())
    }

    fn step_build_toplevel(&self, range: (f64, f64)) -> Result<Option<String>, String> {
        let flake_ref = format!("{}{}", self.nixos_dir.display(), self.flake_target);
        let flake_attr = self.flake_target.trim_start_matches('#');
        let build_target = format!(
            "{}#nixosConfigurations.{flake_attr}.config.system.build.toplevel",
            self.nixos_dir.display()
        );

        self.begin_phase(
            range.0,
            range.1,
            PhaseKind::NixosRebuild,
            format!("システム構成 ({}) を事前ビルド中…", self.flake_target),
        );
        self.emit_line(format!(
            "\n\x1b[1;34m==> システム構成を事前ビルド ({flake_ref})\x1b[0m"
        ));

        let nix = resolve_executable(NIX_BIN, "nix");
        let build_res = self.run_cmd(
            &nix,
            &[
                "build".into(),
                "--no-link".into(),
                "--print-out-paths".into(),
                "--no-update-lock-file".into(),
                build_target,
            ],
            Some(&self.nixos_dir),
            false,
        )?;
        if build_res.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "nix build に失敗しました（終了コード: {}）",
                    build_res.exit_code
                ),
                &build_res.plain_output,
            ));
        }

        let built_path = extract_built_store_path(&build_res.plain_output)
            .filter(|p| Path::new(p).join("bin/switch-to-configuration").is_file());
        self.finish_phase("システム構成の事前ビルド完了");
        Ok(built_path)
    }

    fn step_switch_built_system(
        &self,
        range: (f64, f64),
        built_path: Option<String>,
    ) -> Result<(), String> {
        let flake_ref = format!("{}{}", self.nixos_dir.display(), self.flake_target);
        if let Some(ref store_path) = built_path {
            let current_sys = std::fs::canonicalize("/run/current-system").ok();
            let built_canon = std::fs::canonicalize(store_path).ok();
            if current_sys.is_some() && current_sys == built_canon {
                self.begin_phase(
                    range.0,
                    range.1,
                    PhaseKind::NixosRebuild,
                    "稼働システムとの差分を確認中…",
                );
                self.emit_line(
                    "\x1b[32m  現在の稼働システムと完全に一致しているため、切替 (switch) をスキップしました（既に最新です）。\x1b[0m",
                );
                self.finish_phase("システムは既に最新です");
                return Ok(());
            }
        }

        self.begin_phase(
            range.0,
            range.1,
            PhaseKind::NixosRebuild,
            format!("nixos-rebuild switch ({}) を適用中…", self.flake_target),
        );
        self.emit_line(format!(
            "\n\x1b[1;34m==> nixos-rebuild switch ({flake_ref}) を適用\x1b[0m"
        ));

        let rebuild = resolve_executable(NIXOS_REBUILD_BIN, "nixos-rebuild");
        let switch_args = if let Some(store_path) = built_path {
            vec!["switch".into(), "--store-path".into(), store_path]
        } else {
            vec![
                "switch".into(),
                "--flake".into(),
                flake_ref,
                "--no-update-lock-file".into(),
            ]
        };
        let res = self.run_cmd(&rebuild, &switch_args, Some(&self.nixos_dir), true)?;
        if res.exit_code != 0 {
            return Err(format!(
                "nixos-rebuild switch に失敗しました（終了コード: {}）",
                res.exit_code
            ));
        }
        self.finish_phase("nixos-rebuild switch 完了");
        Ok(())
    }

    fn check_disk_space_preflight(&self) -> Result<(), String> {
        const MIN_NIX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
        const WARN_NIX_BYTES: u64 = 5 * 1024 * 1024 * 1024;
        const MIN_BOOT_BYTES: u64 = 64 * 1024 * 1024;
        const MIN_ESP_BYTES: u64 = 8 * 1024 * 1024;

        let nix_probe = if Path::new("/nix").is_dir() {
            Path::new("/nix")
        } else {
            Path::new("/")
        };
        if let Some(avail) = available_disk_bytes(nix_probe) {
            if avail < MIN_NIX_BYTES {
                return Err(format!(
                    "空き容量不足: {} の空き容量が {} です（最低 2.0 GiB 必要）。\n不要な世代を削除するには端末で `sudo nix-collect-garbage -d` を実行してから再試行してください。",
                    nix_probe.display(),
                    format_gib(avail)
                ));
            }
            if avail < WARN_NIX_BYTES {
                self.emit_line(format!(
                    "\x1b[33m⚠ 注意: {} の空き容量が少なくなっています（残り {}）。必要に応じて `sudo nix-collect-garbage --delete-older-than 14d` をお試しください。\x1b[0m",
                    nix_probe.display(),
                    format_gib(avail)
                ));
            }
        }

        if Path::new("/boot").is_dir() {
            if let Some(avail) = available_disk_bytes(Path::new("/boot")) {
                if avail < MIN_BOOT_BYTES {
                    return Err(format!(
                        "空き容量不足: /boot の空き容量が {} です（最低 64 MiB 必要）。\n古い世代を削除するには `sudo nix-collect-garbage --delete-older-than 7d` を実行してください。",
                        format_mib(avail)
                    ));
                }
            }
        }

        if Path::new("/boot/efi").is_dir() {
            if let Some(avail) = available_disk_bytes(Path::new("/boot/efi")) {
                if avail < MIN_ESP_BYTES {
                    return Err(format!(
                        "空き容量不足: /boot/efi の空き容量が {} です（最低 8 MiB 必要）。",
                        format_mib(avail)
                    ));
                }
            }
        }
        Ok(())
    }

    fn commit_staged_flake_lock(&self, stage_lock: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let live_lock = self.nixos_dir.join("flake.lock");
        if is_dir_writable(&self.nixos_dir) {
            let bytes = std::fs::read(stage_lock)
                .map_err(|e| format!("ステージ済み flake.lock の読み取りに失敗しました: {e}"))?;
            let tmp_lock = self.nixos_dir.join(format!(
                ".flake.lock.tmp-{}",
                std::process::id()
            ));
            let write_res: Result<(), String> = (|| {
                let mut f = File::create(&tmp_lock)
                    .map_err(|e| format!("一時 flake.lock の作成に失敗しました: {e}"))?;
                f.set_permissions(std::fs::Permissions::from_mode(0o644))
                    .map_err(|e| format!("flake.lock 権限設定に失敗しました: {e}"))?;
                f.write_all(&bytes)
                    .map_err(|e| format!("flake.lock 書き込みに失敗しました: {e}"))?;
                f.sync_all()
                    .map_err(|e| format!("flake.lock 同期に失敗しました: {e}"))?;
                std::fs::rename(&tmp_lock, &live_lock)
                    .map_err(|e| format!("flake.lock の原子的置換に失敗しました: {e}"))?;
                Ok(())
            })();
            if write_res.is_err() {
                let _ = std::fs::remove_file(&tmp_lock);
            }
            return write_res;
        }

        let res = self.run_cmd(
            "/bin/sh",
            &[
                "-c".into(),
                "set -eu; tmp=\"$2.tmp.$$\"; trap 'rm -f \"$tmp\"' EXIT; cp \"$1\" \"$tmp\"; sync \"$tmp\"; chmod 0644 \"$tmp\"; mv -f \"$tmp\" \"$2\"; trap - EXIT".into(),
                "ringo-lock-commit".into(),
                stage_lock.to_string_lossy().into_owned(),
                live_lock.to_string_lossy().into_owned(),
            ],
            None,
            true,
        )?;
        if res.exit_code != 0 {
            return Err(format!(
                "/etc/nixos/flake.lock の更新に失敗しました（終了コード: {}）",
                res.exit_code
            ));
        }
        Ok(())
    }

    fn cleanup_iso_seed_if_github(&self, lock_path: &Path) {
        let seed_dir = Path::new("/nix/var/nix/gcroots/ringo-iso-seed");
        if !seed_dir.exists() || !is_github_locked_ringo(lock_path) {
            return;
        }
        self.emit_line("  ISO 初期導入シード GC ルートを整理中…");
        match self.run_cmd(
            "/bin/rm",
            &["-rf".into(), seed_dir.to_string_lossy().into_owned()],
            None,
            true,
        ) {
            Ok(out) if out.exit_code == 0 => {}
            _ => {
                self.emit_line(
                    "\x1b[33m  注: ISO 初期シード GC ルートの削除をスキップしました（動作には影響ありません）。\x1b[0m",
                );
            }
        }
    }

    fn step_thin_client_system_update(&self) -> Result<(), String> {
        self.begin_phase(
            0.0,
            0.16,
            PhaseKind::NixFlakeUpdate,
            "実行前診断と検証済み Ringo (stable) チャネルのロック確認中…",
        );
        self.emit_line("\n\x1b[1;34m==> 1/5  事前診断と一時ステージング準備\x1b[0m");
        self.check_disk_space_preflight()?;

        let stage = StageDirGuard::create("ringo-update-stage")?;
        copy_host_flake_for_staging(&self.nixos_dir, &stage.path)?;
        let old_lock_raw = std::fs::read_to_string(stage.path.join("flake.lock")).ok();

        self.emit_line("\n\x1b[1;34m==> 2/5  検証済み Ringo チャネル (inputs.ringo) を取得\x1b[0m");
        let nix = resolve_executable(NIX_BIN, "nix");
        let stage_str = stage.path.to_string_lossy().into_owned();
        let upd_res = self.run_cmd(
            &nix,
            &[
                "flake".into(),
                "update".into(),
                "ringo".into(),
                "--flake".into(),
                stage_str.clone(),
            ],
            Some(&stage.path),
            false,
        )?;
        if upd_res.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "nix flake update ringo に失敗しました（終了コード: {}）",
                    upd_res.exit_code
                ),
                &upd_res.plain_output,
            ));
        }

        if let (Some(old_raw), Ok(new_raw)) = (
            old_lock_raw.as_deref(),
            std::fs::read_to_string(stage.path.join("flake.lock")),
        ) {
            let diffs = format_flake_lock_diff(old_raw, &new_raw);
            if diffs.is_empty() {
                self.emit_line("  inputs.ringo / nixpkgs のリビジョンに変更はありません。");
            } else {
                for line in diffs {
                    self.emit_line(format!("  \x1b[32m{line}\x1b[0m"));
                }
            }
        }
        self.finish_phase("Ringo チャネルの取得完了");

        let flake_attr = self.flake_target.trim_start_matches('#');
        let build_target = format!(
            "{stage_str}#nixosConfigurations.{flake_attr}.config.system.build.toplevel"
        );

        self.begin_phase(
            0.16,
            0.22,
            PhaseKind::NixosRebuild,
            "キャッシュ到達状況を確認中…",
        );
        if let Ok(dry_res) = self.run_cmd(
            &nix,
            &[
                "build".into(),
                "--dry-run".into(),
                "--no-update-lock-file".into(),
                build_target.clone(),
            ],
            Some(&stage.path),
            false,
        ) {
            if dry_res.exit_code == 0 {
                let heavy = detect_heavy_local_builds(&dry_res.plain_output);
                if !heavy.is_empty() {
                    self.emit_line(format!(
                        "\x1b[33m⚠ 注意: バイナリキャッシュ未一致のため、以下の重量パッケージがローカルビルド対象に含まれています: {}\n  RAM 8 GB 環境ではビルドに時間がかかる場合があります。\x1b[0m",
                        heavy.join(", ")
                    ));
                }
            }
        }
        self.finish_phase("キャッシュ状況の確認完了");

        self.begin_phase(
            0.22,
            0.72,
            PhaseKind::NixosRebuild,
            format!("新システム構成 ({}) をステージ上で事前ビルド中…", self.flake_target),
        );
        self.emit_line(format!(
            "\n\x1b[1;34m==> 3/5  新システム構成を事前ビルド ({})\x1b[0m",
            self.flake_target
        ));
        let build_res = self.run_cmd(
            &nix,
            &[
                "build".into(),
                "--no-link".into(),
                "--print-out-paths".into(),
                "--no-update-lock-file".into(),
                build_target,
            ],
            Some(&stage.path),
            false,
        )?;
        if build_res.exit_code != 0 {
            return Err(format_step_error(
                format!(
                    "新システム構成の事前ビルドに失敗しました（/etc/nixos は変更されていません・終了コード: {}）",
                    build_res.exit_code
                ),
                &build_res.plain_output,
            ));
        }

        let built_path = extract_built_store_path(&build_res.plain_output)
            .filter(|p| Path::new(p).join("bin/switch-to-configuration").is_file())
            .ok_or_else(|| {
                "ビルド完了後のシステムストアパスを特定できませんでした（/etc/nixos は変更されていません）"
                    .to_string()
            })?;
        self.finish_phase("事前ビルド完了");

        self.emit_line("\n\x1b[1;34m==> 4/5  Flatpak アプリを更新\x1b[0m");
        self.step_flatpak((0.72, 0.80), (0.80, 0.85))?;

        self.begin_phase(
            0.85,
            1.0,
            PhaseKind::NixosRebuild,
            "flake.lock を確定しシステムへ適用中…",
        );
        self.emit_line("\n\x1b[1;34m==> 5/5  flake.lock を原子的更新してシステムを切替\x1b[0m");
        self.commit_staged_flake_lock(&stage.path.join("flake.lock"))?;

        let current_sys = std::fs::canonicalize("/run/current-system").ok();
        let built_canon = std::fs::canonicalize(&built_path).ok();
        if current_sys.is_some() && current_sys == built_canon {
            self.emit_line(
                "\x1b[32m  現在の稼働システムと完全に一致しているため、切替 (switch) をスキップしました（既に最新です）。\x1b[0m",
            );
        } else {
            let rebuild = resolve_executable(NIXOS_REBUILD_BIN, "nixos-rebuild");
            let sw_res = self.run_cmd(
                &rebuild,
                &["switch".into(), "--store-path".into(), built_path],
                Some(&self.nixos_dir),
                true,
            )?;
            if sw_res.exit_code != 0 {
                return Err(format!(
                    "nixos-rebuild switch に失敗しました（終了コード: {}）",
                    sw_res.exit_code
                ));
            }
        }

        self.cleanup_iso_seed_if_github(&self.nixos_dir.join("flake.lock"));
        self.finish_phase("システムアップデート完了");
        Ok(())
    }

    fn step_dev_repo_kernel_sync(&self, range: (f64, f64)) {
        self.begin_phase(
            range.0,
            range.1,
            PhaseKind::KernelSync,
            "Ringo v4 カーネルのキャッシュ済み更新を確認中…",
        );
        self.emit_line("\n\x1b[1;34m==> 2/6  Ringo v4 カーネル更新を同期\x1b[0m");

        let updater = self.nixos_dir.join("pkgs/linux-ringo/update-kernel.py");
        if !updater.is_file() {
            self.emit_line(
                "\x1b[33m  注: pkgs/linux-ringo/update-kernel.py が見つからないため、カーネル同期をスキップしました。\x1b[0m",
            );
            self.finish_phase("カーネル同期をスキップ");
            return;
        }

        let python = resolve_executable(PYTHON3_BIN, "python3");
        let needs_root = !is_dir_writable(&self.nixos_dir);
        let res = self.run_cmd(
            &python,
            &[
                updater.to_string_lossy().into_owned(),
                "sync-local".into(),
                "--root".into(),
                self.nixos_dir.to_string_lossy().into_owned(),
            ],
            Some(&self.nixos_dir),
            needs_root,
        );
        match res {
            Ok(out) if out.exit_code == 0 => {
                self.finish_phase("Ringo v4 カーネル同期完了");
            }
            Ok(out) => {
                self.emit_line(format!(
                    "\x1b[33m  ⚠ カーネル同期に失敗したため現行カーネル構成で続行します（終了コード: {}）。\x1b[0m",
                    out.exit_code
                ));
                self.finish_phase("カーネル同期をスキップ（現行維持）");
            }
            Err(err) => {
                self.emit_line(format!(
                    "\x1b[33m  ⚠ カーネル同期をスキップしました: {err}\x1b[0m"
                ));
                self.finish_phase("カーネル同期をスキップ（現行維持）");
            }
        }
    }

    fn step_dev_repo_system_update(
        &self,
        flake_backup: &mut Option<PathBuf>,
    ) -> Result<(), String> {
        self.begin_phase(
            0.0,
            0.04,
            PhaseKind::NixFlakeUpdate,
            "実行前の空き容量を診断中…",
        );
        self.emit_line("\n\x1b[1;34m==> 1/6  事前診断\x1b[0m");
        self.check_disk_space_preflight()?;
        self.finish_phase("事前診断完了");

        self.step_dev_repo_kernel_sync((0.04, 0.10));

        self.emit_line("\n\x1b[1;34m==> 3/6  nixpkgs と home-manager（flake.lock）を更新\x1b[0m");
        *flake_backup = self.step_nixpkgs((0.10, 0.24))?;

        self.emit_line("\n\x1b[1;34m==> 4/6  Ringo独自パッケージ（sources.json）を検証・更新\x1b[0m");
        self.step_ringo_source_locks((0.24, 0.34))?;

        self.emit_line("\n\x1b[1;34m==> 5/6  新システム構成の事前ビルドと Flatpak 更新\x1b[0m");
        let built_path = self.step_build_toplevel((0.34, 0.76))?;
        self.step_flatpak((0.76, 0.83), (0.83, 0.88))?;

        self.emit_line("\n\x1b[1;34m==> 6/6  システムを切替 (nixos-rebuild switch)\x1b[0m");
        self.step_switch_built_system((0.88, 1.00), built_path)?;
        Ok(())
    }

    fn step_legacy_system_update(
        &self,
        flake_backup: &mut Option<PathBuf>,
    ) -> Result<(), String> {
        self.begin_phase(
            0.0,
            0.03,
            PhaseKind::NixFlakeUpdate,
            "実行前の空き容量を診断中…",
        );
        self.emit_line("\n\x1b[1;34m==> 1/5  事前診断\x1b[0m");
        self.check_disk_space_preflight()?;
        self.finish_phase("事前診断完了");

        self.emit_line("\n\x1b[1;34m==> 2/5  GitHub (hatake716/ringo) とチャネルを同期\x1b[0m");
        let synced_upstream = self.step_ringo_sync((0.03, 0.16))?;
        if synced_upstream {
            self.emit_line(
                "\x1b[32m上流 Ringo (hatake716/ringo) の flake.lock に追従済みのため、バイナリキャッシュ活用のため nix flake update をスキップします。\x1b[0m",
            );
        } else {
            *flake_backup = self.step_nixpkgs((0.16, 0.26))?;
        }

        self.emit_line("\n\x1b[1;34m==> 3/5  Ringo独自パッケージ（sources.json）を検証・更新\x1b[0m");
        self.step_ringo_source_locks((0.26, 0.34))?;

        self.emit_line("\n\x1b[1;34m==> 4/5  新システム構成の事前ビルドと Flatpak 更新\x1b[0m");
        let built_path = self.step_build_toplevel((0.34, 0.76))?;
        self.step_flatpak((0.76, 0.83), (0.83, 0.88))?;

        self.emit_line("\n\x1b[1;34m==> 5/5  システムを切替 (nixos-rebuild switch)\x1b[0m");
        self.step_switch_built_system((0.88, 1.00), built_path)?;
        Ok(())
    }

    fn step_rollback(&self) -> Result<(), String> {
        self.begin_phase(
            0.0,
            1.0,
            PhaseKind::NixosRebuild,
            "直前の NixOS システム世代へロールバック中…",
        );
        self.emit_line("\n\x1b[1;34m==> 直前の NixOS 世代へロールバック (nixos-rebuild switch --rollback)\x1b[0m");
        let rebuild = resolve_executable(NIXOS_REBUILD_BIN, "nixos-rebuild");
        let res = self.run_cmd(
            &rebuild,
            &["switch".into(), "--rollback".into()],
            None,
            true,
        )?;
        if res.exit_code != 0 {
            return Err(format!(
                "ロールバックに失敗しました（終了コード: {}）",
                res.exit_code
            ));
        }
        self.finish_phase("ロールバック完了");
        Ok(())
    }

    fn execute(&self, target: UpdateTarget) {
        let mut flake_backup: Option<PathBuf> = None;
        let result: Result<(), String> = match target {
            UpdateTarget::SystemUpdate => match self.host_mode {
                HostMode::ThinClient => self.step_thin_client_system_update(),
                HostMode::DevRepo => self.step_dev_repo_system_update(&mut flake_backup),
                HostMode::LegacyFullCopy => self.step_legacy_system_update(&mut flake_backup),
            },
            UpdateTarget::Flatpak => self.step_flatpak((0.0, 0.65), (0.65, 1.0)),
            UpdateTarget::Rollback => self.step_rollback(),
        };

        match result {
            Ok(()) => {
                if let Some(bp) = flake_backup {
                    let _ = std::fs::remove_file(bp);
                }
                if let Ok(mut tr) = self.tracker.lock() {
                    tr.complete();
                }
                let completion_msg = match target {
                    UpdateTarget::SystemUpdate => format!(
                        "\n\x1b[1;32m✔ {} と nixos-rebuild switch が正常に完了しました。\x1b[0m",
                        target.title()
                    ),
                    UpdateTarget::Flatpak => {
                        "\n\x1b[1;32m✔ Flatpak の更新が正常に完了しました。\x1b[0m".to_string()
                    }
                    UpdateTarget::Rollback => {
                        "\n\x1b[1;32m✔ 直前の NixOS 世代へのロールバックが正常に完了しました。\x1b[0m"
                            .to_string()
                    }
                };
                self.emit_line(completion_msg);
                let _ = self.tx.send(WorkerEvent::Finished {
                    ok: true,
                    summary: format!("{} が完了しました", target.title()),
                });
            }
            Err(err) => {
                if let Some(bp) = flake_backup {
                    self.emit_line(format!(
                        "\x1b[33mヒント: flake.lock を元に戻すには次を実行してください:\n  cp '{}' '{}/flake.lock'\x1b[0m",
                        bp.display(),
                        self.nixos_dir.display()
                    ));
                }
                self.emit_line(format!("\n\x1b[1;31m✖ エラー: {err}\x1b[0m"));
                let _ = self.tx.send(WorkerEvent::Finished {
                    ok: false,
                    summary: err,
                });
            }
        }
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".ringo-write-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

// ============================================================================
// GTK4 Terminal widget with ANSI styling & CR line overwrite
// ============================================================================

struct TerminalConsole {
    scroller: gtk::ScrolledWindow,
    view: gtk::TextView,
    buffer: gtk::TextBuffer,
    decoder: RefCell<Utf8StreamDecoder>,
    parser: RefCell<AnsiStreamParser>,
    overwrite_line: Cell<bool>,
}

const ANSI_COLORS: [&str; 16] = [
    "#586069", // 0 black (readable on dark bg)
    "#ff6b6b", // 1 red
    "#51cf66", // 2 green
    "#fcc419", // 3 yellow
    "#4dabf7", // 4 blue
    "#da77f2", // 5 magenta
    "#22b8cf", // 6 cyan
    "#dee2e6", // 7 white
    "#868e96", // 8 bright black
    "#ff8787", // 9 bright red
    "#69db7c", // 10 bright green
    "#ffd43b", // 11 bright yellow
    "#74c0fc", // 12 bright blue
    "#e599f7", // 13 bright magenta
    "#66d9e8", // 14 bright cyan
    "#f8f9fa", // 15 bright white
];

impl TerminalConsole {
    fn new() -> Self {
        let buffer = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
        let table = buffer.tag_table();
        for (idx, hex) in ANSI_COLORS.iter().enumerate() {
            let tag = gtk::TextTag::builder()
                .name(&format!("ansi-fg-{idx}"))
                .foreground(*hex)
                .build();
            table.add(&tag);
        }
        let bold_tag = gtk::TextTag::builder()
            .name("ansi-bold")
            .weight(700)
            .build();
        table.add(&bold_tag);
        let dim_tag = gtk::TextTag::builder()
            .name("ansi-dim")
            .foreground("#8b949e")
            .build();
        table.add(&dim_tag);

        let view = gtk::TextView::with_buffer(&buffer);
        view.set_editable(false);
        view.set_cursor_visible(false);
        view.set_monospace(true);
        view.set_wrap_mode(gtk::WrapMode::Char);
        view.set_left_margin(12);
        view.set_right_margin(12);
        view.set_top_margin(10);
        view.set_bottom_margin(10);
        view.add_css_class("software-update-terminal");

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_min_content_height(300);
        scroller.set_vexpand(true);
        scroller.set_hexpand(true);
        scroller.add_css_class("software-update-terminal-scroller");
        scroller.set_child(Some(&view));

        Self {
            scroller,
            view,
            buffer,
            decoder: RefCell::new(Utf8StreamDecoder::default()),
            parser: RefCell::new(AnsiStreamParser::new()),
            overwrite_line: Cell::new(false),
        }
    }

    fn clear(&self) {
        self.buffer.set_text("");
        *self.decoder.borrow_mut() = Utf8StreamDecoder::default();
        *self.parser.borrow_mut() = AnsiStreamParser::new();
        self.overwrite_line.set(false);
    }

    fn plain_text(&self) -> String {
        let start = self.buffer.start_iter();
        let end = self.buffer.end_iter();
        self.buffer.text(&start, &end, false).to_string()
    }

    fn append_bytes(&self, bytes: &[u8]) {
        let decoded = self.decoder.borrow_mut().push(bytes);
        if decoded.is_empty() {
            return;
        }
        self.append_ansi_str(&decoded);
    }

    fn append_line(&self, line: &str) {
        let mut s = String::with_capacity(line.len() + 1);
        s.push_str(line);
        s.push('\n');
        self.append_ansi_str(&s);
    }

    fn should_auto_scroll(&self) -> bool {
        let vadj = self.scroller.vadjustment();
        let upper = vadj.upper();
        let page = vadj.page_size();
        if upper <= page {
            return true;
        }
        vadj.value() + page >= upper - 28.0
    }

    fn scroll_to_bottom(&self) {
        let mut end = self.buffer.end_iter();
        self.view
            .scroll_to_iter(&mut end, 0.0, false, 0.0, 1.0);
    }

    fn clear_last_line(&self) {
        let mut end = self.buffer.end_iter();
        let line_idx = end.line();
        if let Some(mut line_start) = self.buffer.iter_at_line(line_idx) {
            if line_start < end {
                self.buffer.delete(&mut line_start, &mut end);
            }
        }
    }

    fn append_ansi_str(&self, text: &str) {
        let auto_scroll = self.should_auto_scroll();
        let events = self.parser.borrow_mut().feed(text);
        let table = self.buffer.tag_table();

        for ev in events {
            match ev {
                TerminalEvent::CarriageReturn => {
                    self.overwrite_line.set(true);
                }
                TerminalEvent::ClearCurrentLine => {
                    self.clear_last_line();
                    self.overwrite_line.set(false);
                }
                TerminalEvent::Newline => {
                    self.overwrite_line.set(false);
                    let mut end = self.buffer.end_iter();
                    self.buffer.insert(&mut end, "\n");
                }
                TerminalEvent::Append { text, style } => {
                    if self.overwrite_line.replace(false) {
                        self.clear_last_line();
                    }
                    let start_offset = self.buffer.end_iter().offset();
                    let mut end = self.buffer.end_iter();
                    self.buffer.insert(&mut end, &text);
                    let start = self.buffer.iter_at_offset(start_offset);
                    let end_after = self.buffer.end_iter();

                    if let Some(fg) = style.fg {
                        if let Some(tag) = table.lookup(&format!("ansi-fg-{fg}")) {
                            self.buffer.apply_tag(&tag, &start, &end_after);
                        }
                    } else if style.dim {
                        if let Some(tag) = table.lookup("ansi-dim") {
                            self.buffer.apply_tag(&tag, &start, &end_after);
                        }
                    }
                    if style.bold {
                        if let Some(tag) = table.lookup("ansi-bold") {
                            self.buffer.apply_tag(&tag, &start, &end_after);
                        }
                    }
                }
            }
        }

        // Trim oldest lines to keep UI responsive across very long builds.
        let line_count = self.buffer.line_count();
        if line_count > MAX_TERMINAL_LINES {
            let excess = line_count - MAX_TERMINAL_LINES;
            let mut start = self.buffer.start_iter();
            if let Some(mut cut) = self.buffer.iter_at_line(excess) {
                self.buffer.delete(&mut start, &mut cut);
            }
        }

        if auto_scroll {
            self.scroll_to_bottom();
        }
    }
}

// ============================================================================
// Main Software Update page UI
// ============================================================================

struct ActiveJob {
    cancel: Arc<AtomicBool>,
    active_pid: Arc<Mutex<Option<i32>>>,
}

struct UpdateUiState {
    root: gtk::Box,
    profile_val: gtk::Label,
    nixpkgs_val: gtk::Label,
    kernel_val: gtk::Label,
    ringo_val: gtk::Label,
    action_buttons: Vec<gtk::Button>,

    runner_group: adw::PreferencesGroup,
    runner_title: gtk::Label,
    runner_badge: gtk::Label,
    runner_icon: gtk::Image,
    phase_label: gtk::Label,
    percent_label: gtk::Label,
    progress_bar: gtk::ProgressBar,
    cancel_btn: gtk::Button,
    console: TerminalConsole,

    running: Cell<bool>,
    active_job: RefCell<Option<ActiveJob>>,
}

impl UpdateUiState {
    fn refresh_summary(&self) {
        let sum = collect_system_summary();
        self.profile_val.set_label(&sum.profile_label);
        self.nixpkgs_val.set_label(&sum.nixpkgs_label);
        self.kernel_val.set_label(&sum.kernel_label);
        self.ringo_val.set_label(&sum.ringo_packages_label);
    }

    fn set_buttons_sensitive(&self, sensitive: bool) {
        for btn in &self.action_buttons {
            btn.set_sensitive(sensitive);
        }
    }

    fn set_progress_style(&self, state: &str) {
        for cls in ["is-running", "is-success", "is-error"] {
            self.progress_bar.remove_css_class(cls);
            self.runner_badge.remove_css_class(cls);
        }
        self.progress_bar.add_css_class(state);
        self.runner_badge.add_css_class(state);
    }

    fn begin_run(self: &Rc<Self>, target: UpdateTarget, password: Option<SecretPassword>) {
        if self.running.get() {
            return;
        }
        self.running.set(true);
        self.set_buttons_sensitive(false);

        let sum = collect_system_summary();
        self.runner_group.set_visible(true);
        self.runner_title
            .set_label(&format!("{}を実行中…", target.title()));
        self.runner_badge.set_label("実行中");
        self.runner_icon
            .set_icon_name(Some("emblem-synchronizing-symbolic"));
        self.phase_label.set_label("準備中…");
        self.percent_label.set_label("0%");
        self.progress_bar.set_fraction(0.0);
        self.set_progress_style("is-running");
        self.cancel_btn.set_visible(true);
        self.cancel_btn.set_sensitive(true);
        self.cancel_btn.set_label("中止");
        self.console.clear();
        self.console.append_line(&format!(
            "\x1b[1;35m=== Ringo ソフトウェアアップデート: {} ({}) ===\x1b[0m",
            target.title(),
            sum.flake_target
        ));

        let cancel = Arc::new(AtomicBool::new(false));
        let active_pid = Arc::new(Mutex::new(None));
        *self.active_job.borrow_mut() = Some(ActiveJob {
            cancel: Arc::clone(&cancel),
            active_pid: Arc::clone(&active_pid),
        });

        let (tx, rx) = mpsc::channel::<WorkerEvent>();
        let ctx = JobContext {
            nixos_dir: sum.nixos_dir,
            host_mode: sum.host_mode,
            flake_target: sum.flake_target,
            password,
            cancel,
            active_pid,
            tx,
            tracker: Arc::new(Mutex::new(ProgressTracker::new())),
            resolved_pkg_upd: Mutex::new(None),
        };

        std::thread::spawn(move || {
            ctx.execute(target);
        });

        let ui = Rc::clone(self);
        glib::timeout_add_local(Duration::from_millis(45), move || {
            let mut finished = false;
            let mut pending_bytes: Vec<u8> = Vec::new();
            let mut pending_frac: Option<f64> = None;

            let flush_output = |ui: &UpdateUiState, bytes: &mut Vec<u8>, frac: &mut Option<f64>| {
                if !bytes.is_empty() {
                    ui.console.append_bytes(bytes);
                    bytes.clear();
                }
                if let Some(f) = frac.take() {
                    let clamped = f.clamp(0.0, 1.0);
                    if clamped > ui.progress_bar.fraction() {
                        ui.progress_bar.set_fraction(clamped);
                        ui.percent_label
                            .set_label(&format!("{}%", (clamped * 100.0).round() as u32));
                    }
                }
            };

            while let Ok(ev) = rx.try_recv() {
                match ev {
                    WorkerEvent::Output { bytes, fraction } => {
                        pending_bytes.extend_from_slice(&bytes);
                        pending_frac = Some(pending_frac.map_or(fraction, |prev| prev.max(fraction)));
                    }
                    WorkerEvent::Phase { label, fraction } => {
                        flush_output(&ui, &mut pending_bytes, &mut pending_frac);
                        ui.phase_label.set_label(&label);
                        let clamped = fraction.clamp(0.0, 1.0);
                        ui.progress_bar.set_fraction(clamped);
                        ui.percent_label
                            .set_label(&format!("{}%", (clamped * 100.0).round() as u32));
                    }
                    WorkerEvent::Line { text } => {
                        flush_output(&ui, &mut pending_bytes, &mut pending_frac);
                        ui.console.append_line(&text);
                    }
                    WorkerEvent::Finished { ok, summary } => {
                        flush_output(&ui, &mut pending_bytes, &mut pending_frac);
                        finished = true;
                        ui.running.set(false);
                        *ui.active_job.borrow_mut() = None;
                        ui.set_buttons_sensitive(true);
                        ui.cancel_btn.set_visible(false);

                        if ok {
                            ui.runner_icon.set_icon_name(Some("emblem-ok-symbolic"));
                            ui.runner_title.set_label(&format!("{} 完了", target.title()));
                            ui.runner_badge.set_label("完了");
                            ui.phase_label.set_label(&summary);
                            ui.progress_bar.set_fraction(1.0);
                            ui.percent_label.set_label("100%");
                            ui.set_progress_style("is-success");
                            ui.refresh_summary();
                        } else {
                            ui.runner_icon.set_icon_name(Some("dialog-error-symbolic"));
                            ui.runner_title.set_label(&format!("{} 失敗", target.title()));
                            ui.runner_badge.set_label("エラー");
                            ui.phase_label.set_label(&summary);
                            ui.set_progress_style("is-error");
                        }
                    }
                }
            }
            flush_output(&ui, &mut pending_bytes, &mut pending_frac);
            if finished {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn request_start(self: &Rc<Self>, target: UpdateTarget) {
        if self.running.get() {
            return;
        }
        if target == UpdateTarget::Rollback {
            if let Some(window) = self.root.root().and_downcast::<adw::ApplicationWindow>() {
                let alert = adw::AlertDialog::builder()
                    .heading("前の NixOS 世代へロールバックしますか？")
                    .body("直前に稼働していたシステム世代へ切り替えます（ユーザーデータや /etc/nixos の設定ファイルは保持されます）。")
                    .build();
                alert.add_response("cancel", "キャンセル");
                alert.add_response("rollback", "ロールバックを実行");
                alert.set_response_appearance("rollback", adw::ResponseAppearance::Destructive);
                alert.set_default_response(Some("cancel"));
                alert.set_close_response("cancel");
                let ui = Rc::clone(self);
                alert.connect_response(None, move |_, resp| {
                    if resp == "rollback" {
                        ui.begin_auth_and_start(UpdateTarget::Rollback);
                    }
                });
                alert.present(Some(&window));
                return;
            }
        }
        self.begin_auth_and_start(target);
    }

    fn begin_auth_and_start(self: &Rc<Self>, target: UpdateTarget) {
        if self.running.get() {
            return;
        }
        self.set_buttons_sensitive(false);

        let (tx, rx) = mpsc::channel::<bool>();
        std::thread::spawn(move || {
            let _ = tx.send(check_sudo_nopasswd());
        });

        let ui = Rc::clone(self);
        glib::timeout_add_local(Duration::from_millis(25), move || match rx.try_recv() {
            Ok(true) => {
                ui.begin_run(target, None);
                glib::ControlFlow::Break
            }
            Ok(false) => {
                ui.set_buttons_sensitive(true);
                ui.prompt_password_and_start(target);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                ui.set_buttons_sensitive(true);
                glib::ControlFlow::Break
            }
        });
    }

    fn prompt_password_and_start(self: &Rc<Self>, target: UpdateTarget) {
        let Some(window) = self.root.root().and_downcast::<adw::ApplicationWindow>() else {
            return;
        };

        let dialog = adw::Dialog::builder()
            .title("管理者認証")
            .content_width(380)
            .build();

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 12);
        outer.set_margin_top(18);
        outer.set_margin_bottom(18);
        outer.set_margin_start(18);
        outer.set_margin_end(18);

        let heading = gtk::Label::new(Some("管理者パスワードを入力"));
        heading.add_css_class("title-3");
        heading.set_xalign(0.0);
        outer.append(&heading);

        let prompt_body = match target {
            UpdateTarget::SystemUpdate => format!(
                "「{}」と nixos-rebuild switch を実行するため、管理者パスワードを入力してください。",
                target.title()
            ),
            UpdateTarget::Flatpak => {
                "Flatpak（システム）アプリのアップデートを実行するため、管理者パスワードを入力してください。"
                    .to_string()
            }
            UpdateTarget::Rollback => {
                "直前の NixOS システム世代へロールバックするため、管理者パスワードを入力してください。"
                    .to_string()
            }
        };
        let body = gtk::Label::new(Some(&prompt_body));
        body.set_wrap(true);
        body.set_xalign(0.0);
        body.add_css_class("dimmed");
        outer.append(&body);

        let pw_entry = gtk::PasswordEntry::new();
        pw_entry.set_show_peek_icon(true);
        pw_entry.set_hexpand(true);
        pw_entry.set_placeholder_text(Some("パスワード"));
        outer.append(&pw_entry);

        let err_label = gtk::Label::new(None);
        err_label.set_wrap(true);
        err_label.set_xalign(0.0);
        err_label.add_css_class("error");
        err_label.set_visible(false);
        outer.append(&err_label);

        let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        btn_row.set_halign(gtk::Align::End);
        btn_row.set_margin_top(6);

        let cancel_btn = gtk::Button::with_label("キャンセル");
        let ok_btn = gtk::Button::with_label("認証して開始");
        ok_btn.add_css_class("suggested-action");

        btn_row.append(&cancel_btn);
        btn_row.append(&ok_btn);
        outer.append(&btn_row);

        dialog.set_child(Some(&outer));

        let dlg_cancel = dialog.clone();
        cancel_btn.connect_clicked(move |_| {
            dlg_cancel.close();
        });

        let verifying = Rc::new(Cell::new(false));
        let submit = {
            let ui = Rc::clone(self);
            let dialog = dialog.clone();
            let pw_entry = pw_entry.clone();
            let err_label = err_label.clone();
            let ok_btn = ok_btn.clone();
            let cancel_btn = cancel_btn.clone();
            let verifying = Rc::clone(&verifying);
            Rc::new(move || {
                if verifying.get() {
                    return;
                }
                let raw_pw = pw_entry.text().to_string();
                if raw_pw.is_empty() {
                    err_label.set_label("パスワードを入力してください。");
                    err_label.set_visible(true);
                    pw_entry.grab_focus();
                    return;
                }
                verifying.set(true);
                ok_btn.set_sensitive(false);
                cancel_btn.set_sensitive(false);
                pw_entry.set_sensitive(false);
                err_label.set_visible(false);

                let (tx, rx) = mpsc::channel::<Result<SecretPassword, String>>();
                std::thread::spawn(move || {
                    let secret = SecretPassword::new(raw_pw);
                    let res = verify_sudo_password(secret.as_str()).map(|()| secret);
                    let _ = tx.send(res);
                });

                let ui_cb = Rc::clone(&ui);
                let dlg_cb = dialog.clone();
                let pw_cb = pw_entry.clone();
                let err_cb = err_label.clone();
                let ok_cb = ok_btn.clone();
                let can_cb = cancel_btn.clone();
                let ver_cb = Rc::clone(&verifying);

                glib::timeout_add_local(Duration::from_millis(30), move || match rx.try_recv() {
                    Ok(Ok(secret)) => {
                        ver_cb.set(false);
                        dlg_cb.close();
                        ui_cb.begin_run(target, Some(secret));
                        glib::ControlFlow::Break
                    }
                    Ok(Err(msg)) => {
                        ver_cb.set(false);
                        ok_cb.set_sensitive(true);
                        can_cb.set_sensitive(true);
                        pw_cb.set_sensitive(true);
                        pw_cb.set_text("");
                        err_cb.set_label(&msg);
                        err_cb.set_visible(true);
                        pw_cb.grab_focus();
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        ver_cb.set(false);
                        ok_cb.set_sensitive(true);
                        can_cb.set_sensitive(true);
                        pw_cb.set_sensitive(true);
                        glib::ControlFlow::Break
                    }
                });
            })
        };

        let submit_btn = Rc::clone(&submit);
        ok_btn.connect_clicked(move |_| submit_btn());

        let submit_enter = Rc::clone(&submit);
        pw_entry.connect_activate(move |_| submit_enter());

        dialog.present(Some(&window));
        pw_entry.grab_focus();
    }
}

pub fn build_software_update_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_vexpand(true);
    root.set_hexpand(true);

    let page = adw::PreferencesPage::new();
    page.set_vexpand(true);

    // 1. System summary group
    let summary = collect_system_summary();
    let status_group = adw::PreferencesGroup::builder()
        .title("現在のシステム状態")
        .build();

    let profile_row = adw::ActionRow::builder()
        .title("適用プロファイル")
        .subtitle("nixos-rebuild switch の対象構成")
        .build();
    let profile_val = helpers::dim_value_label(&summary.profile_label, true, true, Some(28));
    profile_row.add_suffix(&profile_val);
    status_group.add(&profile_row);

    let nixpkgs_row = adw::ActionRow::builder()
        .title("nixpkgs リビジョン")
        .subtitle("/etc/nixos/flake.lock の現在の固定版")
        .build();
    let nixpkgs_val = helpers::dim_value_label(&summary.nixpkgs_label, true, true, Some(28));
    nixpkgs_row.add_suffix(&nixpkgs_val);
    status_group.add(&nixpkgs_row);

    let kernel_row = adw::ActionRow::builder()
        .title("Ringo カーネル")
        .subtitle("稼働中・次回起動・pkgs/linux-ringo/source.json の構成状態")
        .build();
    let kernel_val = helpers::dim_value_label(&summary.kernel_label, true, true, Some(36));
    kernel_row.add_suffix(&kernel_val);
    status_group.add(&kernel_row);

    let ringo_subtitle = match summary.host_mode {
        HostMode::ThinClient => "/etc/nixos/flake.lock の inputs.ringo 追従状況",
        HostMode::DevRepo => "/etc/nixos 開発リポジトリ（pkgs/・sources.json）の管理状況",
        HostMode::LegacyFullCopy => "pkgs/ レシピと sources.json の管理状況",
    };
    let ringo_row = adw::ActionRow::builder()
        .title("Ringo OS チャネル")
        .subtitle(ringo_subtitle)
        .build();
    let ringo_val = helpers::dim_value_label(&summary.ringo_packages_label, true, true, Some(36));
    ringo_row.add_suffix(&ringo_val);
    status_group.add(&ringo_row);

    page.add(&status_group);

    // 2. Mode-aware one-click update actions
    let targets = UpdateTarget::for_mode(summary.host_mode);
    let actions_group = adw::PreferencesGroup::builder()
        .title("ソフトウェアアップデート")
        .description("各項目をクリックすると、更新から nixos-rebuild switch の反映まで自動で完了します")
        .build();

    let mut action_buttons = Vec::with_capacity(targets.len());
    let mut target_buttons: Vec<(UpdateTarget, gtk::Button)> = Vec::new();

    for &target in targets {
        let row = adw::ActionRow::builder()
            .title(target.title())
            .subtitle(target.subtitle_for_mode(summary.host_mode))
            .build();
        let icon = gtk::Image::from_icon_name(target.icon_name());
        icon.set_pixel_size(18);
        row.add_prefix(&icon);

        let btn = gtk::Button::with_label(target.button_label());
        btn.set_valign(gtk::Align::Center);
        btn.add_css_class("software-update-action-btn");
        if target.is_primary() {
            btn.add_css_class("suggested-action");
        } else if target.is_destructive() {
            btn.add_css_class("destructive-action");
        }
        row.add_suffix(&btn);
        actions_group.add(&row);

        action_buttons.push(btn.clone());
        target_buttons.push((target, btn));
    }

    page.add(&actions_group);

    // 3. Running progress seek bar + live terminal output
    let runner_group = adw::PreferencesGroup::builder()
        .title("進行状況とターミナル出力")
        .build();
    runner_group.set_visible(false);

    let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    card.add_css_class("software-update-console-card");

    // Header row
    let header_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header_row.set_valign(gtk::Align::Center);

    let runner_icon = gtk::Image::from_icon_name("emblem-synchronizing-symbolic");
    runner_icon.set_pixel_size(16);
    header_row.append(&runner_icon);

    let runner_title = gtk::Label::new(Some("待機中"));
    runner_title.add_css_class("software-update-runner-title");
    runner_title.set_xalign(0.0);
    runner_title.set_hexpand(true);
    header_row.append(&runner_title);

    let runner_badge = gtk::Label::new(Some("実行中"));
    runner_badge.add_css_class("software-update-badge");
    header_row.append(&runner_badge);

    let copy_btn = gtk::Button::with_label("コピー");
    copy_btn.add_css_class("software-update-mini-btn");
    copy_btn.set_tooltip_text(Some("ターミナル出力をクリップボードへコピー"));
    header_row.append(&copy_btn);

    let cancel_btn = gtk::Button::with_label("中止");
    cancel_btn.add_css_class("software-update-mini-btn");
    cancel_btn.add_css_class("destructive-action");
    cancel_btn.set_visible(false);
    header_row.append(&cancel_btn);

    card.append(&header_row);

    // Progress meta row (phase label + percentage)
    let progress_meta = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let phase_label = gtk::Label::new(Some("準備中…"));
    phase_label.add_css_class("software-update-phase-label");
    phase_label.set_xalign(0.0);
    phase_label.set_hexpand(true);
    phase_label.set_ellipsize(pango::EllipsizeMode::End);
    progress_meta.append(&phase_label);

    let percent_label = gtk::Label::new(Some("0%"));
    percent_label.add_css_class("software-update-percent-label");
    progress_meta.append(&percent_label);
    card.append(&progress_meta);

    // Progress seek bar
    let progress_bar = gtk::ProgressBar::new();
    progress_bar.set_hexpand(true);
    progress_bar.set_fraction(0.0);
    progress_bar.add_css_class("software-update-progress");
    card.append(&progress_bar);

    // Live terminal console directly below the progress bar
    let console = TerminalConsole::new();
    card.append(&console.scroller);

    runner_group.add(&card);
    page.add(&runner_group);

    let state = Rc::new(UpdateUiState {
        root: root.clone(),
        profile_val,
        nixpkgs_val,
        kernel_val,
        ringo_val,
        action_buttons,
        runner_group,
        runner_title,
        runner_badge,
        runner_icon,
        phase_label,
        percent_label,
        progress_bar,
        cancel_btn: cancel_btn.clone(),
        console,
        running: Cell::new(false),
        active_job: RefCell::new(None),
    });

    for (target, btn) in target_buttons {
        let st = Rc::clone(&state);
        btn.connect_clicked(move |_| {
            st.request_start(target);
        });
    }

    let st_copy = Rc::clone(&state);
    copy_btn.connect_clicked(move |btn| {
        let text = st_copy.console.plain_text();
        if let Some(display) = gtk::gdk::Display::default() {
            display.clipboard().set_text(&text);
            btn.set_label("コピー済み");
            let btn_reset = btn.clone();
            glib::timeout_add_local_once(Duration::from_millis(1400), move || {
                btn_reset.set_label("コピー");
            });
        }
    });

    let st_cancel = Rc::clone(&state);
    cancel_btn.connect_clicked(move |btn| {
        if let Some(job) = st_cancel.active_job.borrow().as_ref() {
            job.cancel.store(true, Ordering::Relaxed);
            if let Ok(slot) = job.active_pid.lock() {
                if let Some(pid) = *slot {
                    unsafe {
                        let _ = libc::kill(-pid, libc::SIGTERM);
                        let _ = libc::kill(pid, libc::SIGTERM);
                    }
                }
            }
            btn.set_sensitive(false);
            btn.set_label("中止中…");
            st_cancel.phase_label.set_label("処理を中止しています…");
        }
    });

    root.append(&page);
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_stream_decoder_handles_split_multibyte_chars() {
        let mut dec = Utf8StreamDecoder::default();
        let src = "アップデート完了🎉".as_bytes();
        let mut rebuilt = String::new();
        for chunk in src.chunks(2) {
            rebuilt.push_str(&dec.push(chunk));
        }
        rebuilt.push_str(&dec.flush());
        assert_eq!(rebuilt, "アップデート完了🎉");
    }

    #[test]
    fn ansi_parser_handles_split_csi_colors_cr_and_osc() {
        let mut parser = AnsiStreamParser::new();
        let ev1 = parser.feed("hello \x1b[1;");
        let ev2 = parser.feed("32mworld\x1b[0m\r\x1b[2K\x1b]0;title\x07next\n");

        let mut all = ev1;
        all.extend(ev2);
        assert_eq!(
            all,
            vec![
                TerminalEvent::Append {
                    text: "hello ".into(),
                    style: AnsiStyle::default(),
                },
                TerminalEvent::Append {
                    text: "world".into(),
                    style: AnsiStyle {
                        fg: Some(2),
                        bold: true,
                        dim: false,
                    },
                },
                TerminalEvent::CarriageReturn,
                TerminalEvent::ClearCurrentLine,
                TerminalEvent::Append {
                    text: "next".into(),
                    style: AnsiStyle::default(),
                },
                TerminalEvent::Newline,
            ]
        );
    }

    #[test]
    fn progress_tracker_parses_flatpak_and_nixos_rebuild_monotonically() {
        let mut tr = ProgressTracker::new();
        let p0 = tr.begin_phase(0.0, 0.4, PhaseKind::Flatpak);
        assert!((p0 - 0.0).abs() < 1e-6);
        let p1 = tr.feed_line("Updating 1/2… 50%");
        assert!(p1 > 0.15 && p1 <= 0.4);
        let p2 = tr.feed_line("Updating 2/2… 20%");
        assert!(p2 >= p1, "progress should be monotonic");
        let p3 = tr.finish_phase();
        assert!((p3 - 0.4).abs() < 1e-6);

        let r0 = tr.begin_phase(0.4, 1.0, PhaseKind::NixosRebuild);
        assert!((r0 - 0.4).abs() < 1e-6);
        let r1 = tr.feed_line("building the system configuration...");
        let r2 = tr.feed_line("these 4 derivations will be built:");
        let r3 = tr.feed_line("[1/2/4 built, 5/10 copied (100.0/200.0 MiB)]");
        let r4 = tr.feed_line("activating the configuration...");
        let r5 = tr.feed_line("restarting the following units: foo.service");
        let r6 = tr.complete();
        assert!(r1 >= r0);
        assert!(r2 >= r1);
        assert!(r3 > r2);
        assert!(r4 > r3);
        assert!(r5 > r4);
        assert!((r6 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn parse_package_update_check_extracts_only_updates() {
        let sample = "\
claude-desktop: 19.9903.1 -> 19.9904.0 (update)
foo-tool: 1.2.3 -> 1.2.3 (current)
old-pkg: 2.0.0 -> 1.9.0 (older)
bar-app: 0.5.0 -> 0.6.0 (update)
";
        assert_eq!(
            parse_package_update_check_output(sample),
            vec!["claude-desktop".to_string(), "bar-app".to_string()]
        );
    }

    #[test]
    fn flake_target_and_lock_summary_parsing() {
        assert_eq!(
            resolve_flake_target_from_json(Some(r#"{"spModeEnabled": true}"#), None).0,
            "#ringo-sp"
        );
        assert_eq!(
            resolve_flake_target_from_json(Some(r#"{"spModeEnabled": false}"#), None).0,
            "#ringo"
        );
        assert_eq!(
            resolve_flake_target_from_json(None, Some(r#"{"spModeEnabled": true}"#)).0,
            "#ringo-sp"
        );
        assert_eq!(resolve_flake_target_from_json(None, None).0, "#nixos");

        let lock = r#"{
            "nodes": {
                "nixpkgs": {
                    "locked": {
                        "lastModified": 1765843200,
                        "rev": "23bf3288d87fd6d46b0f2ef6e7050b770839f5d6"
                    }
                }
            }
        }"#;
        let (rev, ts) = parse_flake_lock_summary(lock).expect("parsed lock");
        assert_eq!(rev, "23bf328");
        assert_eq!(ts, Some(1765843200));
    }

    #[test]
    fn update_target_list_contains_all_three_items() {
        let titles: Vec<&str> = UpdateTarget::ALL.iter().map(|t| t.title()).collect();
        assert_eq!(
            titles,
            vec![
                "システムアップデート（推奨）",
                "Flatpak",
                "前の世代へ戻す（ロールバック）",
            ]
        );
    }

    #[test]
    fn pty_command_exits_cleanly_without_deadlock() {
        let cancel = Arc::new(AtomicBool::new(false));
        let active_pid = Arc::new(Mutex::new(None));
        let chunks = Arc::new(Mutex::new(Vec::<u8>::new()));
        let chunks_cb = Arc::clone(&chunks);
        let started = Instant::now();

        let out = run_command_in_pty(
            "/bin/sh",
            &[
                "-c".to_string(),
                "printf 'hello stdout\\n'; printf 'hello stderr\\n' >&2".to_string(),
            ],
            None,
            None,
            false,
            &cancel,
            &active_pid,
            move |bytes| {
                if let Ok(mut buf) = chunks_cb.lock() {
                    buf.extend_from_slice(bytes);
                }
            },
        )
        .expect("pty command should succeed");

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "pty command took too long: {:?}",
            started.elapsed()
        );
        assert_eq!(out.exit_code, 0);
        assert!(out.plain_output.contains("hello stdout"));
        assert!(out.plain_output.contains("hello stderr"));
        let streamed = String::from_utf8_lossy(&chunks.lock().unwrap()).into_owned();
        assert!(streamed.contains("hello stdout"));
        assert!(streamed.contains("hello stderr"));
    }

    #[test]
    fn pty_command_with_stdin_payload_and_nonzero_exit() {
        let cancel = Arc::new(AtomicBool::new(false));
        let active_pid = Arc::new(Mutex::new(None));
        let started = Instant::now();

        let out = run_command_in_pty(
            "/bin/sh",
            &[
                "-c".to_string(),
                "IFS= read -r line; printf 'got=%s\\n' \"$line\"; exit 7".to_string(),
            ],
            None,
            Some("secret-token"),
            false,
            &cancel,
            &active_pid,
            |_| {},
        )
        .expect("pty command with stdin should return exit code");

        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(out.exit_code, 7);
        assert!(out.plain_output.contains("got=secret-token"));
    }

    #[test]
    fn ringo_upstream_summary_and_sync_progress() {
        let cfg = r#"{"packages": {"a": {}, "b": {}}}"#;
        let src = r#"{"claude-desktop": {"version": "19.56994.1"}}"#;
        let meta = r#"{"schemaVersion": 1, "repo": "https://github.com/hatake716/ringo", "branch": "main", "rev": "aa92c5f505a8d683ab533875c6f8f8cd77edb35a"}"#;
        let label = parse_ringo_packages_summary(Some(cfg), Some(src), Some(meta));
        assert!(label.starts_with("ringo@aa92c5f · "));
        assert!(label.contains("全 2 件"));
        assert!(label.contains("claude-desktop 19.56994.1"));

        let mut tr = ProgressTracker::new();
        let s0 = tr.begin_phase(0.0, 0.2, PhaseKind::RingoSync);
        let s1 = tr.feed_line("Ringo 独自パッケージ同期完了 (https://github.com/hatake716/ringo @ main): initial → aa92c5f505a8");
        assert!(s1 > s0 && s1 <= 0.2);
    }

    #[test]
    fn extract_built_store_path_and_update_all_progress() {
        let out = "warning: Git tree '/etc/nixos' is dirty\n/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-nixos-system-ringo-27.05\n/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-extra with space\n";
        assert_eq!(
            extract_built_store_path(out).as_deref(),
            Some("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-nixos-system-ringo-27.05")
        );
        assert_eq!(extract_built_store_path("no store path here\n"), None);

        let mut tr = ProgressTracker::new();
        tr.begin_phase(0.0, 1.0, PhaseKind::PackageUpdate);
        let p_val = tr.feed_line("Validated 49 packages; 1 automatic source locks");
        let p_row = tr.feed_line("claude-desktop: 19.56994.1 -> 19.56994.1 (current)");
        let p_done = tr.feed_line("No source-lock changes");
        assert!(p_val < p_row && p_row < p_done && p_done <= 0.96);
    }

    #[test]
    fn detects_sync_ringo_dev_repo_skip_output() {
        assert!(sync_ringo_skipped_dev_repo(
            "開発元リポジトリ (public-sync 検出) のため、公開リポジトリ (https://github.com/hatake716/ringo) からのソース上書き同期をスキップしました。\n"
        ));
        assert!(!sync_ringo_skipped_dev_repo(
            "Ringo 独自パッケージ同期完了 (https://github.com/hatake716/ringo @ main): initial → aa92c5f505a8\n"
        ));
        assert!(!sync_ringo_skipped_dev_repo(
            "Ringo リポジトリ (https://github.com/hatake716/ringo @ main aa92c5f505a8) は既に最新です。\n"
        ));
    }

    #[test]
    fn pty_progress_bar_and_drv_lines_extract_real_store_path() {
        let raw = concat!(
            "\x1b[?25lbuilding \x1b[1m/nix/store/11111111111111111111111111111111-nixos-system-ringo-27.05.drv\x1b[0m",
            "\x1b[K\r\x1b[K",
            "building \x1b[1mnixos-system-ringo-27.05.20261216.23bf328\x1b[0m\x1b[0m\x1b[K\r\x1b[K\x1b[?25h",
            "/nix/store/s929i9n19737r4z7vzap71kq1sbhb2hw-nixos-system-ringo-27.05.20261216.23bf328\r\n",
            "building \x1b[1m/nix/store/22222222222222222222222222222222-other.drv\x1b[0m\r\n",
        );
        let plain = strip_ansi(raw);
        assert_eq!(
            extract_built_store_path(&plain).as_deref(),
            Some("/nix/store/s929i9n19737r4z7vzap71kq1sbhb2hw-nixos-system-ringo-27.05.20261216.23bf328")
        );

        let mut parser = AnsiStreamParser::new();
        let mut streamed = String::new();
        let split_at = raw.find("\x1b[?25h").unwrap() + 3;
        push_plain_events(&mut parser, &mut streamed, &raw[..split_at]);
        push_plain_events(&mut parser, &mut streamed, &raw[split_at..]);
        assert_eq!(
            extract_built_store_path(&streamed).as_deref(),
            Some("/nix/store/s929i9n19737r4z7vzap71kq1sbhb2hw-nixos-system-ringo-27.05.20261216.23bf328")
        );

        assert_eq!(
            extract_built_store_path(
                "/nix/store/11111111111111111111111111111111-foo.drv\n/nix/store/11111111111111111111111111111111\n"
            ),
            None
        );
    }

    #[test]
    fn offline_network_error_hint_triggers_only_on_network_failures() {
        let base = "同期に失敗しました（終了コード: 1）".to_string();
        let dns_err = format_step_error(
            base.clone(),
            "error: error sending request for url (https://codeload.github.com/hatake716/ringo/tar.gz/main): client error (Connect): dns error: failed to lookup address information: Temporary failure in name resolution",
        );
        assert!(dns_err.contains("ネットワーク接続を確認"));

        let curl_err = format_step_error(
            base.clone(),
            "fatal: unable to access 'https://github.com/NixOS/nixpkgs/': Could not resolve host: github.com",
        );
        assert!(curl_err.contains("ネットワーク接続を確認"));

        let other_err = format_step_error(
            base.clone(),
            "error: hash mismatch in fixed-output derivation",
        );
        assert_eq!(other_err, base);
    }

    #[test]
    fn host_mode_detection_and_unified_targets() {
        let unique = format!("ringo-host-mode-test-{}", std::process::id());
        let base = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&base);

        let expected = &[
            UpdateTarget::SystemUpdate,
            UpdateTarget::Flatpak,
            UpdateTarget::Rollback,
        ];

        // 1. ThinClient via flake.nix (`ringo.lib.mkHost`)
        let thin_dir = base.join("thin");
        std::fs::create_dir_all(&thin_dir).unwrap();
        std::fs::write(
            thin_dir.join("flake.nix"),
            "{ inputs.ringo.url = \"github:hatake716/ringo/stable\"; outputs = { ringo, ... }: ringo.lib.mkHost { hostDir = ./.; }; }\n",
        )
        .unwrap();
        assert_eq!(detect_host_mode(&thin_dir), HostMode::ThinClient);
        assert_eq!(UpdateTarget::for_mode(HostMode::ThinClient), expected);
        assert!(UpdateTarget::SystemUpdate
            .subtitle_for_mode(HostMode::ThinClient)
            .contains("stable"));

        // 2. DevRepo via public-sync/sync.py
        let dev_dir = base.join("dev");
        std::fs::create_dir_all(dev_dir.join("public-sync")).unwrap();
        std::fs::write(dev_dir.join("public-sync/sync.py"), "#!/usr/bin/env python3\n").unwrap();
        assert_eq!(detect_host_mode(&dev_dir), HostMode::DevRepo);
        assert_eq!(UpdateTarget::for_mode(HostMode::DevRepo), expected);
        assert!(UpdateTarget::SystemUpdate
            .subtitle_for_mode(HostMode::DevRepo)
            .contains("nixpkgs"));
        assert!(UpdateTarget::SystemUpdate
            .subtitle_for_mode(HostMode::DevRepo)
            .contains("Ringo独自パッケージ"));

        // 3. LegacyFullCopy fallback
        let leg_dir = base.join("legacy");
        std::fs::create_dir_all(&leg_dir).unwrap();
        std::fs::write(leg_dir.join("flake.nix"), "{ inputs.nixpkgs.url = \"x\"; outputs = {}: {}; }\n").unwrap();
        assert_eq!(detect_host_mode(&leg_dir), HostMode::LegacyFullCopy);
        assert_eq!(UpdateTarget::for_mode(HostMode::LegacyFullCopy), expected);
        assert!(UpdateTarget::SystemUpdate
            .subtitle_for_mode(HostMode::LegacyFullCopy)
            .contains("hatake716/ringo"));

        // 4. Channel label formatting for DevRepo vs LegacyFullCopy
        let cfg = r#"{"packages": {"a": {}, "b": {}}}"#;
        let src = r#"{"claude-desktop": {"version": "20.3155.1"}}"#;
        let dev_label = format_non_thin_channel_label(HostMode::DevRepo, Some(cfg), Some(src), None);
        assert!(dev_label.starts_with("開発元 · "), "got: {dev_label}");
        let leg_label =
            format_non_thin_channel_label(HostMode::LegacyFullCopy, Some(cfg), Some(src), None);
        assert!(!leg_label.starts_with("開発元 · "), "got: {leg_label}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn thin_client_lock_summary_and_diff_handle_iso_seed_and_github() {
        let iso_lock = r#"{
            "nodes": {
                "nixpkgs": { "locked": { "lastModified": 0, "path": "/nix/store/aaa-source", "type": "path" } },
                "ringo": {
                    "inputs": { "nixpkgs": "nixpkgs" },
                    "locked": { "lastModified": 1, "path": "/nix/store/bbb-ringo", "type": "path" },
                    "original": { "owner": "hatake716", "ref": "stable", "repo": "ringo", "type": "github" }
                },
                "root": { "inputs": { "ringo": "ringo" } }
            },
            "root": "root"
        }"#;
        let sum_iso = parse_thin_client_lock_summary(iso_lock).unwrap();
        assert!(sum_iso.ringo_label.contains("stable"));
        assert!(sum_iso.ringo_label.contains("ISO 初期版"));
        assert!(sum_iso.nixpkgs_label.contains("ISO 同梱版"));

        let gh_lock = r#"{
            "nodes": {
                "nixpkgs": { "locked": { "lastModified": 1765843200, "rev": "23bf3288d87fd6d46b0f2ef6e7050b770839f5d6", "type": "github" } },
                "ringo": {
                    "inputs": { "nixpkgs": "nixpkgs" },
                    "locked": { "lastModified": 1766700000, "rev": "abcdef1234567890abcdef1234567890abcdef12", "type": "github" },
                    "original": { "owner": "hatake716", "ref": "stable", "repo": "ringo", "type": "github" }
                },
                "root": { "inputs": { "ringo": "ringo" } }
            },
            "root": "root"
        }"#;
        let sum_gh = parse_thin_client_lock_summary(gh_lock).unwrap();
        assert!(sum_gh.ringo_label.starts_with("stable · "));
        assert!(sum_gh.ringo_label.contains("abcdef1"));
        assert!(sum_gh.nixpkgs_label.contains("23bf328"));

        let diffs = format_flake_lock_diff(iso_lock, gh_lock);
        assert!(diffs.iter().any(|d| d.contains("ringo: ISO初期版 → abcdef123456")));
        assert!(diffs.iter().any(|d| d.contains("nixpkgs: ISO初期版 → 23bf3288d87f")));
    }

    #[test]
    fn detects_heavy_builds_and_stages_thin_host_cleanly() {
        let dry_out = "\
this derivation will be built:
  /nix/store/11111111111111111111111111111111-nixos-system-ringo-27.05.drv
these 11 derivations will be built:
  /nix/store/22222222222222222222222222222222-etc.drv
  /nix/store/33333333333333333333333333333333-linux-ringo-7.4.0.drv
  /nix/store/44444444444444444444444444444444-ringo-shell-rs-0.1.0.drv
  /nix/store/55555555555555555555555555555555-ringo-shell-rs_fish-completions.drv
  /nix/store/66666666666666666666666666666666-ringo-shell-rs-fish-completions.drv
  /nix/store/77777777777777777777777777777777-linux-ringo-7.4.0-modules.drv
  /nix/store/88888888888888888888888888888888-linux-ringo-7.4.0-modules-shrunk.drv
  /nix/store/99999999999999999999999999999999-initrd-linux-ringo-7.4.0.drv
  /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-unit-ringo-shell-rs.service.drv
  /nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-chromium-159.0.8154.112.drv
  /nix/store/cccccccccccccccccccccccccccccccc-chromium-unwrapped-159.0.8154.112.drv
these 2 paths will be fetched:
  /nix/store/55555555555555555555555555555555-foo
";
        let heavy = detect_heavy_local_builds(dry_out);
        assert_eq!(
            heavy,
            vec![
                "linux-ringo-7.4.0",
                "ringo-shell-rs-0.1.0",
                "chromium-unwrapped-159.0.8154.112",
            ]
        );

        let unique = format!("ringo-stage-copy-test-{}", std::process::id());
        let base = std::env::temp_dir().join(unique);
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(src.join("flake.nix"), "{}\n").unwrap();
        std::fs::write(src.join("local.nix"), "{ }: {}\n").unwrap();
        std::fs::write(src.join("result-old"), "ignored\n").unwrap();

        copy_host_flake_for_staging(&src, &dst).unwrap();
        assert!(dst.join("flake.nix").is_file());
        assert!(dst.join("local.nix").is_file());
        assert!(!dst.join(".git").exists());
        assert!(!dst.join("result-old").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn prebuild_lock_reuse_applies_fresh_rejects_stale_and_rejects_downgrade() {
        let unique = format!("ringo-prebuild-reuse-test-{}", std::process::id());
        let base = std::env::temp_dir().join(unique);
        let nixos_dir = base.join("nixos");
        let state_dir = base.join("state");
        std::fs::create_dir_all(nixos_dir.join("pkgs")).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        let mk_lock = |np_lm: u64, hm_lm: u64, kern_lm: u64, tag: &str| -> String {
            format!(
                r#"{{
  "nodes": {{
    "nixpkgs": {{ "locked": {{ "lastModified": {np_lm}, "rev": "np-{tag}" }} }},
    "home-manager": {{ "locked": {{ "lastModified": {hm_lm}, "rev": "hm-{tag}" }} }},
    "nixpkgs-kernel": {{ "locked": {{ "lastModified": {kern_lm}, "rev": "kern-{tag}" }} }}
  }}
}}"#
            )
        };

        let cur_lock = mk_lock(1000, 1000, 1000, "cur");
        let pre_lock_fresh = mk_lock(2000, 2000, 1000, "pre");
        std::fs::write(nixos_dir.join("flake.lock"), &cur_lock).unwrap();
        std::fs::write(
            nixos_dir.join("pkgs/sources.json"),
            r#"{"claude-desktop":{"version":"20.1.0"}}"#,
        )
        .unwrap();
        std::fs::write(state_dir.join("flake.lock"), &pre_lock_fresh).unwrap();
        std::fs::write(
            state_dir.join("sources.json"),
            r#"{"claude-desktop":{"version":"20.2.0"}}"#,
        )
        .unwrap();
        std::fs::write(state_dir.join("timestamp_epoch"), "10000").unwrap();

        // 1. Stale prebuild lock (> max_age) is skipped without modifying flake.lock.
        let stale = try_apply_fresh_prebuild_lock(&nixos_dir, &state_dir, 10000 + 72 * 3600 + 1, 72 * 3600).unwrap();
        assert!(stale.is_none());
        assert!(std::fs::read_to_string(nixos_dir.join("flake.lock"))
            .unwrap()
            .contains("np-cur"));

        // 2. Downgrade on any input (e.g., newer nixpkgs-kernel on disk) is rejected.
        std::fs::write(nixos_dir.join("flake.lock"), mk_lock(1000, 1000, 1500, "newer-kern")).unwrap();
        let downgrade = try_apply_fresh_prebuild_lock(&nixos_dir, &state_dir, 10500, 72 * 3600).unwrap();
        assert!(downgrade.is_none());
        assert!(std::fs::read_to_string(nixos_dir.join("flake.lock"))
            .unwrap()
            .contains("kern-newer-kern"));

        // 3. Fresh and non-downgrading prebuild lock + newer sources.json are applied atomically.
        std::fs::write(nixos_dir.join("flake.lock"), &cur_lock).unwrap();
        let applied = try_apply_fresh_prebuild_lock(&nixos_dir, &state_dir, 10500, 72 * 3600).unwrap();
        assert!(applied.is_some());
        assert!(std::fs::read_to_string(nixos_dir.join("flake.lock"))
            .unwrap()
            .contains("np-pre"));
        assert!(std::fs::read_to_string(nixos_dir.join("pkgs/sources.json"))
            .unwrap()
            .contains("20.2.0"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn kernel_source_label_and_summary_formatting() {
        assert_eq!(
            parse_kernel_source_label(r#"{"version":"7.4.1","localVersion":"-ringo4"}"#).as_deref(),
            Some("7.4.1-ringo4")
        );
        assert_eq!(parse_kernel_source_label(r#"{"version":""}"#), None);

        assert_eq!(
            format_kernel_summary(
                Some("7.4.0-ringo4"),
                Some("7.4.0-ringo4"),
                Some("7.4.0-ringo4"),
            ),
            "7.4.0-ringo4"
        );
        assert_eq!(
            format_kernel_summary(
                Some("7.4.0-ringo4"),
                Some("7.4.1-ringo4"),
                Some("7.4.1-ringo4"),
            ),
            "稼働中 7.4.0-ringo4 → 次回起動 7.4.1-ringo4"
        );
        assert_eq!(
            format_kernel_summary(
                Some("7.4.0-ringo4"),
                Some("7.4.0-ringo4"),
                Some("7.4.1-ringo4"),
            ),
            "稼働中 7.4.0-ringo4（構成 7.4.1-ringo4）"
        );

        let mut tr = ProgressTracker::new();
        let s0 = tr.begin_phase(0.04, 0.10, PhaseKind::KernelSync);
        let s1 = tr.feed_line("カーネル定義は最新です: 7.4.0-ringo4");
        assert!(s1 > s0 && s1 <= 0.10);
    }
}
