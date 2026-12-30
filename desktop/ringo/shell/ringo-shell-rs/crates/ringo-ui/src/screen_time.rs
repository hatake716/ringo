//! Real-time focus-based per-application screen time tracker for `ringo-ui`.
//!
//! Tracks the currently focused user window from compositor `Snapshot` events
//! at sub-second resolution, pauses during screen lock / suspend, prevents SSD
//! wear by writing 1-second live snapshots to `$XDG_RUNTIME_DIR` (RAM tmpfs)
//! and flushing persistent history to `$XDG_STATE_HOME` every 30 seconds, on
//! lock/midnight rollover, and on compositor shutdown.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, Timelike};
use ringo_common::notifications::normalize_app_id;
use ringo_common::screen_time::{
    date_key_from_ymd, default_persistent_path, default_reset_request_path,
    default_runtime_live_path, take_reset_request, ActiveSessionInfo, ResetScope,
    ScreenTimeStore,
};
use ringo_ipc::WindowSnapshot;

use crate::app_resolver;

const MAX_TICK_DELTA_MS: u64 = 10_000;
const PERSISTENT_FLUSH_INTERVAL: Duration = Duration::from_secs(30);
const SWITCH_FLUSH_MIN_INTERVAL: Duration = Duration::from_secs(5);

static REVISION: AtomicU64 = AtomicU64::new(1);
static TRACKER: OnceLock<Mutex<TrackerState>> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FocusApp {
    pub app_id: String,
    pub display_name: String,
    pub icon: Option<String>,
}

struct TrackerState {
    store: ScreenTimeStore,
    current_focus: Option<FocusApp>,
    session_accum_ms: u64,
    subsec_ms: u64,
    last_tick: Instant,
    last_date_key: String,
    locked: bool,
    dirty_persistent: bool,
    last_persistent_flush: Instant,
    last_handled_reset_ms: i64,
    test_mode: bool,
}

impl TrackerState {
    fn new_with_store(store: ScreenTimeStore, now_dt: DateTime<Local>, now_inst: Instant) -> Self {
        let today = date_key_from_dt(now_dt);
        Self {
            store,
            current_focus: None,
            session_accum_ms: 0,
            subsec_ms: 0,
            last_tick: now_inst,
            last_date_key: today,
            locked: false,
            dirty_persistent: false,
            last_persistent_flush: now_inst,
            last_handled_reset_ms: 0,
            test_mode: false,
        }
    }

    fn consume_reset_if_pending(
        &mut self,
        reset_path: Option<&Path>,
        live_path: Option<&Path>,
        persist_path: Option<&Path>,
        now_dt: DateTime<Local>,
    ) -> bool {
        let Some(rp) = reset_path else {
            return false;
        };
        let Some(req) = take_reset_request(rp) else {
            return false;
        };
        if req.requested_at_ms <= self.last_handled_reset_ms {
            return false;
        }
        self.last_handled_reset_ms = req.requested_at_ms;
        let today = date_key_from_dt(now_dt);
        let now_unix = now_dt.timestamp();
        match req.scope {
            ResetScope::Today => {
                self.store.reset_today(&today, now_unix);
                self.session_accum_ms = 0;
                self.subsec_ms = 0;
            }
            ResetScope::All => {
                self.store.reset_all(now_unix);
                self.session_accum_ms = 0;
                self.subsec_ms = 0;
            }
        }
        self.dirty_persistent = false;
        self.last_persistent_flush = Instant::now();
        self.write_live(live_path);
        self.write_persistent(persist_path);
        true
    }

    fn flush_elapsed(
        &mut self,
        now_dt: DateTime<Local>,
        dt_ms: u64,
        persist_path: Option<&Path>,
    ) -> bool {
        let today = date_key_from_dt(now_dt);
        let now_unix = now_dt.timestamp();
        let mut changed = false;

        if today != self.last_date_key {
            if self.dirty_persistent {
                self.write_persistent(persist_path);
            }
            self.last_date_key = today.clone();
        }

        if !self.locked {
            if let Some(ref app) = self.current_focus {
                let clamped_ms = dt_ms.min(MAX_TICK_DELTA_MS);
                self.subsec_ms = self.subsec_ms.saturating_add(clamped_ms);
                self.session_accum_ms = self.session_accum_ms.saturating_add(clamped_ms);
                let whole_secs = self.subsec_ms / 1000;
                self.subsec_ms %= 1000;
                if whole_secs > 0 {
                    let hour = now_dt.hour() as usize;
                    self.store.record_seconds(
                        &today,
                        hour,
                        &app.app_id,
                        &app.display_name,
                        app.icon.as_deref(),
                        whole_secs,
                        false,
                        now_unix,
                    );
                    self.store.active = Some(ActiveSessionInfo {
                        app_id: app.app_id.clone(),
                        display_name: app.display_name.clone(),
                        icon: app.icon.clone(),
                        session_secs: self.session_accum_ms / 1000,
                        updated_at_unix: now_unix,
                    });
                    self.dirty_persistent = true;
                    changed = true;
                }
            }
        }
        changed
    }

    fn apply_focus_transition(
        &mut self,
        next_focus: Option<FocusApp>,
        locked: bool,
        now_dt: DateTime<Local>,
        now_inst: Instant,
        live_path: Option<&Path>,
        persist_path: Option<&Path>,
    ) -> bool {
        let dt_ms = now_inst
            .saturating_duration_since(self.last_tick)
            .as_millis()
            .min(MAX_TICK_DELTA_MS as u128) as u64;
        self.last_tick = now_inst;

        let mut changed = self.flush_elapsed(now_dt, dt_ms, persist_path);
        let effective_next = if locked { None } else { next_focus };
        let was_locked = self.locked;
        let old_id = self.current_focus.as_ref().map(|a| a.app_id.as_str());
        let new_id = effective_next.as_ref().map(|a| a.app_id.as_str());
        let app_changed = old_id != new_id;
        let name_or_icon_changed = self.current_focus != effective_next;

        let now_unix = now_dt.timestamp();
        let today = date_key_from_dt(now_dt);
        let hour = now_dt.hour() as usize;

        if app_changed {
            self.session_accum_ms = 0;
            self.subsec_ms = 0;
            if let Some(ref app) = effective_next {
                self.store.record_seconds(
                    &today,
                    hour,
                    &app.app_id,
                    &app.display_name,
                    app.icon.as_deref(),
                    0,
                    true,
                    now_unix,
                );
                self.store.active = Some(ActiveSessionInfo {
                    app_id: app.app_id.clone(),
                    display_name: app.display_name.clone(),
                    icon: app.icon.clone(),
                    session_secs: 0,
                    updated_at_unix: now_unix,
                });
                self.dirty_persistent = true;
            } else {
                self.store.active = None;
            }
            changed = true;
        } else if locked && self.store.active.is_some() {
            self.store.active = None;
            changed = true;
        } else if name_or_icon_changed {
            if let (Some(ref app), Some(ref mut act)) = (&effective_next, &mut self.store.active) {
                act.display_name = app.display_name.clone();
                act.icon = app.icon.clone();
                changed = true;
            }
        }

        self.locked = locked;
        self.current_focus = effective_next;

        if changed {
            self.write_live(live_path);
        }

        let became_locked = !was_locked && locked;
        let should_flush_persist = became_locked
            || (app_changed
                && self.dirty_persistent
                && now_inst.saturating_duration_since(self.last_persistent_flush)
                    >= SWITCH_FLUSH_MIN_INTERVAL);
        if should_flush_persist && self.dirty_persistent {
            self.write_persistent(persist_path);
            self.last_persistent_flush = now_inst;
        }

        changed
    }

    fn step_tick(
        &mut self,
        now_dt: DateTime<Local>,
        now_inst: Instant,
        live_path: Option<&Path>,
        persist_path: Option<&Path>,
    ) -> bool {
        let dt_ms = now_inst
            .saturating_duration_since(self.last_tick)
            .as_millis()
            .min(MAX_TICK_DELTA_MS as u128) as u64;
        self.last_tick = now_inst;

        let mut changed = self.flush_elapsed(now_dt, dt_ms, persist_path);
        if (self.locked || self.current_focus.is_none()) && self.store.active.is_some() {
            self.store.active = None;
            changed = true;
        }

        if changed {
            self.write_live(live_path);
            if self.dirty_persistent
                && now_inst.saturating_duration_since(self.last_persistent_flush)
                    >= PERSISTENT_FLUSH_INTERVAL
            {
                self.write_persistent(persist_path);
                self.last_persistent_flush = now_inst;
            }
        }
        changed
    }

    fn write_live(&self, live_path: Option<&Path>) {
        if let Some(p) = live_path {
            let store_clone = self.store.clone();
            let path = p.to_path_buf();
            let _ = std::thread::Builder::new()
                .name("ringo-screentime-io".to_string())
                .spawn(move || {
                    if let Err(err) = store_clone.save_atomic(&path) {
                        tracing::debug!("failed to write live screen time snapshot: {err}");
                    }
                });
        }
    }

    fn write_persistent(&mut self, persist_path: Option<&Path>) {
        if let Some(p) = persist_path {
            let store_clone = self.store.clone();
            let path = p.to_path_buf();
            let _ = std::thread::Builder::new()
                .name("ringo-screentime-io".to_string())
                .spawn(move || {
                    if let Err(err) = store_clone.save_atomic(&path) {
                        tracing::warn!("failed to write persistent screen time store: {err}");
                    }
                });
        }
        self.dirty_persistent = false;
    }
}

fn date_key_from_dt(dt: DateTime<Local>) -> String {
    date_key_from_ymd(dt.year(), dt.month(), dt.day())
}

fn tracker() -> &'static Mutex<TrackerState> {
    TRACKER.get_or_init(|| {
        let live_p = default_runtime_live_path();
        let persist_p = default_persistent_path();
        let mut store = ScreenTimeStore::load_freshest(live_p.as_deref(), persist_p.as_deref());
        store.active = None;
        let now_dt = Local::now();
        let mut st = TrackerState::new_with_store(store, now_dt, Instant::now());
        let reset_p = default_reset_request_path();
        let _ = st.consume_reset_if_pending(
            reset_p.as_deref(),
            live_p.as_deref(),
            persist_p.as_deref(),
            now_dt,
        );
        Mutex::new(st)
    })
}

fn bump_revision() {
    REVISION.fetch_add(1, Ordering::Relaxed);
}

/// Initializes the screen time tracker and loads stored usage history.
pub fn init() {
    let _ = tracker();
    bump_revision();
}

/// Returns the monotonically increasing UI revision counter.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// Returns a cloned snapshot of the current screen time store.
pub fn snapshot() -> ScreenTimeStore {
    let Ok(guard) = tracker().lock() else {
        return ScreenTimeStore::default();
    };
    guard.store.clone()
}

/// Installs an isolated in-memory store for `--desktop-smoke-test` (never touches user disk files).
pub fn set_test_snapshot_for_smoke(store: ScreenTimeStore) {
    if let Ok(mut guard) = tracker().lock() {
        guard.test_mode = true;
        guard.store = store;
        guard.current_focus = None;
        guard.dirty_persistent = false;
        bump_revision();
    }
}

fn resolve_focused_app(
    windows: &[WindowSnapshot],
    focused_window: Option<u64>,
    locked: bool,
    favorites: &[String],
) -> Option<FocusApp> {
    if locked {
        return None;
    }
    let fid = focused_window?;
    let w = windows.iter().find(|w| w.id == fid)?;
    if w.minimized || app_resolver::is_shell_ui_app_id(&w.app_id) {
        return None;
    }
    if let Some(rec) = app_resolver::resolve_window_record(w, favorites) {
        return Some(FocusApp {
            app_id: rec.desktop_id,
            display_name: rec.name,
            icon: rec.icon,
        });
    }
    let raw_id = [
        w.gtk_application_id.as_deref().unwrap_or(""),
        w.app_id.as_str(),
        w.wm_class.as_str(),
        w.wm_class_instance.as_str(),
    ]
    .into_iter()
    .map(str::trim)
    .find(|s| !s.is_empty())?;
    let app_id = normalize_app_id(raw_id);
    if app_id.is_empty() {
        return None;
    }
    let display_name = app_resolver::resolve_window_display_name(w);
    Some(FocusApp {
        app_id,
        display_name,
        icon: None,
    })
}

/// Updates tracked focus from a compositor `Snapshot` event.
pub fn on_compositor_snapshot(
    windows: &[WindowSnapshot],
    focused_window: Option<u64>,
    locked: bool,
    favorites: &[String],
) {
    let next_focus = resolve_focused_app(windows, focused_window, locked, favorites);
    let Ok(mut st) = tracker().lock() else {
        return;
    };
    if st.test_mode {
        return;
    }
    let now_dt = Local::now();
    let now_inst = Instant::now();
    let live_p = default_runtime_live_path();
    let persist_p = default_persistent_path();
    let reset_p = default_reset_request_path();

    let reset_applied = st.consume_reset_if_pending(
        reset_p.as_deref(),
        live_p.as_deref(),
        persist_p.as_deref(),
        now_dt,
    );
    let changed = st.apply_focus_transition(
        next_focus,
        locked,
        now_dt,
        now_inst,
        live_p.as_deref(),
        persist_p.as_deref(),
    );
    if reset_applied || changed {
        bump_revision();
    }
}

/// Advances real-time accumulation by the elapsed monotonic interval (called every 1s).
pub fn tick() {
    let Ok(mut st) = tracker().lock() else {
        return;
    };
    if st.test_mode {
        return;
    }
    let now_dt = Local::now();
    let now_inst = Instant::now();
    let live_p = default_runtime_live_path();
    let persist_p = default_persistent_path();
    let reset_p = default_reset_request_path();

    let reset_applied = st.consume_reset_if_pending(
        reset_p.as_deref(),
        live_p.as_deref(),
        persist_p.as_deref(),
        now_dt,
    );
    let changed = st.step_tick(now_dt, now_inst, live_p.as_deref(), persist_p.as_deref());
    if reset_applied || changed {
        bump_revision();
    }
}

/// Resets today's recorded screen time directly from `ringo-ui` (e.g. widget menu).
pub fn reset_today() {
    let Ok(mut st) = tracker().lock() else {
        return;
    };
    if st.test_mode {
        return;
    }
    let now_dt = Local::now();
    let today = date_key_from_dt(now_dt);
    let live_p = default_runtime_live_path();
    let persist_p = default_persistent_path();
    st.store.reset_today(&today, now_dt.timestamp());
    st.session_accum_ms = 0;
    st.subsec_ms = 0;
    st.last_tick = Instant::now();
    st.dirty_persistent = false;
    st.write_live(live_p.as_deref());
    st.write_persistent(persist_p.as_deref());
    bump_revision();
}

/// Resets all recorded screen time directly from `ringo-ui`.
#[allow(dead_code)]
pub fn reset_all() {
    let Ok(mut st) = tracker().lock() else {
        return;
    };
    if st.test_mode {
        return;
    }
    let now_dt = Local::now();
    let live_p = default_runtime_live_path();
    let persist_p = default_persistent_path();
    st.store.reset_all(now_dt.timestamp());
    st.session_accum_ms = 0;
    st.subsec_ms = 0;
    st.last_tick = Instant::now();
    st.dirty_persistent = false;
    st.write_live(live_p.as_deref());
    st.write_persistent(persist_p.as_deref());
    bump_revision();
}

/// Flushes pending elapsed time and saves persistent history on compositor shutdown.
pub fn flush_on_shutdown() {
    let Ok(mut st) = tracker().lock() else {
        return;
    };
    if st.test_mode {
        return;
    }
    let now_dt = Local::now();
    let now_inst = Instant::now();
    let live_p = default_runtime_live_path();
    let persist_p = default_persistent_path();
    let dt_ms = now_inst
        .saturating_duration_since(st.last_tick)
        .as_millis()
        .min(MAX_TICK_DELTA_MS as u128) as u64;
    st.last_tick = now_inst;
    let _ = st.flush_elapsed(now_dt, dt_ms, persist_p.as_deref());
    st.store.active = None;
    st.write_live(live_p.as_deref());
    st.write_persistent(persist_p.as_deref());
    bump_revision();
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use ringo_common::screen_time::write_reset_request;

    fn dt(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(y, m, d, hh, mm, ss)
            .single()
            .expect("valid local test datetime")
    }

    #[test]
    fn tracker_accumulates_subsecond_pauses_on_lock_and_rolls_over_midnight() {
        let t0 = Instant::now();
        let d0 = dt(2026, 12, 29, 23, 59, 58);
        let mut st = TrackerState::new_with_store(ScreenTimeStore::default(), d0, t0);

        let app_a = FocusApp {
            app_id: "org.mozilla.firefox.desktop".into(),
            display_name: "Firefox".into(),
            icon: Some("firefox".into()),
        };
        let app_b = FocusApp {
            app_id: "org.ringo.Terminal.desktop".into(),
            display_name: "Ringo Terminal".into(),
            icon: Some("utilities-terminal".into()),
        };

        // Focus app A at t0.
        st.apply_focus_transition(Some(app_a.clone()), false, d0, t0, None, None);
        assert_eq!(st.store.days["2026-12-29"].activations["org.mozilla.firefox.desktop"], 1);

        // Two sub-second ticks summing to 1300ms -> records 1s with 300ms carry.
        let t1 = t0 + Duration::from_millis(600);
        st.step_tick(dt(2026, 12, 29, 23, 59, 58), t1, None, None);
        assert_eq!(
            st.store.days["2026-12-29"].apps.get("org.mozilla.firefox.desktop").copied().unwrap_or(0),
            0
        );
        let t2 = t1 + Duration::from_millis(700);
        st.step_tick(dt(2026, 12, 29, 23, 59, 59), t2, None, None);
        assert_eq!(st.store.days["2026-12-29"].apps["org.mozilla.firefox.desktop"], 1);
        assert_eq!(st.store.active.as_ref().unwrap().session_secs, 1);

        // Midnight rollover + huge suspend delta (>10s) gets clamped to MAX_TICK_DELTA_MS.
        let t3 = t2 + Duration::from_secs(120);
        st.step_tick(dt(2026, 12, 30, 0, 0, 10), t3, None, None);
        assert_eq!(st.last_date_key, "2026-12-30");
        assert_eq!(st.store.days["2026-12-30"].apps["org.mozilla.firefox.desktop"], 10);

        // Screen lock pauses accumulation and clears active session.
        let t4 = t3 + Duration::from_secs(5);
        st.apply_focus_transition(Some(app_a.clone()), true, dt(2026, 12, 30, 0, 0, 15), t4, None, None);
        assert!(st.locked);
        assert!(st.store.active.is_none());
        let secs_before_lock_tick = st.store.days["2026-12-30"].apps["org.mozilla.firefox.desktop"];
        let t5 = t4 + Duration::from_secs(9);
        st.step_tick(dt(2026, 12, 30, 0, 0, 24), t5, None, None);
        assert_eq!(
            st.store.days["2026-12-30"].apps["org.mozilla.firefox.desktop"],
            secs_before_lock_tick
        );

        // Unlock and switch to app B -> increments app B activation count.
        let t6 = t5 + Duration::from_secs(1);
        st.apply_focus_transition(Some(app_b), false, dt(2026, 12, 30, 0, 0, 25), t6, None, None);
        assert_eq!(st.store.days["2026-12-30"].activations["org.ringo.Terminal.desktop"], 1);
    }

    #[test]
    fn consume_reset_clears_before_subsequent_write() {
        let dir = std::env::temp_dir().join(format!("ringo-st-ui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let reset_p = dir.join("screen-time-reset.json");
        let live_p = dir.join("screen-time-live.json");
        let persist_p = dir.join("screen-time.json");

        let t0 = Instant::now();
        let d0 = dt(2026, 12, 29, 14, 0, 0);
        let mut st = TrackerState::new_with_store(ScreenTimeStore::default(), d0, t0);
        st.store.record_seconds("2026-12-28", 10, "old.app", "Old", None, 100, true, 10);
        st.store.record_seconds("2026-12-29", 14, "today.app", "Today", None, 200, true, 20);

        write_reset_request(&reset_p, ResetScope::Today, 5000).unwrap();
        assert!(st.consume_reset_if_pending(Some(&reset_p), Some(&live_p), Some(&persist_p), d0));
        assert!(!st.store.days.contains_key("2026-12-29"));
        assert!(st.store.days.contains_key("2026-12-28"));

        write_reset_request(&reset_p, ResetScope::All, 6000).unwrap();
        assert!(st.consume_reset_if_pending(Some(&reset_p), Some(&live_p), Some(&persist_p), d0));
        assert!(st.store.days.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
