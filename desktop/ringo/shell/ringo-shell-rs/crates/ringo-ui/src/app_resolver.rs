//! Freedesktop `.desktop` entry index, multi-tier window-to-application resolver,
//! and verified GTK4 icon loader shared across `ringo-shell-ui` (Dock, Top Menu Bar,
//! Force Quit dialog, and Notification Center).

use gdk::prelude::*;
use gtk::prelude::*;
use ringo_ipc::WindowSnapshot;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Generic executable / runtime names that must never be used to blindly match unrelated
/// `.desktop` entries via `Exec=` or `/proc/<pid>/exe`.
const GENERIC_EXEC_BINS: &[&str] = &[
    "flatpak",
    "env",
    "sh",
    "bash",
    "dash",
    "fish",
    "zsh",
    "python",
    "python3",
    "xdg-open",
    "gapplication",
    "wine",
    "wine64",
    "java",
    "node",
    "electron",
    "bwrap",
    "gtk-launch",
    "chrome",
    "chromium",
    "firefox-bin",
];

/// Generic last dot-segments of reverse-DNS desktop IDs that are too ambiguous for Tier 5
/// reverse-DNS fallback matching or Tier 8 IconTheme fallback.
const GENERIC_RDNS_SEGMENTS: &[&str] = &[
    "desktop",
    "app",
    "application",
    "client",
    "studio",
    "gui",
    "main",
    "launcher",
    "window",
    "viewer",
    "editor",
    "browser",
    "player",
    "manager",
    "settings",
    "system",
    "helper",
    "daemon",
    "service",
    "ui",
];

const ICON_EXTENSIONS: &[&str] = &[".png", ".svg", ".xpm", ".ico"];
const NORMAL_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const MISS_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const MAX_PROC_CACHE_ENTRIES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntryRecord {
    pub desktop_id: String,
    pub stem: String,
    pub path: PathBuf,
    pub name: String,
    pub icon: Option<String>,
    pub startup_wm_class: Option<String>,
    pub x_flatpak: Option<String>,
    pub exec_bin: Option<String>,
    pub try_exec_bin: Option<String>,
    pub no_display: bool,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    pub dir_priority: usize,
}

#[derive(Debug, Clone, Default)]
pub struct WindowIdentity<'a> {
    pub app_id: &'a str,
    pub wm_class: &'a str,
    pub wm_class_instance: &'a str,
    pub gtk_application_id: Option<&'a str>,
    pub flatpak_id: Option<&'a str>,
    pub proc_exe_bin: Option<&'a str>,
}

impl<'a> WindowIdentity<'a> {
    pub fn from_snapshot(
        w: &'a WindowSnapshot,
        flatpak_id: Option<&'a str>,
        proc_exe_bin: Option<&'a str>,
    ) -> Self {
        Self {
            app_id: w.app_id.trim(),
            wm_class: w.wm_class.trim(),
            wm_class_instance: w.wm_class_instance.trim(),
            gtk_application_id: w
                .gtk_application_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            flatpak_id: flatpak_id.map(str::trim).filter(|s| !s.is_empty()),
            proc_exe_bin: proc_exe_bin.map(str::trim).filter(|s| !s.is_empty()),
        }
    }

    fn ordered_window_tokens(&self) -> Vec<&'a str> {
        let mut out = Vec::with_capacity(3);
        for tok in [self.app_id, self.wm_class, self.wm_class_instance] {
            let t = tok.trim();
            if !t.is_empty() && !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProcHints {
    pub flatpak_id: Option<String>,
    pub exe_bin: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirFingerprint {
    mtime: Option<SystemTime>,
    dev: u64,
    ino: u64,
}

#[derive(Debug, Clone)]
pub struct DesktopIndex {
    records: Vec<DesktopEntryRecord>,
    by_id_exact: HashMap<String, usize>,
    by_id_ci: HashMap<String, usize>,
    by_stem_exact: HashMap<String, Vec<usize>>,
    by_stem_ci: HashMap<String, Vec<usize>>,
    by_wm_exact: HashMap<String, Vec<usize>>,
    by_wm_ci: HashMap<String, Vec<usize>>,
    by_wm_norm: HashMap<String, Vec<usize>>,
    by_exec_ci: HashMap<String, Vec<usize>>,
    by_flatpak_ci: HashMap<String, Vec<usize>>,
    by_rdns_last_ci: HashMap<String, Vec<usize>>,
    current_desktops: Vec<String>,
    xdg_data_dirs: Vec<PathBuf>,
    app_dirs: Vec<PathBuf>,
    dir_fingerprints: Vec<Option<DirFingerprint>>,
    last_check: Instant,
    generation: u64,
}

impl DesktopIndex {
    pub fn scan_system() -> Self {
        let xdg_data_dirs = collect_xdg_data_dirs();
        let app_dirs: Vec<PathBuf> = xdg_data_dirs
            .iter()
            .map(|d| d.join("applications"))
            .collect();
        let current_desktops = parse_current_desktops();
        let dir_fingerprints = read_dir_fingerprints(&app_dirs);
        let records = scan_app_dirs(&app_dirs, &preferred_locales());
        let mut idx = Self::build(records, current_desktops, xdg_data_dirs, app_dirs, dir_fingerprints);
        idx.generation = 1;
        idx
    }

    #[cfg(test)]
    pub fn from_records(records: Vec<DesktopEntryRecord>, current_desktops: Vec<String>) -> Self {
        let mut idx = Self::build(records, current_desktops, Vec::new(), Vec::new(), Vec::new());
        idx.generation = 1;
        idx
    }

    fn build(
        records: Vec<DesktopEntryRecord>,
        current_desktops: Vec<String>,
        xdg_data_dirs: Vec<PathBuf>,
        app_dirs: Vec<PathBuf>,
        dir_fingerprints: Vec<Option<DirFingerprint>>,
    ) -> Self {
        let mut by_id_exact = HashMap::new();
        let mut by_id_ci = HashMap::new();
        let mut by_stem_exact: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_stem_ci: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_wm_exact: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_wm_ci: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_wm_norm: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_exec_ci: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_flatpak_ci: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_rdns_last_ci: HashMap<String, Vec<usize>> = HashMap::new();

        for (i, rec) in records.iter().enumerate() {
            by_id_exact.entry(rec.desktop_id.clone()).or_insert(i);
            by_id_ci
                .entry(rec.desktop_id.to_ascii_lowercase())
                .or_insert(i);
            by_stem_exact.entry(rec.stem.clone()).or_default().push(i);
            by_stem_ci
                .entry(rec.stem.to_ascii_lowercase())
                .or_default()
                .push(i);

            if let Some(wm) = rec.startup_wm_class.as_deref() {
                by_wm_exact.entry(wm.to_string()).or_default().push(i);
                by_wm_ci
                    .entry(wm.to_ascii_lowercase())
                    .or_default()
                    .push(i);
                let norm = normalize_identity_token(wm);
                if !norm.is_empty() {
                    by_wm_norm.entry(norm).or_default().push(i);
                }
            }

            for bin in [rec.try_exec_bin.as_deref(), rec.exec_bin.as_deref()]
                .into_iter()
                .flatten()
            {
                let lower = bin.to_ascii_lowercase();
                if !is_generic_exec_bin(&lower) {
                    push_unique(&mut by_exec_ci, lower.clone(), i);
                    let norm_sep = lower.replace('_', "-");
                    if norm_sep != lower {
                        push_unique(&mut by_exec_ci, norm_sep, i);
                    }
                    let stripped = strip_nix_wrapper(&lower);
                    if stripped != lower && !is_generic_exec_bin(stripped) {
                        push_unique(&mut by_exec_ci, stripped.to_string(), i);
                    }
                }
            }

            if let Some(fp) = rec.x_flatpak.as_deref() {
                push_unique(&mut by_flatpak_ci, fp.to_ascii_lowercase(), i);
            }

            if rec.stem.contains('.') {
                if let Some(last) = rec.stem.rsplit('.').next() {
                    let lower = last.to_ascii_lowercase();
                    if lower.len() >= 3 && !is_generic_rdns_segment(&lower) {
                        push_unique(&mut by_rdns_last_ci, lower, i);
                    }
                }
            }
        }

        Self {
            records,
            by_id_exact,
            by_id_ci,
            by_stem_exact,
            by_stem_ci,
            by_wm_exact,
            by_wm_ci,
            by_wm_norm,
            by_exec_ci,
            by_flatpak_ci,
            by_rdns_last_ci,
            current_desktops,
            xdg_data_dirs,
            app_dirs,
            dir_fingerprints,
            last_check: Instant::now(),
            generation: 0,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn xdg_data_dirs(&self) -> &[PathBuf] {
        &self.xdg_data_dirs
    }

    pub fn refresh_if_stale(&mut self, force_on_miss: bool) -> bool {
        if self.app_dirs.is_empty() {
            return false;
        }
        let min_interval = if force_on_miss {
            MISS_REFRESH_INTERVAL
        } else {
            NORMAL_REFRESH_INTERVAL
        };
        if self.last_check.elapsed() < min_interval {
            return false;
        }
        self.last_check = Instant::now();
        let current_fingerprints = read_dir_fingerprints(&self.app_dirs);
        if current_fingerprints == self.dir_fingerprints {
            return false;
        }
        let locales = preferred_locales();
        let records = scan_app_dirs(&self.app_dirs, &locales);
        let next_gen = self.generation.wrapping_add(1);
        *self = Self::build(
            records,
            self.current_desktops.clone(),
            self.xdg_data_dirs.clone(),
            self.app_dirs.clone(),
            current_fingerprints,
        );
        self.generation = next_gen;
        true
    }

    pub fn get_by_desktop_id(&self, desktop_id: &str) -> Option<&DesktopEntryRecord> {
        let trimmed = desktop_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(&i) = self.by_id_exact.get(trimmed) {
            return Some(&self.records[i]);
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(&i) = self.by_id_ci.get(&lower) {
            return Some(&self.records[i]);
        }
        let with_ext = format!("{trimmed}.desktop");
        if let Some(&i) = self.by_id_exact.get(&with_ext) {
            return Some(&self.records[i]);
        }
        if let Some(&i) = self.by_id_ci.get(&with_ext.to_ascii_lowercase()) {
            return Some(&self.records[i]);
        }
        None
    }

    pub fn canonical_desktop_id(&self, id: &str) -> Option<String> {
        self.get_by_desktop_id(id).map(|r| r.desktop_id.clone())
    }

    fn pick_best(&self, indices: &[usize], favorites: &[String]) -> Option<&DesktopEntryRecord> {
        indices
            .iter()
            .filter_map(|&i| self.records.get(i))
            .max_by(|a, b| {
                rank_candidate(a, favorites, &self.current_desktops)
                    .cmp(&rank_candidate(b, favorites, &self.current_desktops))
            })
    }

    fn pick_from_map_exact(&self, map: &HashMap<String, Vec<usize>>, key: &str, favorites: &[String]) -> Option<&DesktopEntryRecord> {
        map.get(key).and_then(|v| self.pick_best(v, favorites))
    }

    fn pick_from_map_ci(&self, map: &HashMap<String, Vec<usize>>, key: &str, favorites: &[String]) -> Option<&DesktopEntryRecord> {
        let lower = key.to_ascii_lowercase();
        map.get(&lower).and_then(|v| self.pick_best(v, favorites))
    }

    /// Resolves Tiers 1–5 (no `/proc` I/O required).
    pub fn resolve_fast(
        &self,
        id: &WindowIdentity<'_>,
        favorites: &[String],
    ) -> Option<&DesktopEntryRecord> {
        // Tier 1: `gtk_application_id`
        if let Some(gtk_id) = id.gtk_application_id {
            let trimmed = gtk_id.trim();
            let stem = trimmed.strip_suffix(".desktop");
            if let Some(r) = self
                .pick_from_map_exact(&self.by_stem_exact, trimmed, favorites)
                .or_else(|| {
                    stem.and_then(|s| self.pick_from_map_exact(&self.by_stem_exact, s, favorites))
                })
                .or_else(|| self.pick_from_map_ci(&self.by_stem_ci, trimmed, favorites))
                .or_else(|| {
                    stem.and_then(|s| self.pick_from_map_ci(&self.by_stem_ci, s, favorites))
                })
                .or_else(|| self.pick_from_map_exact(&self.by_wm_exact, trimmed, favorites))
                .or_else(|| self.pick_from_map_ci(&self.by_wm_ci, trimmed, favorites))
            {
                return Some(r);
            }
        }

        let tokens = id.ordered_window_tokens();

        // Tier 2: Desktop ID stem match (`app_id`, `wm_class`, `wm_class_instance`).
        for tok in &tokens {
            if let Some(r) = self.pick_from_map_exact(&self.by_stem_exact, tok, favorites) {
                return Some(r);
            }
            if let Some(stem) = tok.strip_suffix(".desktop") {
                if let Some(r) = self.pick_from_map_exact(&self.by_stem_exact, stem, favorites) {
                    return Some(r);
                }
            }
        }
        for tok in &tokens {
            if let Some(r) = self.pick_from_map_ci(&self.by_stem_ci, tok, favorites) {
                return Some(r);
            }
            if let Some(stem) = tok.strip_suffix(".desktop") {
                if let Some(r) = self.pick_from_map_ci(&self.by_stem_ci, stem, favorites) {
                    return Some(r);
                }
            }
        }

        // Tier 3: `StartupWMClass` match (exact -> CI -> normalized).
        for tok in &tokens {
            if let Some(r) = self.pick_from_map_exact(&self.by_wm_exact, tok, favorites) {
                return Some(r);
            }
        }
        for tok in &tokens {
            if let Some(r) = self.pick_from_map_ci(&self.by_wm_ci, tok, favorites) {
                return Some(r);
            }
        }
        for tok in &tokens {
            let norm = normalize_identity_token(tok);
            if !norm.is_empty() {
                if let Some(r) = self.pick_from_map_exact(&self.by_wm_norm, &norm, favorites) {
                    return Some(r);
                }
            }
        }

        // Tier 4: Normalized Nix-wrapper / version-suffix / known helper alias.
        for tok in &tokens {
            let base = tok.strip_suffix(".desktop").unwrap_or(tok);
            let mut candidates = Vec::with_capacity(4);
            let unwrapped = strip_nix_wrapper(base);
            if !unwrapped.eq_ignore_ascii_case(base) {
                candidates.push(unwrapped);
            }
            if let Some(no_ver) = strip_version_suffix(unwrapped) {
                candidates.push(no_ver);
            }
            if let Some(no_app) = strip_app_suffix(unwrapped) {
                candidates.push(no_app);
            }
            if base.eq_ignore_ascii_case("steamwebhelper") {
                candidates.push("steam");
            }
            for cand in candidates {
                if let Some(r) = self
                    .pick_from_map_ci(&self.by_stem_ci, cand, favorites)
                    .or_else(|| self.pick_from_map_ci(&self.by_wm_ci, cand, favorites))
                {
                    return Some(r);
                }
            }
        }

        // Tier 5a: `Exec` / `TryExec` basename match (excluding generic launchers/runtimes).
        for tok in &tokens {
            let base = tok.strip_suffix(".desktop").unwrap_or(tok);
            let unwrapped = strip_nix_wrapper(base);
            let mut variants = vec![unwrapped.to_ascii_lowercase()];
            if let Some(no_ver) = strip_version_suffix(unwrapped) {
                variants.push(no_ver.to_ascii_lowercase());
            }
            if let Some(no_app) = strip_app_suffix(unwrapped) {
                let lower = no_app.to_ascii_lowercase();
                if !variants.contains(&lower) {
                    variants.push(lower);
                }
            }
            let sep_norm = unwrapped.to_ascii_lowercase().replace('_', "-");
            if !variants.contains(&sep_norm) {
                variants.push(sep_norm);
            }
            for v in variants {
                if is_generic_exec_bin(&v) {
                    continue;
                }
                if let Some(r) = self.pick_from_map_exact(&self.by_exec_ci, &v, favorites) {
                    return Some(r);
                }
            }
        }

        // Tier 5b: Non-generic reverse-DNS last segment match (`obsidian` -> `md.obsidian.Obsidian`).
        for tok in &tokens {
            let base = tok.strip_suffix(".desktop").unwrap_or(tok);
            if base.contains('.') {
                continue;
            }
            let lower = strip_nix_wrapper(base).to_ascii_lowercase();
            if lower.len() >= 3 && !is_generic_rdns_segment(&lower) {
                if let Some(r) = self.pick_from_map_exact(&self.by_rdns_last_ci, &lower, favorites)
                {
                    return Some(r);
                }
            }
        }

        None
    }

    /// Resolves Tiers 1–7, including Flatpak sandbox ID (Tier 6) and `/proc/<pid>/exe` (Tier 7).
    /// Note: Tier 6 intentionally runs AFTER `StartupWMClass` (Tier 3) so Chromium web apps
    /// launched inside Flatpak Chrome still match their web-app `.desktop` entry.
    pub fn resolve_identity(
        &self,
        id: &WindowIdentity<'_>,
        favorites: &[String],
    ) -> Option<&DesktopEntryRecord> {
        if let Some(r) = self.resolve_fast(id, favorites) {
            return Some(r);
        }

        // Tier 6: Flatpak sandbox ID fallback.
        if let Some(fp_id) = id.flatpak_id {
            if let Some(r) = self
                .pick_from_map_ci(&self.by_flatpak_ci, fp_id, favorites)
                .or_else(|| self.pick_from_map_ci(&self.by_stem_ci, fp_id, favorites))
            {
                return Some(r);
            }
        }

        // Tier 7: `/proc/<pid>/exe` basename fallback (ignoring generic runtimes).
        if let Some(raw_exe) = id.proc_exe_bin {
            let exe = strip_nix_wrapper(raw_exe);
            let lower = exe.to_ascii_lowercase();
            if !lower.is_empty() && !is_generic_exec_bin(&lower) {
                if let Some(r) = self
                    .pick_from_map_ci(&self.by_wm_ci, exe, favorites)
                    .or_else(|| self.pick_from_map_ci(&self.by_stem_ci, exe, favorites))
                    .or_else(|| self.pick_from_map_exact(&self.by_exec_ci, &lower, favorites))
                {
                    return Some(r);
                }
            }
        }

        None
    }

    pub fn is_visible_record(rec: &DesktopEntryRecord, current_desktops: &[String]) -> bool {
        if rec.no_display || is_shell_ui_app_id(&rec.stem) {
            return false;
        }
        let excluded = rec
            .not_show_in
            .iter()
            .any(|d| current_desktops.iter().any(|cur| cur.eq_ignore_ascii_case(d)));
        if excluded {
            return false;
        }
        if rec.only_show_in.is_empty()
            || rec
                .only_show_in
                .iter()
                .any(|d| current_desktops.iter().any(|cur| cur.eq_ignore_ascii_case(d)))
        {
            return true;
        }
        current_desktops
            .iter()
            .any(|cur| cur.eq_ignore_ascii_case("ringo"))
            && rec
                .only_show_in
                .iter()
                .any(|d| d.eq_ignore_ascii_case("gnome"))
    }

    pub fn visible_records(&self) -> Vec<DesktopEntryRecord> {
        let mut seen = HashSet::new();
        let mut out: Vec<DesktopEntryRecord> = self
            .records
            .iter()
            .filter(|rec| Self::is_visible_record(rec, &self.current_desktops))
            .filter(|rec| seen.insert(rec.desktop_id.clone()))
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.desktop_id.cmp(&b.desktop_id))
        });
        out
    }
}

pub struct AppResolver {
    index: DesktopIndex,
    proc_cache: HashMap<(Option<u32>, String), ProcHints>,
}

impl AppResolver {
    pub fn new() -> Self {
        Self {
            index: DesktopIndex::scan_system(),
            proc_cache: HashMap::new(),
        }
    }

    pub fn generation(&mut self) -> u64 {
        self.index.refresh_if_stale(false);
        self.index.generation()
    }

    pub fn canonical_desktop_id(&mut self, id: &str) -> Option<String> {
        self.index.refresh_if_stale(false);
        self.index.canonical_desktop_id(id)
    }

    pub fn get_record(&mut self, desktop_id: &str) -> Option<DesktopEntryRecord> {
        self.index.refresh_if_stale(false);
        self.index.get_by_desktop_id(desktop_id).cloned()
    }

    pub fn list_visible_apps(&mut self) -> Vec<DesktopEntryRecord> {
        self.index.refresh_if_stale(false);
        self.index.visible_records()
    }

    pub fn resolve_window(
        &mut self,
        w: &WindowSnapshot,
        favorites: &[String],
    ) -> Option<DesktopEntryRecord> {
        self.index.refresh_if_stale(false);

        let fast_id = WindowIdentity::from_snapshot(w, None, None);
        if let Some(r) = self.index.resolve_fast(&fast_id, favorites) {
            return Some(r.clone());
        }

        // Only inspect `/proc/<pid>` when Tiers 1–5 missed.
        let hints = self.cached_proc_hints(w);
        let full_id = WindowIdentity::from_snapshot(
            w,
            hints.flatpak_id.as_deref(),
            hints.exe_bin.as_deref(),
        );
        if let Some(r) = self.index.resolve_identity(&full_id, favorites) {
            return Some(r.clone());
        }

        // One throttled rescan attempt on complete miss (e.g. newly installed app).
        if self.index.refresh_if_stale(true) {
            if let Some(r) = self.index.resolve_identity(&full_id, favorites) {
                return Some(r.clone());
            }
        }

        None
    }

    pub fn xdg_data_dirs(&self) -> Vec<PathBuf> {
        self.index.xdg_data_dirs().to_vec()
    }

    fn cached_proc_hints(&mut self, w: &WindowSnapshot) -> ProcHints {
        let Some(pid) = w.pid else {
            return ProcHints::default();
        };
        let key = (Some(pid), w.app_id.clone());
        if let Some(cached) = self.proc_cache.get(&key) {
            return cached.clone();
        }
        if self.proc_cache.len() >= MAX_PROC_CACHE_ENTRIES {
            self.proc_cache.clear();
        }
        let hints = read_proc_hints(pid);
        self.proc_cache.insert(key, hints.clone());
        hints
    }
}

thread_local! {
    static RESOLVER: RefCell<AppResolver> = RefCell::new(AppResolver::new());
}

pub fn with_resolver<R>(f: impl FnOnce(&mut AppResolver) -> R) -> R {
    RESOLVER.with(|cell| f(&mut cell.borrow_mut()))
}

pub fn resolver_generation() -> u64 {
    with_resolver(AppResolver::generation)
}

pub fn canonical_desktop_id(id: &str) -> Option<String> {
    with_resolver(|r| r.canonical_desktop_id(id))
}

pub fn desktop_record(desktop_id: &str) -> Option<DesktopEntryRecord> {
    with_resolver(|r| r.get_record(desktop_id))
}

pub fn list_visible_apps() -> Vec<DesktopEntryRecord> {
    with_resolver(AppResolver::list_visible_apps)
}

pub fn resolve_window_record(
    w: &WindowSnapshot,
    favorites: &[String],
) -> Option<DesktopEntryRecord> {
    with_resolver(|r| r.resolve_window(w, favorites))
}

pub fn is_shell_ui_app_id(app_id: &str) -> bool {
    app_id.eq_ignore_ascii_case("org.ringo.ShellUI")
        || app_id.eq_ignore_ascii_case("org.ringo.ShellUISmoke")
}

pub fn resolve_window_display_name(w: &WindowSnapshot) -> String {
    if is_shell_ui_app_id(&w.app_id) {
        let base = w
            .title
            .split(" (ディスプレイ ")
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        return base.unwrap_or("ウィジェットを編集").to_string();
    }
    if let Some(rec) = resolve_window_record(w, &[]) {
        if !rec.name.is_empty() {
            return rec.name;
        }
    }
    if !w.app_id.is_empty() {
        let seg = w.app_id.rsplit('.').next().unwrap_or(&w.app_id);
        let mut chars = seg.chars();
        if let Some(first) = chars.next() {
            return format!("{}{}", first.to_uppercase(), chars.as_str());
        }
    }
    if !w.title.is_empty() {
        return w.title.chars().take(24).collect();
    }
    "Files(RS)".to_string()
}

pub fn resolve_desktop_display_name(desktop_id: &str) -> String {
    if let Some(rec) = desktop_record(desktop_id) {
        if !rec.name.is_empty() {
            return rec.name;
        }
    }
    if let Some(info) = gio::DesktopAppInfo::new(desktop_id) {
        let name = info.name().to_string();
        if !name.is_empty() {
            return name;
        }
    }
    desktop_id
        .strip_suffix(".desktop")
        .unwrap_or(desktop_id)
        .to_string()
}

/// Active GTK icon theme name (included in Dock rebuild cache key so theme switches refresh icons).
pub fn active_icon_theme_name() -> String {
    gtk::Settings::default()
        .and_then(|s| s.gtk_icon_theme_name())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Resolves a verified `gio::Icon` for an optional `.desktop` record plus fallback window list,
/// ensuring GTK4 `lookup_by_gicon` never silently renders `"image-missing"`.
pub fn resolve_verified_gicon(
    rec: Option<&DesktopEntryRecord>,
    desktop_id_hint: Option<&str>,
    windows: &[&WindowSnapshot],
    theme: Option<&gtk::IconTheme>,
) -> Option<gio::Icon> {
    if windows.iter().any(|w| is_shell_ui_app_id(&w.app_id)) {
        if let Some(th) = theme {
            for icon_name in ["view-grid-symbolic", "preferences-desktop-apps-symbolic"] {
                if th.has_icon(icon_name) {
                    return Some(gio::ThemedIcon::from_names(&[icon_name]).upcast());
                }
            }
        }
    }

    // 1. Try `gio::DesktopAppInfo` from indexed path (preferred) or ID hint.
    let app_info = rec
        .and_then(|r| gio::DesktopAppInfo::from_filename(&r.path))
        .or_else(|| desktop_id_hint.and_then(gio::DesktopAppInfo::new));
    if let Some(gicon) = app_info.as_ref().and_then(|i| i.icon()) {
        if is_valid_gicon(&gicon, theme) {
            return Some(gicon);
        }
    }

    // 2. Try raw `Icon=` string with extensions stripped, lowercased, absolute path, or pixmaps.
    let data_dirs = with_resolver(|r| r.xdg_data_dirs());
    if let Some(icon_str) = rec.and_then(|r| r.icon.as_deref()) {
        if let Some(gicon) = resolve_icon_string(icon_str, theme, &data_dirs) {
            return Some(gicon);
        }
    }

    // 3. Tier 8: Direct IconTheme lookup from associated window identifiers.
    if let Some(th) = theme {
        for cand in tier8_icon_candidates(windows) {
            if th.has_icon(&cand) {
                return Some(gio::ThemedIcon::from_names(&[cand.as_str()]).upcast());
            }
        }
    }

    None
}

const MAX_ICON_TEX_CACHE_ENTRIES: usize = 96;
const MAX_ICON_TEX_CACHE_BYTES: usize = 12 * 1024 * 1024;
static ICON_CACHE_GEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static ICON_TEX_CACHE: RefCell<(String, ringo_ipc::BoundedLruCache<(String, i32), gdk::Texture>)> =
        RefCell::new((
            String::new(),
            ringo_ipc::BoundedLruCache::new(MAX_ICON_TEX_CACHE_ENTRIES, MAX_ICON_TEX_CACHE_BYTES),
        ));
    static FALLBACK_CAIRO_RENDERER: RefCell<Option<gtk::gsk::CairoRenderer>> =
        const { RefCell::new(None) };
}

/// Trims icon texture cache proportionally when system memory/CPU pressure escalates.
pub fn trim_for_pressure(level: ringo_ipc::PressureLevel) {
    match level {
        ringo_ipc::PressureLevel::Normal => {}
        ringo_ipc::PressureLevel::Elevated => {
            ICON_TEX_CACHE.with(|cell| {
                cell.borrow_mut()
                    .1
                    .trim_to(MAX_ICON_TEX_CACHE_ENTRIES / 2, MAX_ICON_TEX_CACHE_BYTES / 2);
            });
            trim_idle_caches();
        }
        ringo_ipc::PressureLevel::Critical => {
            ICON_TEX_CACHE.with(|cell| {
                cell.borrow_mut().1.trim_to(16, 2 * 1024 * 1024);
            });
            trim_idle_caches();
        }
    }
}

/// Monotonic counter incremented whenever the icon texture cache is explicitly invalidated.
pub fn icon_cache_generation() -> u64 {
    ICON_CACHE_GEN.load(Ordering::Relaxed)
}

/// Releases the idle fallback Cairo renderer held for off-screen icon baking.
pub fn trim_idle_caches() {
    use gtk::gsk::prelude::*;
    FALLBACK_CAIRO_RENDERER.with(|cell| {
        if let Some(renderer) = cell.borrow_mut().take() {
            renderer.unrealize();
        }
    });
}

/// Clears cached icon textures and bumps the generation counter so Dock rebuilds in-place.
pub fn invalidate_icon_texture_cache() {
    ICON_TEX_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        guard.0.clear();
        guard.1.clear();
    });
    trim_idle_caches();
    ICON_CACHE_GEN.fetch_add(1, Ordering::Relaxed);
}

fn bake_paintable_to_texture(
    paintable: &gdk::Paintable,
    target_px: i32,
    renderer: Option<&gtk::gsk::Renderer>,
) -> Option<gdk::Texture> {
    use gtk::gsk::prelude::*;

    let px = target_px.max(1) as f32;
    let ar = paintable.intrinsic_aspect_ratio();
    let (draw_w, draw_h) = if ar.is_finite() && ar > 0.01 {
        let ar = ar as f32;
        if ar >= 1.0 {
            (px, (px / ar).max(1.0))
        } else {
            ((px * ar).max(1.0), px)
        }
    } else {
        (px, px)
    };
    let ox = (px - draw_w) * 0.5;
    let oy = (px - draw_h) * 0.5;

    let snap = gtk::Snapshot::new();
    if ox.abs() > 0.01 || oy.abs() > 0.01 {
        snap.translate(&gtk::graphene::Point::new(ox, oy));
    }
    paintable.snapshot(&snap, draw_w as f64, draw_h as f64);
    let node = snap.to_node()?;
    let viewport = gtk::graphene::Rect::new(0.0, 0.0, px, px);

    if let Some(r) = renderer.filter(|r| r.is_realized()) {
        return Some(r.render_texture(&node, Some(&viewport)));
    }

    FALLBACK_CAIRO_RENDERER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let cr = gtk::gsk::CairoRenderer::new();
            if cr.realize(gdk::Surface::NONE).is_ok() {
                *slot = Some(cr);
            }
        }
        slot.as_ref().map(|r| r.render_texture(&node, Some(&viewport)))
    })
}

fn lookup_cached_icon_texture(
    cache_key: &str,
    target_px: i32,
    build: impl FnOnce() -> Option<gdk::Texture>,
) -> Option<gdk::Texture> {
    let theme_name = active_icon_theme_name();
    let key = (cache_key.to_string(), target_px);

    let hit = ICON_TEX_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.0 != theme_name {
            guard.0 = theme_name.clone();
            guard.1.clear();
        }
        guard.1.get(&key).cloned()
    });
    if hit.is_some() {
        return hit;
    }

    let tex = build()?;
    let est_bytes = (tex.width().max(1) as usize)
        .saturating_mul(tex.height().max(1) as usize)
        .saturating_mul(4);
    ICON_TEX_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.0 != theme_name {
            guard.0 = theme_name;
            guard.1.clear();
        }
        guard.1.insert(key, tex.clone(), est_bytes);
    });
    Some(tex)
}

/// Resolves and caches a high-resolution GPU-resident `gdk::Texture` for the Dock canvas,
/// sized for maximum hover magnification (`eff_size * zoom`, clamped to `16..=256` px).
#[allow(clippy::too_many_arguments)]
pub fn resolve_icon_texture(
    rec: Option<&DesktopEntryRecord>,
    desktop_id_hint: Option<&str>,
    windows: &[&WindowSnapshot],
    fallback_name: &str,
    eff_size: i32,
    zoom: f64,
    scale_factor: i32,
    renderer: Option<&gtk::gsk::Renderer>,
) -> Option<gdk::Texture> {
    let is_pixel_art = active_icon_theme_name()
        .starts_with(ringo_common::icon_style::PIXEL_ART_WRAPPER_PREFIX);
    let (hi_px, sf, target_px) = if is_pixel_art {
        (256, 1, 256)
    } else {
        let hi = ((eff_size as f64) * zoom.clamp(1.0, 3.0))
            .ceil()
            .clamp(eff_size as f64, 192.0) as i32;
        let s = scale_factor.max(1);
        (hi, s, (hi * s).clamp(16, 256))
    };

    let fast_key = rec
        .map(|r| format!("d:{}:{}", r.desktop_id, r.icon.as_deref().unwrap_or("")))
        .or_else(|| desktop_id_hint.map(|h| format!("h:{h}")))
        .or_else(|| windows.first().map(|w| format!("w:{}", w.app_id)))
        .unwrap_or_else(|| format!("f:{fallback_name}"));
    let theme_name = active_icon_theme_name();
    if let Some(hit) = ICON_TEX_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.0 != theme_name {
            guard.0 = theme_name.clone();
            guard.1.clear();
            return None;
        }
        guard.1.get(&(fast_key.clone(), target_px)).cloned()
    }) {
        return Some(hit);
    }

    let display = gdk::Display::default()?;
    let theme = gtk::IconTheme::for_display(&display);
    let gicon = resolve_verified_gicon(rec, desktop_id_hint, windows, Some(&theme));
    let cache_key = match gicon.as_ref() {
        Some(ic) => gio::prelude::IconExt::to_string(ic)
            .map(|s| format!("g:{s}"))
            .unwrap_or_else(|| format!("f:{fallback_name}")),
        None => format!("f:{fallback_name}"),
    };

    let tex = lookup_cached_icon_texture(&cache_key, target_px, || {
        let paintable = match gicon.as_ref() {
            Some(ic) => theme.lookup_by_gicon(
                ic,
                hi_px,
                sf,
                gtk::TextDirection::None,
                gtk::IconLookupFlags::empty(),
            ),
            None => theme.lookup_icon(
                fallback_name,
                &[],
                hi_px,
                sf,
                gtk::TextDirection::None,
                gtk::IconLookupFlags::empty(),
            ),
        };
        bake_paintable_to_texture(&paintable.upcast(), target_px, renderer)
    })?;
    if fast_key != cache_key {
        ICON_TEX_CACHE.with(|cell| {
            let mut guard = cell.borrow_mut();
            if guard.0 == theme_name {
                guard.1.insert((fast_key, target_px), tex.clone(), 64);
            }
        });
    }
    Some(tex)
}

/// Resolves and caches a named icon as a GPU-resident `gdk::Texture` (e.g. Trash icon refresh).
pub fn resolve_named_icon_texture(
    icon_name: &str,
    pixel_size: i32,
    scale_factor: i32,
    renderer: Option<&gtk::gsk::Renderer>,
) -> Option<gdk::Texture> {
    let is_pixel_art = active_icon_theme_name()
        .starts_with(ringo_common::icon_style::PIXEL_ART_WRAPPER_PREFIX);
    let (hi_px, sf, target_px) = if is_pixel_art {
        (256, 1, 256)
    } else {
        let hi = pixel_size.clamp(16, 192);
        let s = scale_factor.max(1);
        (hi, s, (hi * s).clamp(16, 256))
    };
    let display = gdk::Display::default()?;
    let theme = gtk::IconTheme::for_display(&display);
    let cache_key = format!("n:{icon_name}");

    lookup_cached_icon_texture(&cache_key, target_px, || {
        let paintable = theme.lookup_icon(
            icon_name,
            &[],
            hi_px,
            sf,
            gtk::TextDirection::None,
            gtk::IconLookupFlags::empty(),
        );
        bake_paintable_to_texture(&paintable.upcast(), target_px, renderer)
    })
}

/// Builds a crisp high-resolution `gtk::Picture` (or `gtk::Image` fallback if no display)
/// sized for the configured maximum magnification (`eff_size * zoom`, clamped up to 192px).
pub fn build_icon_widget(
    rec: Option<&DesktopEntryRecord>,
    desktop_id_hint: Option<&str>,
    windows: &[&WindowSnapshot],
    fallback_name: &str,
    eff_size: i32,
    zoom: f64,
    scale_factor: i32,
) -> (gtk::Widget, Option<gtk::Picture>) {
    let hi_px = ((eff_size as f64) * zoom.clamp(1.0, 3.0))
        .ceil()
        .clamp(eff_size as f64, 192.0) as i32;
    let sf = scale_factor.max(1);

    if let Some(display) = gdk::Display::default() {
        let theme = gtk::IconTheme::for_display(&display);
        let gicon = resolve_verified_gicon(rec, desktop_id_hint, windows, Some(&theme));
        let paintable = match gicon.as_ref() {
            Some(ic) => theme.lookup_by_gicon(
                ic,
                hi_px,
                sf,
                gtk::TextDirection::None,
                gtk::IconLookupFlags::empty(),
            ),
            None => theme.lookup_icon(
                fallback_name,
                &[],
                hi_px,
                sf,
                gtk::TextDirection::None,
                gtk::IconLookupFlags::empty(),
            ),
        };
        let pic = gtk::Picture::for_paintable(&paintable);
        pic.set_size_request(eff_size, eff_size);
        pic.set_can_shrink(true);
        pic.set_content_fit(gtk::ContentFit::Contain);
        pic.set_halign(gtk::Align::Center);
        pic.set_valign(gtk::Align::Center);
        return (pic.clone().upcast(), Some(pic));
    }

    let gicon = resolve_verified_gicon(rec, desktop_id_hint, windows, None);
    let img = match gicon.as_ref() {
        Some(ic) => gtk::Image::from_gicon(ic),
        None => gtk::Image::from_icon_name(fallback_name),
    };
    img.set_pixel_size(eff_size);
    (img.upcast(), None)
}

pub fn build_app_icon_image(
    rec: Option<&DesktopEntryRecord>,
    desktop_id_hint: Option<&str>,
    windows: &[&WindowSnapshot],
    pixel_size: i32,
) -> gtk::Image {
    let theme = gdk::Display::default().map(|d| gtk::IconTheme::for_display(&d));
    let gicon = resolve_verified_gicon(rec, desktop_id_hint, windows, theme.as_ref());
    let img = match gicon.as_ref() {
        Some(ic) => gtk::Image::from_gicon(ic),
        None => gtk::Image::from_icon_name("application-x-executable"),
    };
    img.set_pixel_size(pixel_size);
    img.set_halign(gtk::Align::Center);
    img.set_valign(gtk::Align::Center);
    img
}

pub fn build_window_icon_image(w: &WindowSnapshot, pixel_size: i32) -> gtk::Image {
    let rec = resolve_window_record(w, &[]);
    let theme = gdk::Display::default().map(|d| gtk::IconTheme::for_display(&d));
    let gicon = resolve_verified_gicon(
        rec.as_ref(),
        rec.as_ref().map(|r| r.desktop_id.as_str()),
        &[w],
        theme.as_ref(),
    );
    let img = match gicon.as_ref() {
        Some(ic) => gtk::Image::from_gicon(ic),
        None => gtk::Image::from_icon_name("application-x-executable"),
    };
    img.set_pixel_size(pixel_size);
    img
}

pub fn build_desktop_icon_image(desktop_id: &str, pixel_size: i32) -> gtk::Image {
    let rec = desktop_record(desktop_id);
    let theme = gdk::Display::default().map(|d| gtk::IconTheme::for_display(&d));
    let gicon = resolve_verified_gicon(
        rec.as_ref(),
        Some(desktop_id),
        &[],
        theme.as_ref(),
    );
    let img = match gicon.as_ref() {
        Some(ic) => gtk::Image::from_gicon(ic),
        None => gtk::Image::from_icon_name("application-x-executable"),
    };
    img.set_pixel_size(pixel_size);
    img
}

fn is_valid_gicon(gicon: &gio::Icon, theme: Option<&gtk::IconTheme>) -> bool {
    if let Some(file_icon) = gicon.downcast_ref::<gio::FileIcon>() {
        return file_icon.file().path().is_some_and(|p| p.exists());
    }
    match theme {
        Some(th) => th.has_gicon(gicon),
        None => true,
    }
}

fn resolve_icon_string(
    icon_str: &str,
    theme: Option<&gtk::IconTheme>,
    data_dirs: &[PathBuf],
) -> Option<gio::Icon> {
    let trimmed = icon_str.trim();
    if trimmed.is_empty() {
        return None;
    }

    let path = Path::new(trimmed);
    if path.is_absolute() {
        if path.exists() {
            return Some(gio::FileIcon::new(&gio::File::for_path(path)).upcast());
        }
        return None;
    }

    let stripped = strip_icon_extension(trimmed);
    let lower = stripped.to_ascii_lowercase();
    let mut name_candidates = vec![trimmed, stripped];
    if lower != stripped && lower != trimmed {
        name_candidates.push(&lower);
    }

    if let Some(th) = theme {
        for name in &name_candidates {
            if !name.is_empty() && th.has_icon(name) {
                return Some(gio::ThemedIcon::from_names(&[*name]).upcast());
            }
        }
    }

    for dir in data_dirs {
        let pixmaps = dir.join("pixmaps");
        if !pixmaps.is_dir() {
            continue;
        }
        let exact = pixmaps.join(trimmed);
        if exact.is_file() {
            return Some(gio::FileIcon::new(&gio::File::for_path(exact)).upcast());
        }
        for ext in ICON_EXTENSIONS {
            let cand = pixmaps.join(format!("{stripped}{ext}"));
            if cand.is_file() {
                return Some(gio::FileIcon::new(&gio::File::for_path(cand)).upcast());
            }
        }
    }

    None
}

fn tier8_icon_candidates(windows: &[&WindowSnapshot]) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    for w in windows {
        for raw in [&w.app_id, &w.wm_class, &w.wm_class_instance] {
            let t = raw.trim();
            if t.is_empty() {
                continue;
            }
            push(t.to_string());
            push(t.to_ascii_lowercase());
            let unwrapped = strip_nix_wrapper(t);
            push(unwrapped.to_string());
            push(unwrapped.to_ascii_lowercase());
            if let Some(no_ver) = strip_version_suffix(unwrapped) {
                push(no_ver.to_string());
                push(no_ver.to_ascii_lowercase());
            }
            if let Some(no_app) = strip_app_suffix(unwrapped) {
                push(no_app.to_string());
                push(no_app.to_ascii_lowercase());
            }
            if t.contains('.') {
                if let Some(last) = t.rsplit('.').next() {
                    let ll = last.to_ascii_lowercase();
                    if ll.len() >= 3 && !is_generic_rdns_segment(&ll) {
                        push(last.to_string());
                        push(ll);
                    }
                }
            }
        }
    }
    out
}

fn rank_candidate<'a>(
    rec: &'a DesktopEntryRecord,
    favorites: &[String],
    current_desktops: &[String],
) -> (bool, u8, bool, bool, bool, std::cmp::Reverse<usize>, std::cmp::Reverse<&'a str>) {
    let not_excluded = !rec
        .not_show_in
        .iter()
        .any(|d| current_desktops.iter().any(|cur| cur.eq_ignore_ascii_case(d)));

    let only_show_score = if rec.only_show_in.is_empty()
        || rec
            .only_show_in
            .iter()
            .any(|d| current_desktops.iter().any(|cur| cur.eq_ignore_ascii_case(d)))
    {
        2u8
    } else if current_desktops
        .iter()
        .any(|cur| cur.eq_ignore_ascii_case("ringo"))
        && rec
            .only_show_in
            .iter()
            .any(|d| d.eq_ignore_ascii_case("gnome"))
    {
        1u8
    } else {
        0u8
    };

    let is_fav = favorites.iter().any(|f| {
        f == &rec.desktop_id || f.eq_ignore_ascii_case(&rec.desktop_id)
    });

    (
        not_excluded,
        only_show_score,
        is_fav,
        !rec.no_display,
        rec.icon.is_some(),
        std::cmp::Reverse(rec.dir_priority),
        std::cmp::Reverse(rec.desktop_id.as_str()),
    )
}

fn push_unique(map: &mut HashMap<String, Vec<usize>>, key: String, idx: usize) {
    let list = map.entry(key).or_default();
    if !list.contains(&idx) {
        list.push(idx);
    }
}

fn is_generic_exec_bin(lower: &str) -> bool {
    GENERIC_EXEC_BINS.contains(&lower)
}

fn is_generic_rdns_segment(lower: &str) -> bool {
    GENERIC_RDNS_SEGMENTS.contains(&lower)
}

fn strip_icon_extension(s: &str) -> &str {
    let lower = s.to_ascii_lowercase();
    for ext in ICON_EXTENSIONS {
        if lower.ends_with(ext) && s.len() > ext.len() {
            return &s[..s.len() - ext.len()];
        }
    }
    s
}

/// Strips NixOS wrapper naming such as `.virt-manager-wrapped` -> `virt-manager`
/// or `foo-wrapped` -> `foo`.
pub fn strip_nix_wrapper(s: &str) -> &str {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix('.').and_then(|r| r.strip_suffix("-wrapped")) {
        if !rest.is_empty() {
            return rest;
        }
    }
    if let Some(rest) = t.strip_suffix("-wrapped") {
        if !rest.is_empty() {
            return rest;
        }
    }
    t
}

/// Strips a trailing version suffix like `gimp-3.0` -> `Some("gimp")`.
pub fn strip_version_suffix(s: &str) -> Option<&str> {
    let t = s.trim();
    let idx = t.rfind('-')?;
    let prefix = &t[..idx];
    let suffix = &t[idx + 1..];
    if prefix.is_empty() || suffix.is_empty() {
        return None;
    }
    let has_digit = suffix.chars().any(|c| c.is_ascii_digit());
    let valid_ver = suffix
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.');
    if has_digit && valid_ver {
        Some(prefix)
    } else {
        None
    }
}

/// Strips a trailing `-app` or `_app` packaging suffix (e.g. `antigravity-app` -> `Some("antigravity")`)
/// while rejecting short or generic prefixes such as `ui-app`, `node-app`, or `client-app`.
pub fn strip_app_suffix(s: &str) -> Option<&str> {
    let t = s.trim();
    let bytes = t.as_bytes();
    if bytes.len() < 7 {
        return None;
    }
    let split = bytes.len() - 4;
    let tail = &bytes[split..];
    if !(tail.eq_ignore_ascii_case(b"-app") || tail.eq_ignore_ascii_case(b"_app")) {
        return None;
    }
    // Safe UTF-8 boundary: tail is strictly ASCII (`-app` / `_app`).
    let prefix = &t[..split];
    if prefix.len() < 3 {
        return None;
    }
    let lower = prefix.to_ascii_lowercase();
    if is_generic_exec_bin(&lower) || is_generic_rdns_segment(&lower) {
        return None;
    }
    Some(prefix)
}

fn normalize_identity_token(s: &str) -> String {
    let base = s.trim().strip_suffix(".desktop").unwrap_or(s.trim());
    strip_nix_wrapper(base).to_ascii_lowercase()
}

pub fn parse_flatpak_id_from_info(content: &str) -> Option<String> {
    let mut in_app = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_app = trimmed == "[Application]";
            continue;
        }
        if in_app {
            if let Some(val) = trimmed.strip_prefix("name=") {
                let name = val.trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

pub fn parse_flatpak_id_from_cgroup(content: &str) -> Option<String> {
    for line in content.lines() {
        let Some(pos) = line.find("app-flatpak-") else {
            continue;
        };
        let rest = &line[pos + "app-flatpak-".len()..];
        let scope = rest.split('/').next().unwrap_or(rest).trim();
        let without_scope = scope.strip_suffix(".scope").unwrap_or(scope);
        let id_part = match without_scope.rfind('-') {
            Some(idx) if without_scope[idx + 1..].chars().all(|c| c.is_ascii_digit()) => {
                &without_scope[..idx]
            }
            _ => without_scope,
        };
        let unescaped = unescape_systemd_unit(id_part);
        if !unescaped.is_empty() {
            return Some(unescaped);
        }
    }
    None
}

fn unescape_systemd_unit(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 2..i + 4]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_proc_hints(pid: u32) -> ProcHints {
    let flatpak_info_path = format!("/proc/{pid}/root/.flatpak-info");
    let flatpak_id = fs::read_to_string(&flatpak_info_path)
        .ok()
        .and_then(|c| parse_flatpak_id_from_info(&c))
        .or_else(|| {
            let cgroup_path = format!("/proc/{pid}/cgroup");
            fs::read_to_string(cgroup_path)
                .ok()
                .and_then(|c| parse_flatpak_id_from_cgroup(&c))
        });

    let exe_bin = fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));

    ProcHints {
        flatpak_id,
        exe_bin,
    }
}

fn parse_current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_else(|_| "Ringo".to_string())
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn preferred_locales() -> Vec<String> {
    let raw = std::env::var("LC_ALL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LC_MESSAGES").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("LANG").ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let base = raw.split('.').next().unwrap_or(&raw).split('@').next().unwrap_or(&raw);
    let mut out = Vec::new();
    if !base.is_empty() && !base.eq_ignore_ascii_case("C") && !base.eq_ignore_ascii_case("POSIX") {
        out.push(base.to_string());
        if let Some((lang, _)) = base.split_once('_') {
            if !lang.is_empty() && !out.iter().any(|x| x == lang) {
                out.push(lang.to_string());
            }
        }
    }
    if !out.iter().any(|x| x == "ja") {
        out.push("ja".to_string());
    }
    out
}

fn collect_xdg_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        push(PathBuf::from(data_home));
    } else if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        push(PathBuf::from(home).join(".local/share"));
    }

    let xdg_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    for part in xdg_dirs.split(':') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            push(PathBuf::from(trimmed));
        }
    }
    dirs
}

fn read_dir_fingerprints(dirs: &[PathBuf]) -> Vec<Option<DirFingerprint>> {
    dirs.iter()
        .map(|d| {
            fs::metadata(d).ok().map(|m| DirFingerprint {
                mtime: m.modified().ok(),
                dev: m.dev(),
                ino: m.ino(),
            })
        })
        .collect()
}

fn scan_app_dirs(app_dirs: &[PathBuf], locales: &[String]) -> Vec<DesktopEntryRecord> {
    let mut records = Vec::new();
    let mut seen_ids = HashSet::new();
    for (dir_priority, dir) in app_dirs.iter().enumerate() {
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_desktop_files(dir, dir, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (desktop_id, path) in files {
            // Insert BEFORE checking Hidden=true or Type=Application so a higher-precedence
            // Hidden=true file shadows lower-precedence entries per XDG specification.
            if !seen_ids.insert(desktop_id.clone()) {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            if let Some(rec) = parse_desktop_entry(&desktop_id, &path, &content, dir_priority, locales) {
                records.push(rec);
            }
        }
    }
    records
}

fn collect_desktop_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_desktop_files(root, &path, out);
        } else if ft.is_file() || ft.is_symlink() {
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let id = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("-");
            out.push((id, path));
        }
    }
}

fn parse_desktop_entry(
    desktop_id: &str,
    path: &Path,
    content: &str,
    dir_priority: usize,
    locales: &[String],
) -> Option<DesktopEntryRecord> {
    let mut in_main = false;
    let mut entry_type: Option<String> = None;
    let mut hidden = false;
    let mut no_display = false;
    let mut name_default: Option<String> = None;
    let mut name_localized: HashMap<String, String> = HashMap::new();
    let mut icon: Option<String> = None;
    let mut startup_wm_class: Option<String> = None;
    let mut x_flatpak: Option<String> = None;
    let mut exec_raw: Option<String> = None;
    let mut try_exec_raw: Option<String> = None;
    let mut only_show_in = Vec::new();
    let mut not_show_in = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_main = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = Some(val.to_string()),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Name" => name_default = Some(val.to_string()),
            "Icon" if !val.is_empty() => icon = Some(val.to_string()),
            "StartupWMClass" if !val.is_empty() => startup_wm_class = Some(val.to_string()),
            "X-Flatpak" if !val.is_empty() => x_flatpak = Some(val.to_string()),
            "Exec" if !val.is_empty() => exec_raw = Some(val.to_string()),
            "TryExec" if !val.is_empty() => try_exec_raw = Some(val.to_string()),
            "OnlyShowIn" => only_show_in = parse_semicolon_list(val),
            "NotShowIn" => not_show_in = parse_semicolon_list(val),
            _ if key.starts_with("Name[") && key.ends_with(']') => {
                let loc = &key[5..key.len() - 1];
                if !val.is_empty() {
                    name_localized.insert(loc.to_string(), val.to_string());
                }
            }
            _ => {}
        }
    }

    if hidden {
        return None;
    }
    if let Some(t) = entry_type.as_deref() {
        if t != "Application" {
            return None;
        }
    } else {
        return None;
    }

    let stem = desktop_id
        .strip_suffix(".desktop")
        .unwrap_or(desktop_id)
        .to_string();

    let name = locales
        .iter()
        .find_map(|loc| name_localized.get(loc).cloned())
        .or(name_default)
        .unwrap_or_else(|| stem.clone());

    let exec_tokens = exec_raw.as_deref().map(tokenize_exec).unwrap_or_default();
    let exec_bin = parse_exec_basename(&exec_tokens);
    let exec_flatpak = parse_flatpak_id_from_exec(&exec_tokens);
    let try_exec_bin = try_exec_raw.as_deref().and_then(path_basename);

    Some(DesktopEntryRecord {
        desktop_id: desktop_id.to_string(),
        stem,
        path: path.to_path_buf(),
        name,
        icon,
        startup_wm_class,
        x_flatpak: x_flatpak.or(exec_flatpak),
        exec_bin,
        try_exec_bin,
        no_display,
        only_show_in,
        not_show_in,
        dir_priority,
    })
}

fn parse_semicolon_list(val: &str) -> Vec<String> {
    val.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn tokenize_exec(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == '\\' {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                } else if c == q {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                ch if ch.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn path_basename(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    Path::new(trimmed)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
}

fn parse_exec_basename(tokens: &[String]) -> Option<String> {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let base = path_basename(tok)?;
        if base == "env" {
            i += 1;
            continue;
        }
        if tok.contains('=') && !tok.starts_with('/') && !tok.starts_with('.') {
            i += 1;
            continue;
        }
        return Some(base);
    }
    None
}

fn parse_flatpak_id_from_exec(tokens: &[String]) -> Option<String> {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let base = path_basename(tok).unwrap_or_default();
        if base == "env" || (tok.contains('=') && !tok.starts_with('/')) {
            i += 1;
            continue;
        }
        if base != "flatpak" {
            return None;
        }
        if tokens.get(i + 1).map(String::as_str) != Some("run") {
            return None;
        }
        for arg in &tokens[i + 2..] {
            if arg.starts_with('-') || arg.starts_with('@') || arg.starts_with('%') {
                continue;
            }
            if arg.contains('.') {
                return Some(arg.clone());
            }
            break;
        }
        return None;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(
        desktop_id: &str,
        wm: Option<&str>,
        exec_bin: Option<&str>,
        icon: Option<&str>,
    ) -> DesktopEntryRecord {
        let stem = desktop_id
            .strip_suffix(".desktop")
            .unwrap_or(desktop_id)
            .to_string();
        DesktopEntryRecord {
            desktop_id: desktop_id.to_string(),
            stem: stem.clone(),
            path: PathBuf::from(format!("/fake/{desktop_id}")),
            name: stem,
            icon: icon.map(str::to_string),
            startup_wm_class: wm.map(str::to_string),
            x_flatpak: None,
            exec_bin: exec_bin.map(str::to_string),
            try_exec_bin: None,
            no_display: false,
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
            dir_priority: 0,
        }
    }

    fn id<'a>(app_id: &'a str) -> WindowIdentity<'a> {
        WindowIdentity {
            app_id,
            wm_class: app_id,
            wm_class_instance: app_id,
            gtk_application_id: None,
            flatpak_id: None,
            proc_exe_bin: None,
        }
    }

    #[test]
    fn resolves_startup_wm_class_mismatches() {
        let records = vec![
            rec("antigravity-hub.desktop", Some("antigravity"), Some("antigravity"), Some("antigravity")),
            rec(
                "org.nixos.YouTubeDesktop.desktop",
                Some("chrome-www.youtube.com__-Default"),
                Some("youtube-desktop"),
                Some("org.nixos.YouTubeDesktop"),
            ),
            rec("com.google.Chrome.desktop", Some("google-chrome"), Some("flatpak"), Some("com.google.Chrome")),
            rec("com.usebottles.bottles.LINE.desktop", Some("line.exe"), Some("line-windows"), Some("com.usebottles.bottles.LINE")),
            rec("com.tradingview.tradingview.desktop", Some("TradingView"), Some("flatpak"), Some("com.tradingview.tradingview")),
            rec("win11-looking-glass.desktop", Some("looking-glass-client"), Some("looking-glass-client"), Some("win11-looking-glass")),
        ];
        let idx = DesktopIndex::from_records(records, vec!["Ringo".into()]);

        let cases = [
            ("antigravity", "antigravity-hub.desktop"),
            ("chrome-www.youtube.com__-Default", "org.nixos.YouTubeDesktop.desktop"),
            ("google-chrome", "com.google.Chrome.desktop"),
            ("line.exe", "com.usebottles.bottles.LINE.desktop"),
            ("TradingView", "com.tradingview.tradingview.desktop"),
            ("looking-glass-client", "win11-looking-glass.desktop"),
        ];
        for (app_id, expected) in cases {
            let got = idx.resolve_identity(&id(app_id), &[]).map(|r| r.desktop_id.as_str());
            assert_eq!(got, Some(expected), "failed for app_id={app_id}");
        }
    }

    #[test]
    fn resolves_case_insensitive_gtk_app_id_and_x11_instance() {
        let records = vec![
            rec("chatgpt.desktop", None, Some("chatgpt"), Some("chatgpt")),
            rec("com.anthropic.Claude.desktop", Some("com.anthropic.Claude"), Some("claude-desktop"), Some("claude-desktop")),
            rec("org.nixos.SystemSettings.desktop", Some("org.gnome.Settings"), Some("nixos-system-settings"), Some("org.nixos.SystemSettings")),
        ];
        let idx = DesktopIndex::from_records(records, vec!["Ringo".into()]);

        // Case-insensitive desktop_id match.
        assert_eq!(
            idx.resolve_identity(&id("ChatGPT"), &[]).map(|r| r.desktop_id.as_str()),
            Some("chatgpt.desktop")
        );

        // `gtk_application_id` takes precedence over mismatched `app_id`.
        let gtk_win = WindowIdentity {
            app_id: "org.gnome.Settings",
            wm_class: "org.gnome.Settings",
            wm_class_instance: "org.gnome.Settings",
            gtk_application_id: Some("org.nixos.SystemSettings"),
            flatpak_id: None,
            proc_exe_bin: None,
        };
        assert_eq!(
            idx.resolve_identity(&gtk_win, &[]).map(|r| r.desktop_id.as_str()),
            Some("org.nixos.SystemSettings.desktop")
        );

        // X11 `wm_class_instance` fallback when class is unknown.
        let x11_win = WindowIdentity {
            app_id: "SomeGenericClass",
            wm_class: "SomeGenericClass",
            wm_class_instance: "com.anthropic.Claude",
            gtk_application_id: None,
            flatpak_id: None,
            proc_exe_bin: None,
        };
        assert_eq!(
            idx.resolve_identity(&x11_win, &[]).map(|r| r.desktop_id.as_str()),
            Some("com.anthropic.Claude.desktop")
        );
    }

    #[test]
    fn disambiguates_duplicate_startup_wm_class() {
        let mut kde = rec("gnome-system-monitor-kde.desktop", Some("gnome-system-monitor"), None, Some("org.gnome.SystemMonitor"));
        kde.only_show_in = vec!["KDE".into()];

        let mut gnome = rec("org.gnome.SystemMonitor.desktop", Some("gnome-system-monitor"), None, Some("org.gnome.SystemMonitor"));
        gnome.not_show_in = vec!["KDE".into()];

        let mut hidden_handler = rec("aaa-handler.desktop", Some("my-app"), None, None);
        hidden_handler.no_display = true;

        let visible_app = rec("zzz-app.desktop", Some("my-app"), None, Some("my-app"));

        let fav_a = rec("fav-a.desktop", Some("shared"), None, Some("shared"));
        let fav_b = rec("fav-b.desktop", Some("shared"), None, Some("shared"));

        let idx = DesktopIndex::from_records(
            vec![kde, gnome, hidden_handler, visible_app, fav_a, fav_b],
            vec!["Ringo".into()],
        );

        assert_eq!(
            idx.resolve_identity(&id("gnome-system-monitor"), &[]).map(|r| r.desktop_id.as_str()),
            Some("org.gnome.SystemMonitor.desktop")
        );
        assert_eq!(
            idx.resolve_identity(&id("my-app"), &[]).map(|r| r.desktop_id.as_str()),
            Some("zzz-app.desktop")
        );
        assert_eq!(
            idx.resolve_identity(&id("shared"), &["fav-b.desktop".into()]).map(|r| r.desktop_id.as_str()),
            Some("fav-b.desktop")
        );
    }

    #[test]
    fn resolves_nix_wrapper_version_suffix_exec_rdns_and_steamwebhelper() {
        let records = vec![
            rec("virt-manager.desktop", Some(".virt-manager-wrapped"), Some("virt-manager"), Some("virt-manager")),
            rec("org.gimp.GIMP.desktop", Some("gimp"), Some("flatpak"), Some("org.gimp.GIMP")),
            rec("com.dec05eba.gpu_screen_recorder.desktop", None, Some("gpu-screen-recorder-gtk"), Some("com.dec05eba.gpu_screen_recorder")),
            rec("org.gnome.Console.desktop", None, Some("kgx"), Some("org.gnome.Console")),
            rec("flatpak-dummy.desktop", None, Some("flatpak"), Some("flatpak")),
            rec("xdg-dummy.desktop", None, Some("xdg-open"), Some("xdg-open")),
            rec("gapp-dummy.desktop", None, Some("gapplication"), Some("gapplication")),
            rec("md.obsidian.Obsidian.desktop", None, Some("flatpak"), Some("md.obsidian.Obsidian")),
            rec("com.anthropic.Claude.desktop", None, Some("claude-desktop"), Some("claude-desktop")),
            rec("com.example.Desktop.desktop", None, Some("example"), Some("example")),
            rec("com.example.Client.desktop", None, Some("example"), Some("example")),
            rec("com.example.Studio.desktop", None, Some("example"), Some("example")),
            rec("steam.desktop", None, Some("steam"), Some("steam")),
        ];
        let idx = DesktopIndex::from_records(records, vec!["Ringo".into()]);

        assert_eq!(
            idx.resolve_identity(&id(".virt-manager-wrapped"), &[]).map(|r| r.desktop_id.as_str()),
            Some("virt-manager.desktop")
        );
        assert_eq!(
            idx.resolve_identity(&id("gimp-3.0"), &[]).map(|r| r.desktop_id.as_str()),
            Some("org.gimp.GIMP.desktop")
        );
        assert_eq!(
            idx.resolve_identity(&id("gpu-screen-recorder-gtk"), &[]).map(|r| r.desktop_id.as_str()),
            Some("com.dec05eba.gpu_screen_recorder.desktop")
        );
        assert_eq!(
            idx.resolve_identity(&id("kgx"), &[]).map(|r| r.desktop_id.as_str()),
            Some("org.gnome.Console.desktop")
        );
        // Generic Exec bins must be rejected.
        assert_eq!(idx.resolve_identity(&id("flatpak"), &[]), None);
        assert_eq!(idx.resolve_identity(&id("xdg-open"), &[]), None);
        assert_eq!(idx.resolve_identity(&id("gapplication"), &[]), None);

        // Non-generic reverse-DNS last segments match.
        assert_eq!(
            idx.resolve_identity(&id("obsidian"), &[]).map(|r| r.desktop_id.as_str()),
            Some("md.obsidian.Obsidian.desktop")
        );
        assert_eq!(
            idx.resolve_identity(&id("Claude"), &[]).map(|r| r.desktop_id.as_str()),
            Some("com.anthropic.Claude.desktop")
        );
        // Generic reverse-DNS last segments must be rejected.
        assert_eq!(idx.resolve_identity(&id("desktop"), &[]), None);
        assert_eq!(idx.resolve_identity(&id("client"), &[]), None);
        assert_eq!(idx.resolve_identity(&id("studio"), &[]), None);

        // Steam helper alias.
        assert_eq!(
            idx.resolve_identity(&id("steamwebhelper"), &[]).map(|r| r.desktop_id.as_str()),
            Some("steam.desktop")
        );
    }

    #[test]
    fn flatpak_parsers_and_startup_wm_class_priority_over_flatpak() {
        let info = "[Application]\nname=com.google.Chrome\nruntime=org.freedesktop.Platform/x86_64/24.08\n";
        assert_eq!(parse_flatpak_id_from_info(info).as_deref(), Some("com.google.Chrome"));

        let cg1 = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-com.google.Chrome-12345.scope\n";
        assert_eq!(parse_flatpak_id_from_cgroup(cg1).as_deref(), Some("com.google.Chrome"));

        let cg2 = "0::/user.slice/app-flatpak-org.gnome.Foo\\x2dBar-999.scope\n";
        assert_eq!(parse_flatpak_id_from_cgroup(cg2).as_deref(), Some("org.gnome.Foo-Bar"));

        let mut chrome = rec("com.google.Chrome.desktop", Some("google-chrome"), Some("flatpak"), Some("com.google.Chrome"));
        chrome.x_flatpak = Some("com.google.Chrome".into());
        let yt = rec(
            "org.nixos.YouTubeDesktop.desktop",
            Some("chrome-www.youtube.com__-Default"),
            Some("youtube-desktop"),
            Some("org.nixos.YouTubeDesktop"),
        );
        let idx = DesktopIndex::from_records(vec![chrome, yt], vec!["Ringo".into()]);

        // Web app launched inside Flatpak Chrome MUST resolve to YouTube, not Chrome.
        let yt_in_chrome = WindowIdentity {
            app_id: "chrome-www.youtube.com__-Default",
            wm_class: "chrome-www.youtube.com__-Default",
            wm_class_instance: "chrome-www.youtube.com__-Default",
            gtk_application_id: None,
            flatpak_id: Some("com.google.Chrome"),
            proc_exe_bin: Some("chrome"),
        };
        assert_eq!(
            idx.resolve_identity(&yt_in_chrome, &[]).map(|r| r.desktop_id.as_str()),
            Some("org.nixos.YouTubeDesktop.desktop")
        );

        // Unrecognized window inside Flatpak Chrome falls back to Chrome via Tier 6.
        let unknown_in_chrome = WindowIdentity {
            app_id: "some-random-window-id",
            wm_class: "some-random-window-id",
            wm_class_instance: "",
            gtk_application_id: None,
            flatpak_id: Some("com.google.Chrome"),
            proc_exe_bin: Some("chrome"),
        };
        assert_eq!(
            idx.resolve_identity(&unknown_in_chrome, &[]).map(|r| r.desktop_id.as_str()),
            Some("com.google.Chrome.desktop")
        );
    }

    #[test]
    fn xdg_dir_precedence_and_hidden_shadowing() {
        let base = std::env::temp_dir().join(format!(
            "ringo-app-resolver-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let high = base.join("high");
        let low = base.join("low");
        fs::create_dir_all(&high).unwrap();
        fs::create_dir_all(&low).unwrap();

        fs::write(
            high.join("shadowed.desktop"),
            "[Desktop Entry]\nType=Application\nName=Shadowed\nHidden=true\n",
        )
        .unwrap();
        fs::write(
            low.join("shadowed.desktop"),
            "[Desktop Entry]\nType=Application\nName=Low\nIcon=low\nStartupWMClass=shadowed-wm\n",
        )
        .unwrap();
        fs::write(
            high.join("override.desktop"),
            "[Desktop Entry]\nType=Application\nName=HighName\nName[ja]=高優先度\nIcon=high-icon\nStartupWMClass=ov-wm\n",
        )
        .unwrap();
        fs::write(
            low.join("override.desktop"),
            "[Desktop Entry]\nType=Application\nName=LowName\nIcon=low-icon\nStartupWMClass=ov-wm\n",
        )
        .unwrap();

        let records = scan_app_dirs(&[high.clone(), low.clone()], &["ja".into()]);
        let idx = DesktopIndex::from_records(records, vec!["Ringo".into()]);

        assert!(idx.get_by_desktop_id("shadowed.desktop").is_none());
        assert!(idx.resolve_identity(&id("shadowed-wm"), &[]).is_none());
        let ov = idx.resolve_identity(&id("ov-wm"), &[]).unwrap();
        assert_eq!(ov.name, "高優先度");
        assert_eq!(ov.icon.as_deref(), Some("high-icon"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn visible_records_filters_hidden_desktops_and_shell_ui() {
        let mut hidden = rec("hidden.desktop", None, Some("hidden"), None);
        hidden.no_display = true;

        let mut not_ringo = rec("not-ringo.desktop", None, Some("not-ringo"), None);
        not_ringo.not_show_in = vec!["Ringo".into()];

        let mut gnome_only = rec("gnome-app.desktop", None, Some("gnome-app"), None);
        gnome_only.only_show_in = vec!["GNOME".into()];
        gnome_only.name = "Alpha".into();

        let mut kde_only = rec("kde-app.desktop", None, Some("kde-app"), None);
        kde_only.only_show_in = vec!["KDE".into()];

        let shell_ui = rec("org.ringo.ShellUI.desktop", None, Some("ringo-shell-ui"), None);
        let mut normal = rec("zebra.desktop", None, Some("zebra"), None);
        normal.name = "Zebra".into();

        let idx = DesktopIndex::from_records(
            vec![hidden, not_ringo, normal, gnome_only, kde_only, shell_ui],
            vec!["Ringo".into()],
        );
        let visible: Vec<String> = idx
            .visible_records()
            .into_iter()
            .map(|r| r.desktop_id)
            .collect();
        assert_eq!(visible, vec!["gnome-app.desktop", "zebra.desktop"]);
    }

    #[test]
    fn resolves_antigravity_app_suffix_and_exec_fallback() {
        let updated_idx = DesktopIndex::from_records(
            vec![rec(
                "antigravity-hub.desktop",
                Some("antigravity-app"),
                Some("antigravity"),
                Some("antigravity"),
            )],
            vec!["Ringo".into()],
        );
        assert_eq!(
            updated_idx
                .resolve_identity(&id("antigravity-app"), &[])
                .map(|r| r.desktop_id.as_str()),
            Some("antigravity-hub.desktop")
        );
        assert_eq!(
            updated_idx
                .resolve_identity(&id("antigravity"), &[])
                .map(|r| r.desktop_id.as_str()),
            Some("antigravity-hub.desktop")
        );

        let stale_idx = DesktopIndex::from_records(
            vec![rec(
                "antigravity-hub.desktop",
                Some("antigravity"),
                Some("antigravity"),
                Some("antigravity"),
            )],
            vec!["Ringo".into()],
        );
        assert_eq!(
            stale_idx
                .resolve_identity(&id("antigravity-app"), &[])
                .map(|r| r.desktop_id.as_str()),
            Some("antigravity-hub.desktop")
        );
    }

    #[test]
    fn strip_app_suffix_rejects_generic_and_short_prefixes() {
        assert_eq!(strip_app_suffix("antigravity-app"), Some("antigravity"));
        assert_eq!(strip_app_suffix("Foo_APP"), Some("Foo"));
        assert_eq!(strip_app_suffix("ui-app"), None);
        assert_eq!(strip_app_suffix("client-app"), None);
        assert_eq!(strip_app_suffix("node-app"), None);
        assert_eq!(strip_app_suffix("ab-app"), None);
        assert_eq!(strip_app_suffix("app-app"), None);
    }

    #[test]
    fn dir_fingerprints_detect_inode_change_with_identical_mtime() {
        let base = std::env::temp_dir().join(format!(
            "ringo-app-resolver-fp-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let dir_a = base.join("store-gen-a");
        let dir_b = base.join("store-gen-b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let times = [
            libc::timespec {
                tv_sec: 1,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: 1,
                tv_nsec: 0,
            },
        ];
        for dir in [&dir_a, &dir_b] {
            let c_dir = std::ffi::CString::new(dir.to_string_lossy().as_bytes()).unwrap();
            let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_dir.as_ptr(), times.as_ptr(), 0) };
            assert_eq!(rc, 0);
        }

        let fp_a = read_dir_fingerprints(&[dir_a]);
        let fp_b = read_dir_fingerprints(&[dir_b]);
        assert_eq!(fp_a[0].unwrap().mtime, fp_b[0].unwrap().mtime);
        assert_ne!(fp_a, fp_b);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_double_desktop_suffix_id_and_window() {
        let idx = DesktopIndex::from_records(
            vec![rec(
                "ai.opencode.desktop.desktop",
                None,
                Some("opencode-desktop"),
                None,
            )],
            vec!["Ringo".into()],
        );
        assert_eq!(
            idx.canonical_desktop_id("ai.opencode.desktop.desktop"),
            Some("ai.opencode.desktop.desktop".to_string())
        );
        assert_eq!(
            idx.canonical_desktop_id("ai.opencode.desktop"),
            Some("ai.opencode.desktop.desktop".to_string())
        );
        assert_eq!(
            idx.resolve_identity(&id("ai.opencode.desktop"), &[])
                .map(|r| r.desktop_id.as_str()),
            Some("ai.opencode.desktop.desktop")
        );
    }
}
