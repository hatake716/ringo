#!/usr/bin/env python3
"""OpenCode Desktop に Ringo 外観テーマのライブ監視と初回自動適用を組み込む前方互換パッチ。"""

from __future__ import annotations

import sys
from pathlib import Path

CUSTOM_THEMES_REL = Path("apps/desktop/src/shell/appearance/custom_themes.rs")
MOD_RS_REL = Path("apps/desktop/src/shell/appearance/mod.rs")

CUSTOM_THEMES_MARKER = "fn ensure_theme_watcher()"
MOD_RS_MARKER = "fn adopt_ringo_theme_if_needed("


def replace_once(text: str, old: str, new: str, label: str) -> str:
    count = text.count(old)
    if count != 1:
        raise ValueError(f"{label}: expected 1 occurrence of anchor, found {count}")
    return text.replace(old, new, 1)


def patch_custom_themes(path: Path) -> bool:
    if not path.is_file():
        raise FileNotFoundError(f"missing target file: {path}")
    src = path.read_text(encoding="utf-8")
    if CUSTOM_THEMES_MARKER in src:
        return False

    # 1. Expose pub(crate) fn has_ringo_theme() at module top level (native + wasm32).
    top_anchor = """/// Schedules an asynchronous rescan of user and active-project custom theme directories (e.g. when
/// navigating to Settings › Appearance or opening the Theme Picker popover)."""
    top_replacement = """/// Returns whether the Ringo dynamic custom theme file (`themes/ringo.json`) exists on disk.
pub(crate) fn has_ringo_theme() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::has_ringo_theme()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Schedules an asynchronous rescan of user and active-project custom theme directories (e.g. when
/// navigating to Settings › Appearance or opening the Theme Picker popover)."""
    src = replace_once(src, top_anchor, top_replacement, "custom_themes.rs:top_anchor")

    # 2. Extend ObservedDir and add process-wide watcher statics + helpers inside mod native.
    observed_anchor = """    #[derive(Default, PartialEq, Eq)]
    pub(crate) enum ObservedDir {
        #[default]
        Unseen,
        Dir(Option<PathBuf>),
    }"""
    observed_replacement = """    #[derive(Default, PartialEq, Eq)]
    pub(crate) enum ObservedDir {
        #[default]
        Unseen,
        Dir(Option<PathBuf>),
        Watched(Option<PathBuf>),
    }

    static THEME_WATCH_DIRTY: AtomicBool = AtomicBool::new(false);
    static THEME_WATCH_STARTED: AtomicBool = AtomicBool::new(false);
    static THEME_WATCH_WAKERS: Mutex<Vec<rune::Waker>> = Mutex::new(Vec::new());"""
    src = replace_once(src, observed_anchor, observed_replacement, "custom_themes.rs:observed_dir")

    # 3. Add has_ringo_theme(), theme_dir_fingerprint(), ensure_theme_watcher(), register_watch_waker()
    #    right after user_themes_dir().
    user_dir_anchor = """    fn user_themes_dir() -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(custom).join("themes"));
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| rune::dirs::home_from(|k| std::env::var_os(k)).map(|home| home.join(".config")))?;
        Some(base.join("opencode").join("themes"))
    }"""
    user_dir_replacement = user_dir_anchor + """

    pub(super) fn has_ringo_theme() -> bool {
        user_themes_dir().is_some_and(|dir| dir.join("ringo.json").is_file())
    }

    fn theme_dir_fingerprint(dir: &Path) -> Vec<(String, u64, Option<std::time::SystemTime>)> {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut entries: Vec<(String, u64, Option<std::time::SystemTime>)> = read_dir
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let path = entry.path();
                let ext_ok = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"));
                if !ext_ok {
                    return None;
                }
                let meta = std::fs::metadata(&path).ok()?;
                if !meta.is_file() {
                    return None;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                Some((name, meta.len(), meta.modified().ok()))
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    }

    fn ensure_theme_watcher() {
        if THEME_WATCH_STARTED.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(dir) = user_themes_dir() else {
            THEME_WATCH_STARTED.store(false, Ordering::Release);
            return;
        };
        let initial = theme_dir_fingerprint(&dir);
        let spawned = std::thread::Builder::new()
            .name("ringo-theme-watch".into())
            .spawn(move || {
                let mut last = initial;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let next = theme_dir_fingerprint(&dir);
                    if next != last {
                        last = next;
                        THEME_WATCH_DIRTY.store(true, Ordering::Release);
                        let wakers = THEME_WATCH_WAKERS
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone();
                        for waker in wakers {
                            waker();
                        }
                    }
                }
            });
        if spawned.is_err() {
            THEME_WATCH_STARTED.store(false, Ordering::Release);
        }
    }

    fn register_watch_waker(waker: Option<rune::Waker>) {
        if rune::is_headless() {
            return;
        }
        if let Some(w) = waker {
            let mut guard = THEME_WATCH_WAKERS.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.len() >= 64 {
                guard.remove(0);
            }
            guard.push(w);
        }
        ensure_theme_watcher();
    }"""
    src = replace_once(src, user_dir_anchor, user_dir_replacement, "custom_themes.rs:user_themes_dir")

    # 4. Wake all windows when live host dispatch sees custom theme changes.
    dispatch_tail_anchor = """        if let EffectTarget::Host(host, tx) = target
            && changed
        {
            opencode_ui::themes::set_active(host.effective_theme_id());
            if let Some(tx) = tx {
                tx.instant();
            }
        }"""
    dispatch_tail_replacement = """        if let EffectTarget::Host(host, tx) = target
            && changed
        {
            opencode_ui::themes::set_active(host.effective_theme_id());
            if let Some(tx) = tx {
                tx.instant();
                host.wake_all_windows();
            }
        }"""
    src = replace_once(src, dispatch_tail_anchor, dispatch_tail_replacement, "custom_themes.rs:dispatch_tail")

    # 5. Preserve ObservedDir::Watched across record_observed_dir and wire watcher into poll().
    record_anchor = """    fn record_observed_dir(host: &mut dyn AppearanceHost) -> Option<PathBuf> {
        let project_dir = active_project_dir(host);
        host.set_observed_theme_dir_untracked(ObservedDir::Dir(project_dir.clone()));
        project_dir
    }"""
    record_replacement = """    fn record_observed_dir(host: &mut dyn AppearanceHost) -> Option<PathBuf> {
        let project_dir = active_project_dir(host);
        let next = if matches!(host.observed_theme_dir_untracked(), Some(ObservedDir::Watched(_))) {
            ObservedDir::Watched(project_dir.clone())
        } else {
            ObservedDir::Dir(project_dir.clone())
        };
        host.set_observed_theme_dir_untracked(next);
        project_dir
    }"""
    src = replace_once(src, record_anchor, record_replacement, "custom_themes.rs:record_observed_dir")

    poll_tail_anchor = """        let dir = host.active_local_project_dir();
        if matches!(
            host.observed_theme_dir_untracked(),
            Some(ObservedDir::Dir(cur)) if cur.as_deref() == dir.map(Path::new)
        ) {
            return changed;
        }
        let project_dir = dir.map(PathBuf::from);
        host.set_observed_theme_dir_untracked(ObservedDir::Dir(project_dir.clone()));
        changed |= dispatch(Event::ProjectObserved { project_dir }, EffectTarget::Host(host, Some(tx)));
        changed"""
    poll_tail_replacement = """        let dir = host.active_local_project_dir();
        let (same_dir, already_watched) = match host.observed_theme_dir_untracked() {
            Some(ObservedDir::Watched(cur)) => (cur.as_deref() == dir.map(Path::new), true),
            Some(ObservedDir::Dir(cur)) => (cur.as_deref() == dir.map(Path::new), false),
            Some(ObservedDir::Unseen) | None => (false, false),
        };
        if !already_watched {
            register_watch_waker(host.waker_untracked());
        }
        let dirty = THEME_WATCH_DIRTY.swap(false, Ordering::AcqRel);
        if same_dir && !dirty {
            if !already_watched {
                host.set_observed_theme_dir_untracked(ObservedDir::Watched(dir.map(PathBuf::from)));
            }
            return changed;
        }
        let project_dir = dir.map(PathBuf::from);
        host.set_observed_theme_dir_untracked(ObservedDir::Watched(project_dir.clone()));
        let event = if !same_dir {
            Event::ProjectObserved { project_dir }
        } else {
            Event::RescanRequested { project_dir }
        };
        changed |= dispatch(event, EffectTarget::Host(host, Some(tx)));
        changed"""
    src = replace_once(src, poll_tail_anchor, poll_tail_replacement, "custom_themes.rs:poll_tail")

    path.write_text(src, encoding="utf-8")
    return True


def patch_appearance_mod(path: Path) -> bool:
    if not path.is_file():
        raise FileNotFoundError(f"missing target file: {path}")
    src = path.read_text(encoding="utf-8")
    if MOD_RS_MARKER in src:
        return False

    anchor = """pub(super) fn apply_appearance_host(host: &mut dyn AppearanceHost) {
    language::apply_host(host);
    // Bundled themes cannot be overridden by custom themes; defer discovery to post-Frame-1
    // `custom_themes::poll` (and picker rescans when opened).
    if may_need_custom_themes(&host.settings().theme) {
        custom_themes::ensure_initial_loaded(host);
    }"""
    replacement = """#[cfg(not(target_arch = "wasm32"))]
fn ringo_theme_adoption_marker() -> Option<std::path::PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            rune::dirs::home_from(|k| std::env::var_os(k))
                .map(|home| home.join(".local").join("state"))
        })?;
    Some(state.join("ringo").join("opencode-desktop-theme-sync-v1"))
}

#[cfg(not(target_arch = "wasm32"))]
fn adopt_ringo_theme_if_needed(host: &mut dyn AppearanceHost) {
    let env = adapter::launch_env();
    if rune::is_headless()
        || cli_arg("--color-theme").is_some()
        || cli_arg("--fixture").is_some()
        || (env.demo_requested)()
        || !custom_themes::has_ringo_theme()
    {
        return;
    }
    let Some(marker) = ringo_theme_adoption_marker() else {
        return;
    };
    if marker.exists() {
        return;
    }
    if let Some(parent) = marker.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if std::fs::write(&marker, b"1\\n").is_err() {
        return;
    }
    if host.settings().theme != "ringo" || host.settings().scheme != Scheme::System {
        host::change_settings(host, |s| {
            s.theme = "ringo".to_owned();
            s.scheme = Scheme::System;
        });
    }
}

pub(super) fn apply_appearance_host(host: &mut dyn AppearanceHost) {
    language::apply_host(host);
    #[cfg(not(target_arch = "wasm32"))]
    adopt_ringo_theme_if_needed(host);
    // Bundled themes cannot be overridden by custom themes; defer discovery to post-Frame-1
    // `custom_themes::poll` (and picker rescans when opened).
    if may_need_custom_themes(&host.settings().theme) {
        custom_themes::ensure_initial_loaded(host);
    }"""
    src = replace_once(src, anchor, replacement, "mod.rs:apply_appearance_host")

    path.write_text(src, encoding="utf-8")
    return True


def main() -> int:
    if len(sys.argv) not in (1, 2):
        print(f"usage: {sys.argv[0]} [DESKTOP_ROOT]", file=sys.stderr)
        return 2
    root = Path(sys.argv[1]) if len(sys.argv) == 2 else Path(".")
    c1 = patch_custom_themes(root / CUSTOM_THEMES_REL)
    c2 = patch_appearance_mod(root / MOD_RS_REL)
    print(f"opencode-desktop ringo theme patch: custom_themes={c1}, appearance_mod={c2}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
