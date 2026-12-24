//! Declarative NixOS Flatpak management backend for Ringo Software.
//!
//! Instead of running imperative `flatpak install` / `flatpak uninstall` /
//! `flatpak remote-add` / `flatpak remote-delete` commands (which `nix-flatpak`
//! reverts on the next activation), mutations are written atomically to
//! `/etc/nixos/flatpak-apps.json` and applied via `nix build` +
//! `nixos-rebuild switch`, with automatic rollback on failure or cancellation.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::flatpak;
use crate::model::InstallScope;

const DEFAULT_NIXOS_DIR: &str = "/etc/nixos";
const ACTIVE_DECLARED_PATH: &str = "/etc/ringo/flatpak-declared.json";
const ACTIVE_SP_CONFIG_PATH: &str = "/etc/ringo/sp-mode-active.json";
const MANIFEST_FILENAME: &str = "flatpak-apps.json";
const SUDO_BIN: &str = "/run/wrappers/bin/sudo";
const NIX_BIN: &str = "/run/current-system/sw/bin/nix";
const NIXOS_REBUILD_BIN: &str = "/run/current-system/sw/bin/nixos-rebuild";
const APPLY_BIN: &str = "/run/current-system/sw/bin/ringo-flatpak-apply";
const SYSTEMCTL_BIN: &str = "/run/current-system/sw/bin/systemctl";
const JOURNALCTL_BIN: &str = "/run/current-system/sw/bin/journalctl";
const FLATPAK_BIN: &str = "/run/current-system/sw/bin/flatpak";
const GIT_BIN: &str = "/run/current-system/sw/bin/git";
const BUILTIN_FLATHUB_REMOTE: &str = "flathub";

/// Sensitive password wrapper that scrubs its backing buffer on drop.
pub struct SecretPassword {
    bytes: Vec<u8>,
}

impl SecretPassword {
    pub fn new(raw: String) -> Self {
        Self {
            bytes: raw.into_bytes(),
        }
    }

    pub fn as_str(&self) -> &str {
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

fn resolve_executable(preferred: &str, fallback: &str) -> String {
    if Path::new(preferred).is_file() {
        preferred.to_string()
    } else {
        fallback.to_string()
    }
}

pub fn check_sudo_nopasswd() -> bool {
    let sudo = resolve_executable(SUDO_BIN, "sudo");
    Command::new(sudo)
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn verify_sudo_password(password: &str) -> Result<(), String> {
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

pub fn nixos_dir() -> PathBuf {
    std::env::var_os("RINGO_NIXOS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_NIXOS_DIR))
}

pub fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILENAME)
}

pub fn resolve_flake_target(dir: &Path) -> (&'static str, &'static str) {
    let overrides_raw = fs::read_to_string(dir.join("sp-mode-overrides.json")).ok();
    let active_raw = fs::read_to_string(ACTIVE_SP_CONFIG_PATH).ok();
    resolve_flake_target_from_json(overrides_raw.as_deref(), active_raw.as_deref())
}

pub fn resolve_flake_target_from_json(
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

fn default_schema_version() -> u32 {
    1
}

fn default_origin() -> String {
    BUILTIN_FLATHUB_REMOTE.to_string()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredAppEntry {
    pub app_id: String,
    pub origin: String,
}

impl DeclaredAppEntry {
    pub fn new(app_id: impl Into<String>, origin: impl Into<String>) -> Self {
        let orig = origin.into();
        Self {
            app_id: app_id.into(),
            origin: if orig.trim().is_empty() {
                default_origin()
            } else {
                orig.trim().to_string()
            },
        }
    }
}

impl<'de> Deserialize<'de> for DeclaredAppEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct EntryVisitor;

        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = DeclaredAppEntry;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a Flatpak app ID string or an object { appId, origin }")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(DeclaredAppEntry::new(v.trim(), default_origin()))
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut app_id: Option<String> = None;
                let mut origin: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "appId" | "app_id" => {
                            app_id = Some(map.next_value::<String>()?);
                        }
                        "origin" => {
                            origin = map.next_value::<Option<String>>()?;
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                let id = app_id.ok_or_else(|| de::Error::missing_field("appId"))?;
                Ok(DeclaredAppEntry::new(
                    id.trim(),
                    origin.unwrap_or_else(default_origin),
                ))
            }
        }

        deserializer.deserialize_any(EntryVisitor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredRemoteEntry {
    pub name: String,
    pub location: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FlatpakAppsManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub user_apps: Vec<DeclaredAppEntry>,
    pub system_apps: Vec<DeclaredAppEntry>,
    pub excluded_user_apps: Vec<String>,
    pub excluded_system_apps: Vec<String>,
    pub user_remotes: Vec<DeclaredRemoteEntry>,
    pub system_remotes: Vec<DeclaredRemoteEntry>,
}

impl Default for FlatpakAppsManifest {
    fn default() -> Self {
        Self {
            schema_version: 1,
            user_apps: Vec::new(),
            system_apps: Vec::new(),
            excluded_user_apps: Vec::new(),
            excluded_system_apps: Vec::new(),
            user_remotes: Vec::new(),
            system_remotes: Vec::new(),
        }
    }
}

impl FlatpakAppsManifest {
    pub fn canonicalize(&mut self) {
        if self.schema_version == 0 {
            self.schema_version = 1;
        }
        let norm_apps = |apps: &mut Vec<DeclaredAppEntry>| {
            apps.sort_by(|a, b| a.app_id.cmp(&b.app_id));
            apps.dedup_by(|a, b| a.app_id == b.app_id);
        };
        let norm_ids = |ids: &mut Vec<String>| {
            ids.sort();
            ids.dedup();
        };
        let norm_remotes = |remotes: &mut Vec<DeclaredRemoteEntry>| {
            remotes.sort_by(|a, b| a.name.cmp(&b.name));
            remotes.dedup_by(|a, b| a.name == b.name);
        };
        norm_apps(&mut self.user_apps);
        norm_apps(&mut self.system_apps);
        norm_ids(&mut self.excluded_user_apps);
        norm_ids(&mut self.excluded_system_apps);
        norm_remotes(&mut self.user_remotes);
        norm_remotes(&mut self.system_remotes);
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (
            self.user_apps.len() + self.system_apps.len(),
            self.excluded_user_apps.len() + self.excluded_system_apps.len(),
            self.user_remotes.len() + self.system_remotes.len(),
        )
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActiveFlatpakDeclared {
    pub profile_user_apps: Vec<String>,
    pub profile_system_apps: Vec<String>,
    pub effective_user_apps: Vec<String>,
    pub effective_system_apps: Vec<String>,
    pub manifest_user_apps: Vec<DeclaredAppEntry>,
    pub manifest_system_apps: Vec<DeclaredAppEntry>,
    pub excluded_user_apps: Vec<String>,
    pub excluded_system_apps: Vec<String>,
    pub user_remotes: Vec<DeclaredRemoteEntry>,
    pub system_remotes: Vec<DeclaredRemoteEntry>,
    pub builtin_remotes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredSource {
    Profile,
    StoreManifest,
}

#[derive(Clone, Debug)]
pub struct DeclaredState {
    pub declared_ids: HashSet<String>,
    pub sources: HashMap<String, DeclaredSource>,
    pub builtin_remotes: HashSet<String>,
    /// `(manifest_added_apps, excluded_profile_apps, custom_remotes)`
    pub manifest_counts: (usize, usize, usize),
}

impl Default for DeclaredState {
    fn default() -> Self {
        let mut builtin_remotes = HashSet::new();
        builtin_remotes.insert(BUILTIN_FLATHUB_REMOTE.to_string());
        Self {
            declared_ids: HashSet::new(),
            sources: HashMap::new(),
            builtin_remotes,
            manifest_counts: (0, 0, 0),
        }
    }
}

pub fn load_manifest(dir: &Path) -> FlatpakAppsManifest {
    let p = manifest_path(dir);
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<FlatpakAppsManifest>(&s).ok())
        .map(|mut m| {
            m.canonicalize();
            m
        })
        .unwrap_or_default()
}

pub fn load_active_declared() -> Option<ActiveFlatpakDeclared> {
    let raw = fs::read_to_string(ACTIVE_DECLARED_PATH).ok()?;
    serde_json::from_str::<ActiveFlatpakDeclared>(&raw).ok()
}

pub fn load_declared_state(dir: &Path) -> DeclaredState {
    let mut state = DeclaredState::default();
    let manifest = load_manifest(dir);
    state.manifest_counts = manifest.counts();

    if let Some(active) = load_active_declared() {
        for r in &active.builtin_remotes {
            state.builtin_remotes.insert(r.clone());
        }
        for id in active
            .effective_user_apps
            .iter()
            .chain(active.effective_system_apps.iter())
        {
            state.declared_ids.insert(id.clone());
            state.sources.insert(id.clone(), DeclaredSource::Profile);
        }
        for entry in active
            .manifest_user_apps
            .iter()
            .chain(active.manifest_system_apps.iter())
        {
            state.declared_ids.insert(entry.app_id.clone());
            state
                .sources
                .insert(entry.app_id.clone(), DeclaredSource::StoreManifest);
        }
        for entry in manifest.user_apps.iter().chain(manifest.system_apps.iter()) {
            state.declared_ids.insert(entry.app_id.clone());
            state
                .sources
                .insert(entry.app_id.clone(), DeclaredSource::StoreManifest);
        }
        return state;
    }

    // Fallback when `/etc/ringo/flatpak-declared.json` is not yet generated (e.g. bootstrap or sandbox).
    if let Ok(text) = fs::read_to_string(dir.join("modules/flatpak.nix")) {
        for id in flatpak::parse_nixos_flatpak_ids(&text) {
            state.declared_ids.insert(id.clone());
            state.sources.insert(id, DeclaredSource::Profile);
        }
    }
    for id in manifest
        .excluded_user_apps
        .iter()
        .chain(manifest.excluded_system_apps.iter())
    {
        state.declared_ids.remove(id);
        state.sources.remove(id);
    }
    for entry in manifest.user_apps.iter().chain(manifest.system_apps.iter()) {
        state.declared_ids.insert(entry.app_id.clone());
        state
            .sources
            .insert(entry.app_id.clone(), DeclaredSource::StoreManifest);
    }
    state
}

pub fn is_valid_app_id(id: &str) -> bool {
    let mut parts = id.split('.');
    let mut count = 0usize;
    for part in &mut parts {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return false;
        }
        count += 1;
    }
    count >= 3
}

pub fn is_valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

pub fn is_valid_remote_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() > 8
        && !url.chars().any(char::is_whitespace)
}

#[derive(Clone, Debug)]
pub enum DeclarativeOp {
    InstallApp {
        app_id: String,
        origin: String,
        scope: InstallScope,
        add_remote_url: Option<String>,
    },
    UninstallApp {
        app_id: String,
        scope: InstallScope,
    },
    AddRemote {
        name: String,
        url: String,
        scope: InstallScope,
    },
    RemoveRemote {
        name: String,
        scope: InstallScope,
    },
}

impl DeclarativeOp {
    pub fn scope(&self) -> InstallScope {
        match self {
            Self::InstallApp { scope, .. }
            | Self::UninstallApp { scope, .. }
            | Self::AddRemote { scope, .. }
            | Self::RemoveRemote { scope, .. } => *scope,
        }
    }
}

pub fn apply_op_to_manifest(
    current: &FlatpakAppsManifest,
    active: Option<&ActiveFlatpakDeclared>,
    op: &DeclarativeOp,
) -> Result<FlatpakAppsManifest, String> {
    let mut next = current.clone();

    let profile_user: HashSet<&str> = active
        .map(|a| a.profile_user_apps.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let profile_sys: HashSet<&str> = active
        .map(|a| a.profile_system_apps.iter().map(String::as_str).collect())
        .unwrap_or_default();

    match op {
        DeclarativeOp::InstallApp {
            app_id,
            origin,
            scope,
            add_remote_url,
        } => {
            if !is_valid_app_id(app_id) {
                return Err(format!("無効な Flatpak アプリ ID です: {app_id}"));
            }
            let effective_origin = if origin.trim().is_empty() {
                BUILTIN_FLATHUB_REMOTE
            } else {
                origin.trim()
            };
            if !is_valid_remote_name(effective_origin) {
                return Err(format!("無効なリモート名です: {effective_origin}"));
            }

            if let Some(ref url) = add_remote_url {
                let trimmed = url.trim();
                if !is_valid_remote_url(trimmed) {
                    return Err(format!("無効なリポジトリ URL です: {trimmed}"));
                }
                if effective_origin != BUILTIN_FLATHUB_REMOTE {
                    let remotes = match scope {
                        InstallScope::User => &mut next.user_remotes,
                        InstallScope::System => &mut next.system_remotes,
                    };
                    remotes.retain(|r| r.name != effective_origin);
                    remotes.push(DeclaredRemoteEntry {
                        name: effective_origin.to_string(),
                        location: trimmed.to_string(),
                    });
                }
            }

            match scope {
                InstallScope::User => {
                    next.excluded_user_apps.retain(|id| id != app_id);
                    next.system_apps.retain(|e| e.app_id != *app_id);
                    if profile_sys.contains(app_id.as_str()) {
                        next.excluded_system_apps.push(app_id.clone());
                    }
                    next.user_apps.retain(|e| e.app_id != *app_id);
                    let already_in_profile =
                        profile_user.contains(app_id.as_str()) && effective_origin == BUILTIN_FLATHUB_REMOTE;
                    if !already_in_profile {
                        next.user_apps
                            .push(DeclaredAppEntry::new(app_id.clone(), effective_origin));
                    }
                }
                InstallScope::System => {
                    next.excluded_system_apps.retain(|id| id != app_id);
                    next.user_apps.retain(|e| e.app_id != *app_id);
                    if profile_user.contains(app_id.as_str()) {
                        next.excluded_user_apps.push(app_id.clone());
                    }
                    next.system_apps.retain(|e| e.app_id != *app_id);
                    let already_in_profile =
                        profile_sys.contains(app_id.as_str()) && effective_origin == BUILTIN_FLATHUB_REMOTE;
                    if !already_in_profile {
                        next.system_apps
                            .push(DeclaredAppEntry::new(app_id.clone(), effective_origin));
                    }
                }
            }
        }
        DeclarativeOp::UninstallApp { app_id, .. } => {
            if !is_valid_app_id(app_id) {
                return Err(format!("無効な Flatpak アプリ ID です: {app_id}"));
            }
            next.user_apps.retain(|e| e.app_id != *app_id);
            next.system_apps.retain(|e| e.app_id != *app_id);
            if profile_user.contains(app_id.as_str()) {
                next.excluded_user_apps.push(app_id.clone());
            }
            if profile_sys.contains(app_id.as_str()) {
                next.excluded_system_apps.push(app_id.clone());
            }
        }
        DeclarativeOp::AddRemote { name, url, scope } => {
            let name = name.trim();
            let url = url.trim();
            if !is_valid_remote_name(name) {
                return Err(format!("無効なリモート名です: {name}"));
            }
            if !is_valid_remote_url(url) {
                return Err(format!("無効なリポジトリ URL です: {url}"));
            }
            if name == BUILTIN_FLATHUB_REMOTE {
                return Err("既定リモート「flathub」はすでにシステムで宣言されています。".to_string());
            }
            let remotes = match scope {
                InstallScope::User => &mut next.user_remotes,
                InstallScope::System => &mut next.system_remotes,
            };
            remotes.retain(|r| r.name != name);
            remotes.push(DeclaredRemoteEntry {
                name: name.to_string(),
                location: url.to_string(),
            });
        }
        DeclarativeOp::RemoveRemote { name, scope } => {
            let name = name.trim();
            if !is_valid_remote_name(name) {
                return Err(format!("無効なリモート名です: {name}"));
            }
            if name == BUILTIN_FLATHUB_REMOTE {
                return Err("既定リモート「flathub」は NixOS 構成で必須のため削除できません。".to_string());
            }
            let remotes = match scope {
                InstallScope::User => &mut next.user_remotes,
                InstallScope::System => &mut next.system_remotes,
            };
            let before = remotes.len();
            remotes.retain(|r| r.name != name);
            if remotes.len() == before {
                return Err(format!(
                    "リモート「{name}」は {} のマニフェストに宣言されていません。",
                    scope.label_ja()
                ));
            }
        }
    }

    next.canonicalize();
    Ok(next)
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".ringo-flatpak-write-probe-{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

struct CmdOutput {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

fn run_cmd_streamed<F>(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    as_root: bool,
    password: Option<&SecretPassword>,
    cancel: &Arc<AtomicBool>,
    mut on_line: F,
) -> Result<CmdOutput, String>
where
    F: FnMut(&str),
{
    let (actual_prog, actual_args, stdin_payload) = if as_root {
        let sudo = resolve_executable(SUDO_BIN, "sudo");
        let mut full_args = Vec::with_capacity(args.len() + 6);
        full_args.push("-H".to_string());
        if password.is_some() {
            full_args.push("-k".to_string());
            full_args.push("-S".to_string());
            full_args.push("-p".to_string());
            full_args.push(String::new());
        } else {
            full_args.push("-n".to_string());
        }
        full_args.push(program.to_string());
        full_args.extend(args.iter().cloned());
        (sudo, full_args, password.map(SecretPassword::as_str))
    } else {
        (program.to_string(), args.to_vec(), None)
    };

    let mut cmd = Command::new(&actual_prog);
    cmd.args(&actual_args)
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{actual_prog} を起動できませんでした: {e}"))?;

    if let Some(pw) = stdin_payload {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(pw.as_bytes());
            let _ = stdin.write_all(b"\n");
            let _ = stdin.flush();
        }
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (line_tx, line_rx) = std::sync::mpsc::channel::<(bool, String)>();
    let tx_out = line_tx.clone();
    let out_handle = std::thread::spawn(move || {
        let mut collected = String::new();
        if let Some(pipe) = stdout {
            let reader = BufReader::new(pipe);
            for line in reader.lines().map_while(Result::ok) {
                if !collected.is_empty() {
                    collected.push('\n');
                }
                collected.push_str(&line);
                let _ = tx_out.send((false, line));
            }
        }
        collected
    });
    let tx_err = line_tx;
    let err_handle = std::thread::spawn(move || {
        let mut collected = String::new();
        if let Some(pipe) = stderr {
            let reader = BufReader::new(pipe);
            for line in reader.lines().map_while(Result::ok) {
                if !collected.is_empty() {
                    collected.push('\n');
                }
                collected.push_str(&line);
                let _ = tx_err.send((true, line));
            }
        }
        collected
    });

    let mut cancelled = false;
    let status = loop {
        while let Ok((_is_err, line)) = line_rx.try_recv() {
            on_line(&line);
        }
        if cancel.load(Ordering::Relaxed) && !cancelled {
            cancelled = true;
            let _ = child.kill();
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(format!("プロセス待機エラー: {e}"));
            }
        }
    };

    let stdout_all = out_handle.join().unwrap_or_default();
    let stderr_all = err_handle.join().unwrap_or_default();
    while let Ok((_is_err, line)) = line_rx.try_recv() {
        on_line(&line);
    }

    if cancelled || cancel.load(Ordering::Relaxed) {
        return Err("操作をキャンセルしました".to_string());
    }

    Ok(CmdOutput {
        exit_code: status.code().unwrap_or(1),
        stdout: stdout_all,
        stderr: stderr_all,
    })
}

fn write_manifest_atomic(
    dir: &Path,
    manifest: &FlatpakAppsManifest,
    password: Option<&SecretPassword>,
    cancel: &Arc<AtomicBool>,
) -> Result<(), String> {
    let json = serde_json::to_string_pretty(manifest)
        .map_err(|e| format!("マニフェスト JSON のシリアライズに失敗しました: {e}"))?;
    let json_with_nl = format!("{json}\n");

    let tmp_path = std::env::temp_dir().join(format!(
        "ringo-flatpak-apps-{}-{}.json",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&tmp_path, &json_with_nl)
        .map_err(|e| format!("一時マニフェストの作成に失敗しました: {e}"))?;

    let needs_root = !is_dir_writable(dir);
    let result = if Path::new(APPLY_BIN).is_file() {
        let args = vec![
            tmp_path.to_string_lossy().into_owned(),
            dir.to_string_lossy().into_owned(),
        ];
        run_cmd_streamed(APPLY_BIN, &args, Some(dir), needs_root, password, cancel, |_| {})
            .and_then(|out| {
                if out.exit_code == 0 {
                    Ok(())
                } else {
                    Err(first_meaningful_error(
                        &out.stderr,
                        &out.stdout,
                        "ringo-flatpak-apply に失敗しました",
                    ))
                }
            })
    } else {
        // Bootstrap fallback before `ringo-flatpak-apply` is installed in the active generation.
        let dst = manifest_path(dir);
        if needs_root {
            let install_cmd = vec![
                "-m".to_string(),
                "0644".to_string(),
                tmp_path.to_string_lossy().into_owned(),
                dst.to_string_lossy().into_owned(),
            ];
            run_cmd_streamed("install", &install_cmd, Some(dir), true, password, cancel, |_| {})
                .and_then(|out| {
                    if out.exit_code == 0 {
                        Ok(())
                    } else {
                        Err(first_meaningful_error(
                            &out.stderr,
                            &out.stdout,
                            "flatpak-apps.json の書き込みに失敗しました",
                        ))
                    }
                })
        } else {
            let staged = dir.join(format!(".flatpak-apps.json.tmp-{}", std::process::id()));
            fs::write(&staged, &json_with_nl)
                .and_then(|()| fs::rename(&staged, &dst))
                .map_err(|e| {
                    let _ = fs::remove_file(&staged);
                    format!("flatpak-apps.json の保存に失敗しました: {e}")
                })
        }
        .and_then(|()| {
            ensure_git_intent_to_add(dir);
            Ok(())
        })
    };

    let _ = fs::remove_file(&tmp_path);
    result
}

fn ensure_git_intent_to_add(dir: &Path) {
    if !dir.join(".git").exists() {
        return;
    }
    let git = resolve_executable(GIT_BIN, "git");
    let tracked = Command::new(&git)
        .args(["-C", &dir.to_string_lossy(), "ls-files", "--error-unmatch", MANIFEST_FILENAME])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !tracked {
        let _ = Command::new(&git)
            .args(["-C", &dir.to_string_lossy(), "add", "-N", MANIFEST_FILENAME])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn restore_manifest_raw(
    dir: &Path,
    previous_raw: Option<&str>,
    password: Option<&SecretPassword>,
) {
    let dst = manifest_path(dir);
    let no_cancel = Arc::new(AtomicBool::new(false));
    let needs_root = !is_dir_writable(dir);

    match previous_raw {
        Some(raw) => {
            if let Ok(parsed) = serde_json::from_str::<FlatpakAppsManifest>(raw) {
                let _ = write_manifest_atomic(dir, &parsed, password, &no_cancel);
                return;
            }
            if !needs_root {
                let _ = fs::write(&dst, raw);
            }
        }
        None => {
            if !needs_root {
                let _ = fs::remove_file(&dst);
            } else {
                let _ = run_cmd_streamed(
                    "rm",
                    &["-f".to_string(), dst.to_string_lossy().into_owned()],
                    Some(dir),
                    true,
                    password,
                    &no_cancel,
                    |_| {},
                );
            }
        }
    }
}

fn extract_built_store_path(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .rev()
        .find(|line| line.starts_with("/nix/store/"))
        .map(str::to_string)
}

fn first_meaningful_error(stderr: &str, stdout: &str, fallback: &str) -> String {
    for text in [stderr, stdout] {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if let Some(last) = lines.last() {
            let start = lines.len().saturating_sub(4);
            let snippet = lines[start..].join("\n");
            return if snippet.is_empty() {
                (*last).to_string()
            } else {
                snippet
            };
        }
    }
    fallback.to_string()
}

fn verify_op_applied(op: &DeclarativeOp) -> bool {
    match op {
        DeclarativeOp::InstallApp { app_id, scope, .. } => {
            flatpak::is_app_installed_in_scope(app_id, *scope)
        }
        DeclarativeOp::UninstallApp { app_id, scope } => {
            !flatpak::is_app_installed_in_scope(app_id, *scope)
        }
        DeclarativeOp::AddRemote { name, scope, .. } => {
            flatpak::has_remote_in_scope(name, *scope)
        }
        DeclarativeOp::RemoveRemote { name, scope } => {
            !flatpak::has_remote_in_scope(name, *scope)
        }
    }
}

fn start_flatpak_service(scope: InstallScope, password: Option<&SecretPassword>) -> Result<(), String> {
    let systemctl = resolve_executable(SYSTEMCTL_BIN, "systemctl");
    let no_cancel = Arc::new(AtomicBool::new(false));
    let (args, as_root) = match scope {
        InstallScope::User => (
            vec![
                "--user".to_string(),
                "start".to_string(),
                "flatpak-managed-install.service".to_string(),
            ],
            false,
        ),
        InstallScope::System => (
            vec!["start".to_string(), "flatpak-managed-install.service".to_string()],
            true,
        ),
    };
    let out = run_cmd_streamed(&systemctl, &args, None, as_root, password, &no_cancel, |_| {})?;
    if out.exit_code == 0 {
        Ok(())
    } else {
        Err(first_meaningful_error(
            &out.stderr,
            &out.stdout,
            "flatpak-managed-install.service の実行に失敗しました",
        ))
    }
}

fn stop_flatpak_service(scope: InstallScope, password: Option<&SecretPassword>) {
    let systemctl = resolve_executable(SYSTEMCTL_BIN, "systemctl");
    let no_cancel = Arc::new(AtomicBool::new(false));
    let (args, as_root) = match scope {
        InstallScope::User => (
            vec![
                "--user".to_string(),
                "stop".to_string(),
                "flatpak-managed-install.service".to_string(),
            ],
            false,
        ),
        InstallScope::System => (
            vec!["stop".to_string(), "flatpak-managed-install.service".to_string()],
            true,
        ),
    };
    let _ = run_cmd_streamed(&systemctl, &args, None, as_root, password, &no_cancel, |_| {});
}

fn read_recent_journal(scope: InstallScope, since_ts: u64) -> String {
    let journalctl = resolve_executable(JOURNALCTL_BIN, "journalctl");
    let mut args = Vec::new();
    if scope == InstallScope::User {
        args.push("--user".to_string());
    }
    args.extend([
        "-u".to_string(),
        "flatpak-managed-install.service".to_string(),
        "--since".to_string(),
        format!("@{since_ts}"),
        "-n".to_string(),
        "12".to_string(),
        "--no-pager".to_string(),
        "-o".to_string(),
        "cat".to_string(),
    ]);
    let Ok(out) = Command::new(&journalctl).args(&args).output() else {
        return String::new();
    };
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct JournalTailer {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl JournalTailer {
    fn spawn<F>(scope: InstallScope, since_ts: u64, on_line: Arc<Mutex<F>>) -> Self
    where
        F: FnMut(f64, String) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let journalctl = resolve_executable(JOURNALCTL_BIN, "journalctl");
            let mut args = Vec::new();
            if scope == InstallScope::User {
                args.push("--user".to_string());
            }
            args.extend([
                "-u".to_string(),
                "flatpak-managed-install.service".to_string(),
                "--since".to_string(),
                format!("@{since_ts}"),
                "-f".to_string(),
                "-n".to_string(),
                "0".to_string(),
                "-o".to_string(),
                "cat".to_string(),
            ]);
            let Ok(mut child) = Command::new(&journalctl)
                .args(&args)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };
            let stdout = child.stdout.take();
            let pct_re = Regex::new(r"(\d{1,3})%").ok();
            let stop_reader = Arc::clone(&stop_bg);
            let reader_handle = std::thread::spawn(move || {
                if let Some(out) = stdout {
                    let reader = BufReader::new(out);
                    for line in reader.lines().map_while(Result::ok) {
                        if stop_reader.load(Ordering::Relaxed) {
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let mut frac = 0.65f64;
                        if let Some(ref re) = pct_re {
                            if let Some(caps) = re.captures(trimmed) {
                                if let Ok(p) = caps[1].parse::<u32>() {
                                    frac = 0.55 + 0.35 * ((p.min(100) as f64) / 100.0);
                                }
                            }
                        }
                        let short: String = trimmed.chars().take(54).collect();
                        if let Ok(mut cb) = on_line.lock() {
                            cb(frac, format!("Flatpak 同期: {short}"));
                        }
                    }
                }
            });
            while !stop_bg.load(Ordering::Relaxed) {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(80)),
                    Err(_) => break,
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader_handle.join();
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn rollback_system(
    dir: &Path,
    prev_raw: Option<&str>,
    prev_system: Option<&Path>,
    scope: InstallScope,
    password: Option<&SecretPassword>,
) {
    stop_flatpak_service(scope, password);
    restore_manifest_raw(dir, prev_raw, password);

    if let Some(prev) = prev_system {
        let current = fs::canonicalize("/run/current-system").ok();
        if current.as_deref() != Some(prev) {
            let rebuild = resolve_executable(NIXOS_REBUILD_BIN, "nixos-rebuild");
            let no_cancel = Arc::new(AtomicBool::new(false));
            let _ = run_cmd_streamed(
                &rebuild,
                &[
                    "switch".to_string(),
                    "--store-path".to_string(),
                    prev.to_string_lossy().into_owned(),
                ],
                Some(dir),
                true,
                password,
                &no_cancel,
                |_| {},
            );
        }
    }
}

/// Execute a declarative Flatpak operation end-to-end:
/// snapshot -> update `flatpak-apps.json` -> `nix build` -> `nixos-rebuild switch`
/// (with journald progress tailing) -> verify -> rollback on failure/cancel.
pub fn run_declarative_op<F>(
    op: DeclarativeOp,
    password: Option<&SecretPassword>,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f64, String) + Send + 'static,
{
    let progress = Arc::new(Mutex::new(on_progress));
    let report = |frac: f64, msg: &str| {
        if let Ok(mut cb) = progress.lock() {
            cb(frac.clamp(0.0, 1.0), msg.to_string());
        }
    };

    let dir = nixos_dir();
    let mpath = manifest_path(&dir);
    let prev_raw = fs::read_to_string(&mpath).ok();
    let prev_system = fs::canonicalize("/run/current-system").ok();
    let active = load_active_declared();
    let current_manifest = load_manifest(&dir);
    let next_manifest = apply_op_to_manifest(&current_manifest, active.as_ref(), &op)?;

    let scope = op.scope();
    let (flake_target, _profile_label) = resolve_flake_target(&dir);
    let flake_attr = flake_target.trim_start_matches('#');

    report(0.08, "flatpak-apps.json を更新中…");
    write_manifest_atomic(&dir, &next_manifest, password, cancel)?;

    let since_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    report(0.18, &format!("NixOS 構成 ({flake_target}) をビルド中…"));
    let nix = resolve_executable(NIX_BIN, "nix");
    let build_target = format!(
        "{}#nixosConfigurations.{flake_attr}.config.system.build.toplevel",
        dir.display()
    );
    let build_args = vec![
        "build".to_string(),
        "--no-link".to_string(),
        "--print-out-paths".to_string(),
        "--no-update-lock-file".to_string(),
        build_target,
    ];

    let mut build_frac = 0.20f64;
    let build_res = run_cmd_streamed(
        &nix,
        &build_args,
        Some(&dir),
        false,
        None,
        cancel,
        |line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return;
            }
            if trimmed.contains("evaluating") {
                build_frac = build_frac.max(0.24);
            } else if trimmed.contains("building") {
                build_frac = (build_frac + 0.02).min(0.46);
            }
            let short: String = trimmed.chars().take(54).collect();
            report(build_frac, &format!("ビルド: {short}"));
        },
    );

    let built_path = match build_res {
        Ok(out) if out.exit_code == 0 => {
            if let Some(p) = extract_built_store_path(&out.stdout) {
                p
            } else {
                rollback_system(&dir, prev_raw.as_deref(), prev_system.as_deref(), scope, password);
                return Err("nix build の出力からストアパスを取得できませんでした。".to_string());
            }
        }
        Ok(out) => {
            rollback_system(&dir, prev_raw.as_deref(), prev_system.as_deref(), scope, password);
            return Err(format!(
                "NixOS 構成のビルドに失敗したため元に戻しました:\n{}",
                first_meaningful_error(&out.stderr, &out.stdout, "nix build エラー")
            ));
        }
        Err(e) => {
            rollback_system(&dir, prev_raw.as_deref(), prev_system.as_deref(), scope, password);
            return Err(e);
        }
    };

    report(0.52, "nixos-rebuild switch で宣言を適用中…");
    let tailer = JournalTailer::spawn(scope, since_ts, Arc::clone(&progress));

    let rebuild = resolve_executable(NIXOS_REBUILD_BIN, "nixos-rebuild");
    let switch_args = vec![
        "switch".to_string(),
        "--store-path".to_string(),
        built_path,
    ];
    let switch_res = run_cmd_streamed(
        &rebuild,
        &switch_args,
        Some(&dir),
        true,
        password,
        cancel,
        |line| {
            let trimmed = line.trim();
            if !trimmed.is_empty() && (trimmed.contains("activating") || trimmed.contains("reloading") || trimmed.contains("starting")) {
                let short: String = trimmed.chars().take(54).collect();
                report(0.60, &format!("適用中: {short}"));
            }
        },
    );
    tailer.finish();

    match switch_res {
        Ok(out) if out.exit_code == 0 => {}
        Ok(out) => {
            let journal = read_recent_journal(scope, since_ts);
            rollback_system(&dir, prev_raw.as_deref(), prev_system.as_deref(), scope, password);
            let mut msg = format!(
                "nixos-rebuild switch に失敗したため元に戻しました:\n{}",
                first_meaningful_error(&out.stderr, &out.stdout, "switch エラー")
            );
            if !journal.is_empty() {
                msg.push_str("\n\n--- flatpak-managed-install ログ ---\n");
                msg.push_str(&journal);
            }
            return Err(msg);
        }
        Err(e) => {
            rollback_system(&dir, prev_raw.as_deref(), prev_system.as_deref(), scope, password);
            return Err(e);
        }
    }

    report(0.90, "Flatpak の実状態を確認中…");
    if !verify_op_applied(&op) {
        // When systemd is degraded, Home Manager activation may skip starting flatpak-managed-install.service.
        report(0.92, "flatpak-managed-install.service を再実行中…");
        if let Err(err) = start_flatpak_service(scope, password) {
            let journal = read_recent_journal(scope, since_ts);
            rollback_system(&dir, prev_raw.as_deref(), prev_system.as_deref(), scope, password);
            let mut msg = format!("Flatpak の宣言同期に失敗したため元に戻しました:\n{err}");
            if !journal.is_empty() {
                msg.push_str("\n\n--- flatpak-managed-install ログ ---\n");
                msg.push_str(&journal);
            }
            return Err(msg);
        }
        if !verify_op_applied(&op) {
            let journal = read_recent_journal(scope, since_ts);
            rollback_system(&dir, prev_raw.as_deref(), prev_system.as_deref(), scope, password);
            let mut msg = "宣言の反映後も Flatpak の実状態が期待値と一致しなかったため元に戻しました。".to_string();
            if !journal.is_empty() {
                msg.push_str("\n\n--- flatpak-managed-install ログ ---\n");
                msg.push_str(&journal);
            }
            return Err(msg);
        }
    }

    report(1.0, "宣言的反映が完了しました");
    Ok(())
}

/// Run a privileged system-scope `flatpak` command (e.g. `flatpak update --system`) with live progress.
pub fn run_flatpak_streamed_privileged<F>(
    args: &[String],
    password: Option<&SecretPassword>,
    cancel: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f64, String),
{
    let flatpak_bin = resolve_executable(FLATPAK_BIN, "flatpak");
    let pct_re = Regex::new(r"(\d{1,3})%").ok();
    let mut last_frac = 0.02f64;
    let out = run_cmd_streamed(
        &flatpak_bin,
        args,
        None,
        true,
        password,
        cancel,
        |line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Some(ref re) = pct_re {
                if let Some(caps) = re.captures(trimmed) {
                    if let Ok(p) = caps[1].parse::<u32>() {
                        last_frac = (p.min(100) as f64) / 100.0;
                    }
                }
            }
            let summary = if trimmed.to_ascii_lowercase().contains("updating") {
                "アップデート中…".to_string()
            } else {
                trimmed.chars().take(60).collect()
            };
            on_progress(last_frac, summary);
        },
    )?;

    if out.exit_code == 0 {
        on_progress(1.0, "完了".to_string());
        Ok(())
    } else {
        Err(first_meaningful_error(
            &out.stderr,
            &out.stdout,
            "Flatpak システム更新に失敗しました",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_active() -> ActiveFlatpakDeclared {
        ActiveFlatpakDeclared {
            profile_user_apps: vec![
                "com.google.Chrome".to_string(),
                "org.blender.Blender".to_string(),
            ],
            profile_system_apps: vec!["org.adishatz.Screenshot".to_string()],
            effective_user_apps: vec![
                "com.google.Chrome".to_string(),
                "org.blender.Blender".to_string(),
            ],
            effective_system_apps: vec!["org.adishatz.Screenshot".to_string()],
            builtin_remotes: vec!["flathub".to_string()],
            ..Default::default()
        }
    }

    #[test]
    fn parses_mixed_app_entries_in_manifest() {
        let raw = r#"{
            "schemaVersion": 1,
            "userApps": [
                "org.inkscape.Inkscape",
                { "appId": "com.example.Custom", "origin": "custom-repo" }
            ],
            "systemApps": [],
            "excludedUserApps": ["org.blender.Blender"],
            "excludedSystemApps": [],
            "userRemotes": [{ "name": "custom-repo", "location": "https://example.org/repo.flatpakrepo" }],
            "systemRemotes": []
        }"#;
        let mut m: FlatpakAppsManifest = serde_json::from_str(raw).unwrap();
        m.canonicalize();
        assert_eq!(m.user_apps.len(), 2);
        assert_eq!(m.user_apps[0].app_id, "com.example.Custom");
        assert_eq!(m.user_apps[0].origin, "custom-repo");
        assert_eq!(m.user_apps[1].app_id, "org.inkscape.Inkscape");
        assert_eq!(m.user_apps[1].origin, "flathub");
        assert_eq!(m.excluded_user_apps, vec!["org.blender.Blender"]);
    }

    #[test]
    fn install_and_uninstall_profile_and_manifest_apps() {
        let active = sample_active();
        let empty = FlatpakAppsManifest::default();

        // Install a brand-new user app
        let m1 = apply_op_to_manifest(
            &empty,
            Some(&active),
            &DeclarativeOp::InstallApp {
                app_id: "org.inkscape.Inkscape".into(),
                origin: "flathub".into(),
                scope: InstallScope::User,
                add_remote_url: None,
            },
        )
        .unwrap();
        assert_eq!(m1.user_apps.len(), 1);
        assert_eq!(m1.user_apps[0].app_id, "org.inkscape.Inkscape");

        // Uninstall a profile app adds it to excluded_user_apps
        let m2 = apply_op_to_manifest(
            &m1,
            Some(&active),
            &DeclarativeOp::UninstallApp {
                app_id: "org.blender.Blender".into(),
                scope: InstallScope::User,
            },
        )
        .unwrap();
        assert_eq!(m2.excluded_user_apps, vec!["org.blender.Blender"]);

        // Re-installing the excluded profile app removes the exclusion without duplicating
        let m3 = apply_op_to_manifest(
            &m2,
            Some(&active),
            &DeclarativeOp::InstallApp {
                app_id: "org.blender.Blender".into(),
                origin: "flathub".into(),
                scope: InstallScope::User,
                add_remote_url: None,
            },
        )
        .unwrap();
        assert!(m3.excluded_user_apps.is_empty());
        assert!(m3.user_apps.iter().all(|e| e.app_id != "org.blender.Blender"));
    }

    #[test]
    fn cross_scope_install_excludes_opposite_profile_app() {
        let active = sample_active();
        let m = apply_op_to_manifest(
            &FlatpakAppsManifest::default(),
            Some(&active),
            &DeclarativeOp::InstallApp {
                app_id: "org.blender.Blender".into(),
                origin: "flathub".into(),
                scope: InstallScope::System,
                add_remote_url: None,
            },
        )
        .unwrap();
        assert_eq!(m.excluded_user_apps, vec!["org.blender.Blender"]);
        assert_eq!(m.system_apps.len(), 1);
        assert_eq!(m.system_apps[0].app_id, "org.blender.Blender");
    }

    #[test]
    fn remote_add_remove_and_builtin_protection() {
        let m1 = apply_op_to_manifest(
            &FlatpakAppsManifest::default(),
            None,
            &DeclarativeOp::AddRemote {
                name: "flathub-beta".into(),
                url: "https://flathub.org/beta-repo/flathub-beta.flatpakrepo".into(),
                scope: InstallScope::User,
            },
        )
        .unwrap();
        assert_eq!(m1.user_remotes.len(), 1);

        assert!(apply_op_to_manifest(
            &m1,
            None,
            &DeclarativeOp::RemoveRemote {
                name: "flathub".into(),
                scope: InstallScope::User,
            },
        )
        .is_err());

        let m2 = apply_op_to_manifest(
            &m1,
            None,
            &DeclarativeOp::RemoveRemote {
                name: "flathub-beta".into(),
                scope: InstallScope::User,
            },
        )
        .unwrap();
        assert!(m2.user_remotes.is_empty());
    }

    #[test]
    fn validates_identifiers_and_flake_target() {
        assert!(is_valid_app_id("org.inkscape.Inkscape"));
        assert!(!is_valid_app_id("invalid"));
        assert!(!is_valid_app_id("two.parts"));
        assert!(is_valid_remote_name("flathub-beta"));
        assert!(!is_valid_remote_name("bad name"));
        assert!(is_valid_remote_url("https://example.org/a.flatpakrepo"));
        assert!(!is_valid_remote_url("file:///tmp/a"));

        assert_eq!(
            resolve_flake_target_from_json(Some(r#"{"spModeEnabled":true}"#), None).0,
            "#ringo-sp"
        );
        assert_eq!(
            resolve_flake_target_from_json(Some(r#"{"spModeEnabled":false}"#), None).0,
            "#ringo"
        );
        assert_eq!(resolve_flake_target_from_json(None, None).0, "#nixos");
    }
}
