//! Serialized appearance and accent coordinator for `ringo-shell-ui`.
//!
//! Replaces the legacy GNOME Shell extension coordinator (`lib/appearance.js` +
//! `lib/appearance-state.js`):
//! - Coalesces rapid mode / accent / wallpaper changes into a single worker thread
//!   running `ringo-appearance-apply <light|dark>` (which holds an exclusive flock
//!   and owns `matugen-palette.json`, `accent.json`, `matugen-colors.css`,
//!   `multicolor-native-accent`, Qt, KDE, Kdenlive, and fcitx5 updates).
//! - Synchronizes `org.gnome.desktop.interface::{gtk-theme,icon-theme}` once the
//!   target theme/icon directory exists on disk.
//! - Reconciles stale on-disk state at session startup without spawning external
//!   processes during `--desktop-smoke-test`.

use ringo_ipc::{normalize_accent, AppearanceMode, RingoSettingsSnapshot};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Condvar, Mutex};

const APPLY_FALLBACK_BIN: &str = "/run/current-system/sw/bin/ringo-appearance-apply";
const INTERFACE_SCHEMA: &str = ringo_common::schemas::INTERFACE;

/// One serialized appearance apply request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyJob {
    pub mode: &'static str,
    pub key: String,
    pub pre_write_auto: Option<bool>,
    pub pre_write_scheme: Option<&'static str>,
    pub run_apply: bool,
}

/// Single-active + single-coalesced-pending queue matching `appearance-state.js::ApplyQueue`.
///
/// `finish()` unconditionally leaves the latest coalesced `pending` job ready to run so
/// rapid accent clicks always converge to the user's final selection.
#[derive(Debug, Default)]
pub struct ApplyQueue {
    active: bool,
    pending: Option<ApplyJob>,
    shutdown: bool,
}

impl ApplyQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues `job`, replacing any previously waiting pending job.
    /// Returns `true` if no job is currently active (caller should notify worker).
    pub fn enqueue(&mut self, mut job: ApplyJob) -> bool {
        if let Some(prev) = self.pending.take() {
            // Preserve an explicit appearance mode write if an overlapping dconf sync
            // arrives for the same mode before the worker pops it.
            if job.pre_write_auto.is_none()
                && job.pre_write_scheme.is_none()
                && prev.mode == job.mode
            {
                job.pre_write_auto = prev.pre_write_auto;
                job.pre_write_scheme = prev.pre_write_scheme;
            }
            job.run_apply |= prev.run_apply;
        }
        self.pending = Some(job);
        !self.active
    }

    /// Pops the next job if the worker is idle.
    pub fn pop_next(&mut self) -> Option<ApplyJob> {
        if self.active {
            return None;
        }
        let job = self.pending.take()?;
        self.active = true;
        Some(job)
    }

    /// Marks the active job finished. Returns `true` if a pending job is waiting.
    pub fn finish(&mut self) -> bool {
        self.active = false;
        self.pending.is_some()
    }

    pub fn request_shutdown(&mut self) {
        self.shutdown = true;
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown
    }
}

/// Resolves the desired `org.gnome.desktop.interface::gtk-theme` name.
pub fn resolve_gtk_theme_name(
    mode: AppearanceMode,
    native: &str,
    multicolor: bool,
    matugen_theme: Option<&str>,
    has_theme: impl Fn(&str) -> bool,
) -> Option<String> {
    if multicolor {
        let dyn_name = matugen_theme.map(str::trim).filter(|s| !s.is_empty())?;
        return has_theme(dyn_name).then(|| dyn_name.to_string());
    }
    let v = match mode {
        AppearanceMode::Dark => "Dark",
        AppearanceMode::Light => "Light",
    };
    let n = normalize_accent(native);
    let candidate = format!("Ringo-{v}-{n}");
    if has_theme(&candidate) {
        return Some(candidate);
    }
    let base = format!("Ringo-{v}");
    has_theme(&base).then_some(base)
}

/// Resolves the desired `org.gnome.desktop.interface::icon-theme` name,
/// optionally wrapping it with `Ringo-PixelArt-<base>-<rrggbb>` when
/// `app_icon_style` is `"pixel-art"`.
pub fn resolve_icon_theme_name_with_style(
    mode: AppearanceMode,
    native: &str,
    multicolor: bool,
    matugen_icon: Option<&str>,
    app_icon_style: &str,
    accent_hex: &str,
    has_icon: impl Fn(&str) -> bool,
) -> Option<String> {
    let base = if multicolor {
        let dyn_name = matugen_icon.map(str::trim).filter(|s| !s.is_empty())?;
        if !has_icon(dyn_name) {
            return None;
        }
        dyn_name.to_string()
    } else {
        let v = match mode {
            AppearanceMode::Dark => "Dark",
            AppearanceMode::Light => "Light",
        };
        let n = normalize_accent(native);
        let candidate = format!("Ringo-{v}-{n}");
        if has_icon(&candidate) {
            candidate
        } else {
            let fallback = format!("Ringo-Icons-{v}");
            if has_icon(&fallback) {
                fallback
            } else {
                return None;
            }
        }
    };

    if ringo_common::icon_style::normalize(app_icon_style)
        == ringo_common::icon_style::PIXEL_ART
    {
        let colored_wrapper =
            ringo_common::icon_style::pixel_art_wrapper_name_for_accent(&base, accent_hex);
        if has_icon(&colored_wrapper) {
            return Some(colored_wrapper);
        }
        let legacy_wrapper = ringo_common::icon_style::pixel_art_wrapper_name(&base);
        if has_icon(&legacy_wrapper) {
            return Some(legacy_wrapper);
        }
    }
    Some(base)
}

/// Resolves the desired `org.gnome.desktop.interface::icon-theme` name.
pub fn resolve_icon_theme_name(
    mode: AppearanceMode,
    native: &str,
    multicolor: bool,
    matugen_icon: Option<&str>,
    has_icon: impl Fn(&str) -> bool,
) -> Option<String> {
    resolve_icon_theme_name_with_style(
        mode,
        native,
        multicolor,
        matugen_icon,
        ringo_common::icon_style::DEFAULT,
        ringo_common::icon_style::DEFAULT_PIXEL_ART_ACCENT,
        has_icon,
    )
}

fn mode_str(mode: AppearanceMode) -> &'static str {
    match mode {
        AppearanceMode::Dark => "dark",
        AppearanceMode::Light => "light",
    }
}

fn is_matugen_css_active(css: &str) -> bool {
    css.contains("--accent-bg-color")
}

fn is_matugen_theme_name(name: &str) -> bool {
    name.starts_with("Ringo-Light-matugen-") || name.starts_with("Ringo-Dark-matugen-")
}

fn read_gtk4_settings_color_scheme(config_home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(config_home.join("gtk-4.0/settings.ini")).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("gtk-interface-color-scheme=") {
            return Some(val.trim().to_string());
        }
    }
    None
}

fn read_matugen_palette_json(state_home: &Path) -> Option<serde_json::Value> {
    let path = ringo_common::state::matugen_palette_path(state_home);
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn matugen_theme_names_from_json(
    pal: &serde_json::Value,
    mode: AppearanceMode,
) -> (Option<String>, Option<String>) {
    if pal.get("active").and_then(|v| v.as_bool()) != Some(true) {
        return (None, None);
    }
    let (gtk_key, icon_key) = match mode {
        AppearanceMode::Dark => ("dark_theme", "dark_icon_theme"),
        AppearanceMode::Light => ("light_theme", "light_icon_theme"),
    };
    let gtk = pal
        .get(gtk_key)
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let icon = pal
        .get(icon_key)
        .and_then(|v| v.as_str())
        .map(str::to_string);
    (gtk, icon)
}

/// Checks whether on-disk appearance/accent state disagrees with `snap` at startup.
pub fn needs_initial_apply_with(
    snap: &RingoSettingsSnapshot,
    config_home: &Path,
    state_home: &Path,
    has_gtk_theme: impl Fn(&str) -> bool,
) -> bool {
    let expected_mode = mode_str(snap.appearance);
    let want_pixel = ringo_common::icon_style::normalize(&snap.app_icon_style)
        == ringo_common::icon_style::PIXEL_ART;
    let is_pixel = snap
        .icon_theme
        .starts_with(ringo_common::icon_style::PIXEL_ART_WRAPPER_PREFIX);
    if want_pixel != is_pixel {
        return true;
    }
    if want_pixel {
        let expected_suffix = format!(
            "-{}",
            ringo_common::icon_style::accent_hex_slug(&snap.accent_hex)
        );
        if !snap.icon_theme.ends_with(&expected_suffix) {
            return true;
        }
    }
    let settings_ini = config_home.join("gtk-4.0/settings.ini");
    if settings_ini.is_file() {
        if read_gtk4_settings_color_scheme(config_home).as_deref() != Some(expected_mode) {
            return true;
        }
    }

    let matugen_css = std::fs::read_to_string(config_home.join("gtk-4.0/matugen-colors.css")).ok();
    let css_active = matugen_css.as_deref().is_some_and(is_matugen_css_active);
    let palette_path = ringo_common::state::matugen_palette_path(state_home);

    if snap.is_dynamic_accent_active() {
        if snap.multicolor_native.trim().is_empty() {
            return true;
        }
        if !css_active {
            return true;
        }
        let Some(pal) = read_matugen_palette_json(state_home) else {
            return true;
        };
        if pal.get("active").and_then(|v| v.as_bool()) != Some(true) {
            return true;
        }
        let (expected_gtk, _) = matugen_theme_names_from_json(&pal, snap.appearance);
        let Some(expected_gtk) = expected_gtk else {
            return true;
        };
        if snap.gtk_theme != expected_gtk {
            return true;
        }
        return false;
    }

    // Fixed accent mode.
    if palette_path.exists() {
        return true;
    }
    if css_active {
        return true;
    }
    let accent_path = ringo_common::state::accent_state_path(state_home);
    let Ok(accent_raw) = std::fs::read_to_string(&accent_path) else {
        return true;
    };
    let Ok(accent_val) = serde_json::from_str::<serde_json::Value>(&accent_raw) else {
        return true;
    };
    if matches!(
        accent_val.get("mode").and_then(|v| v.as_str()),
        Some("multicolor" | "manual")
    ) {
        return true;
    }
    let accent_native = accent_val
        .get("native")
        .and_then(|v| v.as_str())
        .map(normalize_accent);
    if accent_native != Some(normalize_accent(&snap.accent_native)) {
        return true;
    }
    if is_matugen_theme_name(&snap.gtk_theme) {
        return true;
    }
    let v = match snap.appearance {
        AppearanceMode::Dark => "Dark",
        AppearanceMode::Light => "Light",
    };
    let expected_fixed = format!("Ringo-{v}-{}", normalize_accent(&snap.accent_native));
    if has_gtk_theme(&expected_fixed) && snap.gtk_theme != expected_fixed {
        return true;
    }
    false
}

fn pixel_art_trash_icons_present_with(
    accent_hex: &str,
    has_icon_file: impl Fn(&[&str]) -> bool,
) -> bool {
    let theme = ringo_common::icon_style::pixel_art_theme_name_for_accent(accent_hex);
    has_icon_file(&[&theme, "places", "256", "user-trash.png"])
        && has_icon_file(&[&theme, "places", "256", "user-trash-full.png"])
}

/// Checks whether on-disk appearance/accent state disagrees with `snap` using XDG env paths.
pub fn needs_initial_apply(snap: &RingoSettingsSnapshot) -> bool {
    if ringo_common::icon_style::normalize(&snap.app_icon_style)
        == ringo_common::icon_style::PIXEL_ART
        && !pixel_art_trash_icons_present_with(&snap.accent_hex, |rel| find_data_file("icons", rel))
    {
        return true;
    }
    let Some(config_home) = xdg_config_home() else {
        return false;
    };
    let Some(state_home) = xdg_state_home() else {
        return false;
    };
    needs_initial_apply_with(snap, &config_home, &state_home, |name| {
        find_data_file("themes", &[name, "gtk-3.0", "gtk.css"])
    })
}

fn xdg_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

fn xdg_data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

fn xdg_state_home() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
}

/// Checks `~/.<sub>`, `$XDG_DATA_HOME/<sub>`, and `$XDG_DATA_DIRS/<sub>` for `relative`.
pub fn find_data_file(sub: &str, relative: &[&str]) -> bool {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(home).join(format!(".{sub}")));
    }
    if let Some(data_home) = xdg_data_home() {
        dirs.push(data_home.join(sub));
    }
    if let Some(data_dirs) = std::env::var_os("XDG_DATA_DIRS") {
        for dir in std::env::split_paths(&data_dirs) {
            if !dir.as_os_str().is_empty() {
                dirs.push(dir.join(sub));
            }
        }
    }
    for base in dirs {
        let mut p = base;
        for seg in relative {
            p.push(seg);
        }
        if p.exists() {
            return true;
        }
    }
    false
}

fn gsettings_set_if_diff(key: &str, current: &str, desired: &str) {
    if current == desired {
        return;
    }
    match Command::new("gsettings")
        .args(["set", INTERFACE_SCHEMA, key, desired])
        .output()
    {
        Ok(out) if out.status.success() => {
            tracing::debug!("synced {INTERFACE_SCHEMA} {key} = {desired}");
        }
        Ok(out) => {
            tracing::warn!(
                "failed to set {INTERFACE_SCHEMA} {key}={desired}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Err(err) => {
            tracing::warn!("failed to spawn gsettings for {key}={desired}: {err}");
        }
    }
}

/// Synchronizes `org.gnome.desktop.interface::{gtk-theme,icon-theme}` to match `snap`.
pub fn sync_gtk_and_icon_themes(snap: &RingoSettingsSnapshot, state_home: &Path) {
    let mc = snap.is_dynamic_accent_active();
    let (mat_gtk, mat_icon) = if mc {
        read_matugen_palette_json(state_home)
            .map(|pal| matugen_theme_names_from_json(&pal, snap.appearance))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    if let Some(desired_gtk) = resolve_gtk_theme_name(
        snap.appearance,
        &snap.accent_native,
        mc,
        mat_gtk.as_deref(),
        |name| find_data_file("themes", &[name, "gtk-3.0", "gtk.css"]),
    ) {
        gsettings_set_if_diff("gtk-theme", &snap.gtk_theme, &desired_gtk);
    }

    if let Some(desired_icon) = resolve_icon_theme_name_with_style(
        snap.appearance,
        &snap.accent_native,
        mc,
        mat_icon.as_deref(),
        &snap.app_icon_style,
        &snap.accent_hex,
        |name| find_data_file("icons", &[name, "index.theme"]),
    ) {
        gsettings_set_if_diff("icon-theme", &snap.icon_theme, &desired_icon);
    }
}

fn run_appearance_apply(mode: &str) {
    let invoke = |bin: &str| Command::new(bin).arg(mode).output();
    let res = match invoke("ringo-appearance-apply") {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => invoke(APPLY_FALLBACK_BIN),
        other => other,
    };
    match res {
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !out.status.success() {
                tracing::warn!("ringo-appearance-apply {mode} failed ({}): {stderr}", out.status);
            } else if !stderr.is_empty() {
                tracing::warn!("ringo-appearance-apply {mode}: {stderr}");
            } else if !stdout.is_empty() {
                tracing::info!("{stdout}");
            }
        }
        Err(err) => {
            tracing::warn!("failed to run ringo-appearance-apply {mode}: {err}");
        }
    }
}

fn execute_job(job: &ApplyJob, done_tx: &mpsc::Sender<()>) {
    if let Some(auto) = job.pre_write_auto {
        let auto_str = if auto { "true" } else { "false" };
        let _ = Command::new("dconf")
            .args([
                "write",
                "/org/ringo/shell/extensions/desktop/appearance-auto",
                auto_str,
            ])
            .status();
    }
    if let Some(scheme) = job.pre_write_scheme {
        let _ = Command::new("gsettings")
            .args(["set", INTERFACE_SCHEMA, "color-scheme", scheme])
            .status();
    }
    if job.run_apply {
        run_appearance_apply(job.mode);
    }
    if let Some(state_home) = xdg_state_home() {
        let fresh = ringo_ipc::read_ringo_settings();
        sync_gtk_and_icon_themes(&fresh, &state_home);
    }
    let _ = done_tx.send(());
}

/// Coordinates serialized `ringo-appearance-apply` runs and GTK/icon theme sync.
pub struct AppearanceCoordinator {
    last_applied_key: RefCell<String>,
    queue: Arc<(Mutex<ApplyQueue>, Condvar)>,
    done_rx: mpsc::Receiver<()>,
}

impl AppearanceCoordinator {
    pub fn new(initial_settings: &RingoSettingsSnapshot) -> Self {
        let queue = Arc::new((Mutex::new(ApplyQueue::new()), Condvar::new()));
        let (done_tx, done_rx) = mpsc::channel();
        let worker_queue = Arc::clone(&queue);
        let _ = std::thread::Builder::new()
            .name("ringo-appearance-worker".to_string())
            .spawn(move || loop {
                let job = {
                    let mut guard = worker_queue.0.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(j) = guard.pop_next() {
                            break Some(j);
                        }
                        if guard.is_shutdown() {
                            break None;
                        }
                        guard = worker_queue.1.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                };
                let Some(job) = job else {
                    break;
                };
                execute_job(&job, &done_tx);
                let mut guard = worker_queue.0.lock().unwrap_or_else(|e| e.into_inner());
                guard.finish();
            });

        Self {
            last_applied_key: RefCell::new(initial_settings.appearance_key()),
            queue,
            done_rx,
        }
    }

    pub fn done_rx(&self) -> &mpsc::Receiver<()> {
        &self.done_rx
    }

    fn enqueue(&self, job: ApplyJob) {
        let should_notify = {
            let mut guard = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.enqueue(job)
        };
        if should_notify {
            self.queue.1.notify_one();
        }
    }

    /// Reconciles stale on-disk appearance/accent files at startup if needed.
    pub fn reconcile_on_startup(&self, snap: &RingoSettingsSnapshot) {
        if needs_initial_apply(snap) {
            tracing::info!("appearance state mismatch at startup; running ringo-appearance-apply");
            self.sync(snap, true);
        }
    }

    /// Triggers `ringo-appearance-apply` + GTK/icon theme sync whenever the canonical
    /// appearance/accent/wallpaper key changes (or `force` is true).
    pub fn sync(&self, snap: &RingoSettingsSnapshot, force: bool) {
        let key = snap.appearance_key();
        {
            let mut last = self.last_applied_key.borrow_mut();
            if !force && *last == key {
                return;
            }
            *last = key.clone();
        }
        self.enqueue(ApplyJob {
            mode: mode_str(snap.appearance),
            key,
            pre_write_auto: None,
            pre_write_scheme: None,
            run_apply: true,
        });
    }

    /// Handles explicit Light/Dark/Auto mode selection from Control Center or scheduler.
    pub fn set_appearance_mode(
        &self,
        effective: AppearanceMode,
        auto: bool,
        snap: &RingoSettingsSnapshot,
    ) {
        let new_key = snap.appearance_key();
        let changed = {
            let mut last = self.last_applied_key.borrow_mut();
            let changed = *last != new_key;
            *last = new_key.clone();
            changed
        };
        let scheme = match effective {
            AppearanceMode::Dark => "prefer-dark",
            AppearanceMode::Light => "prefer-light",
        };
        self.enqueue(ApplyJob {
            mode: mode_str(effective),
            key: new_key,
            pre_write_auto: Some(auto),
            pre_write_scheme: Some(scheme),
            run_apply: changed,
        });
    }
}

impl Drop for AppearanceCoordinator {
    fn drop(&mut self) {
        let mut guard = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.request_shutdown();
        self.queue.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn apply_queue_coalesces_and_advances_pending_unconditionally() {
        let mut q = ApplyQueue::new();
        let j1 = ApplyJob {
            mode: "dark",
            key: "dark:blue".into(),
            pre_write_auto: None,
            pre_write_scheme: None,
            run_apply: true,
        };
        let j2 = ApplyJob {
            mode: "dark",
            key: "dark:red".into(),
            pre_write_auto: None,
            pre_write_scheme: None,
            run_apply: true,
        };
        let j3 = ApplyJob {
            mode: "dark",
            key: "dark:purple".into(),
            pre_write_auto: None,
            pre_write_scheme: None,
            run_apply: true,
        };

        assert!(q.enqueue(j1.clone()));
        assert_eq!(q.pop_next().as_ref(), Some(&j1));
        assert!(!q.enqueue(j2));
        assert!(!q.enqueue(j3.clone()));
        assert!(q.pop_next().is_none());
        assert!(q.finish());
        assert_eq!(q.pop_next().as_ref(), Some(&j3));
        assert!(!q.finish());
        assert!(q.pop_next().is_none());
    }

    #[test]
    fn apply_queue_preserves_explicit_mode_write_when_same_mode_sync_coalesces() {
        let mut q = ApplyQueue::new();
        let explicit = ApplyJob {
            mode: "light",
            key: "light:blue".into(),
            pre_write_auto: Some(false),
            pre_write_scheme: Some("prefer-light"),
            run_apply: false,
        };
        let sync = ApplyJob {
            mode: "light",
            key: "light:purple".into(),
            pre_write_auto: None,
            pre_write_scheme: None,
            run_apply: true,
        };
        assert!(q.enqueue(explicit));
        assert!(q.enqueue(sync));
        let popped = q.pop_next().unwrap();
        assert_eq!(popped.pre_write_auto, Some(false));
        assert_eq!(popped.pre_write_scheme, Some("prefer-light"));
        assert!(popped.run_apply);
        assert_eq!(popped.key, "light:purple");
    }

    #[test]
    fn theme_resolvers_handle_fixed_and_multicolor() {
        assert_eq!(
            resolve_gtk_theme_name(AppearanceMode::Light, "purple", false, None, |n| {
                n == "Ringo-Light-purple"
            }),
            Some("Ringo-Light-purple".into())
        );
        assert_eq!(
            resolve_gtk_theme_name(AppearanceMode::Dark, "slate", false, None, |n| {
                n == "Ringo-Dark"
            }),
            Some("Ringo-Dark".into())
        );
        assert_eq!(
            resolve_gtk_theme_name(
                AppearanceMode::Dark,
                "red",
                true,
                Some("Ringo-Dark-matugen-12345678"),
                |n| n == "Ringo-Dark-matugen-12345678"
            ),
            Some("Ringo-Dark-matugen-12345678".into())
        );
        assert_eq!(
            resolve_gtk_theme_name(
                AppearanceMode::Dark,
                "red",
                true,
                Some("Ringo-Dark-matugen-missing"),
                |_| false
            ),
            None
        );

        assert_eq!(
            resolve_icon_theme_name(AppearanceMode::Light, "teal", false, None, |n| {
                n == "Ringo-Icons-Light"
            }),
            Some("Ringo-Icons-Light".into())
        );
        assert_eq!(
            resolve_icon_theme_name(
                AppearanceMode::Light,
                "red",
                true,
                Some("Ringo-Light-matugen-12345678"),
                |n| n == "Ringo-Light-matugen-12345678"
            ),
            Some("Ringo-Light-matugen-12345678".into())
        );
        assert_eq!(
            resolve_icon_theme_name_with_style(
                AppearanceMode::Dark,
                "blue",
                false,
                None,
                "pixel-art",
                "#3584e4",
                |n| n == "Ringo-Dark-blue" || n == "Ringo-PixelArt-Ringo-Dark-blue-3584e4"
            ),
            Some("Ringo-PixelArt-Ringo-Dark-blue-3584e4".into())
        );
        assert_eq!(
            resolve_icon_theme_name_with_style(
                AppearanceMode::Dark,
                "red",
                false,
                None,
                "pixel-art",
                "#e62d42",
                |n| n == "Ringo-Dark-red" || n == "Ringo-PixelArt-Ringo-Dark-red-e62d42"
            ),
            Some("Ringo-PixelArt-Ringo-Dark-red-e62d42".into())
        );
        assert_eq!(
            resolve_icon_theme_name_with_style(
                AppearanceMode::Dark,
                "blue",
                false,
                None,
                "pixel-art",
                "#3584e4",
                |n| n == "Ringo-Dark-blue"
            ),
            Some("Ringo-Dark-blue".into())
        );
    }

    #[test]
    fn needs_initial_apply_detects_mismatches_and_accepts_consistent_state() {
        let root = unique_temp_dir("ringo-appearance-check");
        let cfg = root.join("config");
        let st = root.join("state");
        let st_app = st.join("ringo-appearance-apply");
        fs::create_dir_all(cfg.join("gtk-4.0")).unwrap();
        fs::create_dir_all(&st_app).unwrap();

        // 1. Consistent fixed dark purple state.
        fs::write(
            cfg.join("gtk-4.0/settings.ini"),
            "[Settings]\ngtk-interface-color-scheme=dark\n",
        )
        .unwrap();
        fs::write(
            cfg.join("gtk-4.0/matugen-colors.css"),
            "/* Matugen dynamic palette inactive */\n",
        )
        .unwrap();
        fs::write(
            st_app.join("accent.json"),
            r##"{"version":1,"native":"purple","color":"#9141ac"}"##,
        )
        .unwrap();
        let fixed = RingoSettingsSnapshot {
            appearance: AppearanceMode::Dark,
            accent_choice: "purple".into(),
            accent_native: "purple".into(),
            gtk_theme: "Ringo-Dark-purple".into(),
            app_icon_style: "default".into(),
            ..Default::default()
        };
        assert!(!needs_initial_apply_with(&fixed, &cfg, &st, |_| true));

        // 1b. Mismatch between app_icon_style / accent_hex and icon_theme triggers apply.
        let mut px_mismatch = fixed.clone();
        px_mismatch.app_icon_style = "pixel-art".into();
        px_mismatch.icon_theme = "Ringo-Dark-purple".into();
        px_mismatch.accent_hex = "#9141ac".into();
        assert!(needs_initial_apply_with(&px_mismatch, &cfg, &st, |_| true));

        let mut px_stale_color = px_mismatch.clone();
        px_stale_color.icon_theme = "Ringo-PixelArt-Ringo-Dark-purple-3584e4".into();
        assert!(needs_initial_apply_with(&px_stale_color, &cfg, &st, |_| true));

        let mut px_match = px_mismatch;
        px_match.icon_theme = "Ringo-PixelArt-Ringo-Dark-purple-9141ac".into();
        assert!(!needs_initial_apply_with(&px_match, &cfg, &st, |_| true));

        // 2. Stale matugen-colors.css triggers apply in fixed mode.
        fs::write(
            cfg.join("gtk-4.0/matugen-colors.css"),
            ":root { --accent-bg-color: #904a47; }\n",
        )
        .unwrap();
        assert!(needs_initial_apply_with(&fixed, &cfg, &st, |_| true));

        // 3. Consistent multicolor light state passes.
        fs::write(
            cfg.join("gtk-4.0/settings.ini"),
            "[Settings]\ngtk-interface-color-scheme=light\n",
        )
        .unwrap();
        fs::write(
            st_app.join("matugen-palette.json"),
            r#"{"active":true,"light_theme":"Ringo-Light-matugen-abcdef01","dark_theme":"Ringo-Dark-matugen-abcdef01"}"#,
        )
        .unwrap();
        let mc = RingoSettingsSnapshot {
            appearance: AppearanceMode::Light,
            accent_choice: "multicolor".into(),
            accent_native: "red".into(),
            multicolor_native: "red".into(),
            gtk_theme: "Ringo-Light-matugen-abcdef01".into(),
            app_icon_style: "default".into(),
            ..Default::default()
        };
        assert!(!needs_initial_apply_with(&mc, &cfg, &st, |_| true));

        // 4. Empty multicolor_native or wrong gtk_theme triggers apply.
        let mut mc_stale = mc.clone();
        mc_stale.gtk_theme = "Ringo-Dark-matugen-abcdef01".into();
        assert!(needs_initial_apply_with(&mc_stale, &cfg, &st, |_| true));

        let mut mc_empty = mc.clone();
        mc_empty.multicolor_native.clear();
        assert!(needs_initial_apply_with(&mc_empty, &cfg, &st, |_| true));

        // 4b. Consistent manual light state passes; stale manual mode in fixed fails.
        let mut manual = mc;
        manual.accent_choice = "manual".into();
        assert!(!needs_initial_apply_with(&manual, &cfg, &st, |_| true));

        // 5. Leftover matugen-palette.json triggers apply when switched to fixed.
        fs::write(
            cfg.join("gtk-4.0/settings.ini"),
            "[Settings]\ngtk-interface-color-scheme=dark\n",
        )
        .unwrap();
        fs::write(
            cfg.join("gtk-4.0/matugen-colors.css"),
            "/* Matugen dynamic palette inactive */\n",
        )
        .unwrap();
        assert!(needs_initial_apply_with(&fixed, &cfg, &st, |_| true));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pixel_art_trash_icons_present_check_detects_missing_empty_or_full_icon() {
        let root = unique_temp_dir("ringo-pixel-trash-check");
        let places = root.join("icons/Ringo-Icons-PixelArt-3584e4/places/256");
        fs::create_dir_all(&places).unwrap();
        let has_rel = |rel: &[&str]| {
            let mut p = root.join("icons");
            for seg in rel {
                p.push(seg);
            }
            p.is_file()
        };

        assert!(!pixel_art_trash_icons_present_with("#3584e4", has_rel));

        fs::write(places.join("user-trash.png"), b"png").unwrap();
        assert!(!pixel_art_trash_icons_present_with("#3584e4", has_rel));

        fs::write(places.join("user-trash-full.png"), b"png").unwrap();
        assert!(pixel_art_trash_icons_present_with("#3584e4", has_rel));
        assert!(!pixel_art_trash_icons_present_with("#e62d42", has_rel));

        let _ = fs::remove_dir_all(&root);
    }
}
