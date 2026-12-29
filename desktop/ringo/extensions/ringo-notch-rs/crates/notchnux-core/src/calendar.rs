//! Calendar event integration directly via GNOME Online Accounts OAuth2 and
//! Google Calendar REST API v3 (`soup3`), without depending on `gnome-shell`
//! or Evolution Data Server.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;
use soup::prelude::SessionExt;

use crate::i18n::tr;

const GOA_BUS: &str = "org.gnome.OnlineAccounts";
const GOA_PATH: &str = "/org/gnome/OnlineAccounts";
const GOA_ACCOUNT_IFACE: &str = "org.gnome.OnlineAccounts.Account";
const GOA_CALENDAR_IFACE: &str = "org.gnome.OnlineAccounts.Calendar";
const GOA_OAUTH2_IFACE: &str = "org.gnome.OnlineAccounts.OAuth2Based";
const DBUS_OBJECT_MANAGER_IFACE: &str = "org.freedesktop.DBus.ObjectManager";
const GOOGLE_CALENDAR_API_BASE: &str = "https://www.googleapis.com/calendar/v3";
const REFRESH_INTERVAL_SECS: u32 = 600;
const RETRY_DELAY_SECS: u32 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarSyncState {
    Loading,
    GoaUnavailable,
    NoGoogleAccount,
    CalendarDisabled,
    AttentionNeeded,
    Synced { account_count: usize },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct CalendarEvent {
    pub id: String,
    pub title: String,
    pub location: String,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    pub all_day: bool,
    pub color: Option<String>,
    pub calendar_name: String,
    pub html_link: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DayGroup {
    pub key: NaiveDate,
    pub label: String,
    pub events: Vec<CalendarEvent>,
}

struct CalendarInner {
    events: HashMap<String, CalendarEvent>,
    sync_state: CalendarSyncState,
    last_request_key: String,
    covered_range: Option<(NaiveDate, NaiveDate)>,
    last_selected_date: NaiveDate,
    last_success_unix: i64,
    refresh_source: Option<glib::SourceId>,
    retry_source: Option<glib::SourceId>,
    goa_debounce_source: Option<glib::SourceId>,
    goa_bus: Option<gio::DBusConnection>,
    goa_subscriptions: Vec<gio::SignalSubscriptionId>,
    listeners: Vec<(u64, Rc<dyn Fn()>)>,
    next_listener_id: u64,
    legacy_listener_id: Option<u64>,
    active: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

#[derive(Clone)]
pub struct CalendarStore {
    inner: Rc<RefCell<CalendarInner>>,
}

impl CalendarStore {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(RefCell::new(CalendarInner {
                events: HashMap::new(),
                sync_state: CalendarSyncState::Loading,
                last_request_key: String::new(),
                covered_range: None,
                last_selected_date: Local::now().date_naive(),
                last_success_unix: 0,
                refresh_source: None,
                retry_source: None,
                goa_debounce_source: None,
                goa_bus: None,
                goa_subscriptions: Vec::new(),
                listeners: Vec::new(),
                next_listener_id: 1,
                legacy_listener_id: None,
                active: Arc::new(AtomicBool::new(false)),
                generation: Arc::new(AtomicU64::new(0)),
            })),
        }
    }

    pub fn subscribe<F: Fn() + 'static>(&self, cb: F) -> u64 {
        let mut st = self.inner.borrow_mut();
        let id = st.next_listener_id;
        st.next_listener_id = st.next_listener_id.saturating_add(1);
        st.listeners.push((id, Rc::new(cb)));
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        let mut st = self.inner.borrow_mut();
        st.listeners.retain(|(lid, _)| *lid != id);
        if st.legacy_listener_id == Some(id) {
            st.legacy_listener_id = None;
        }
    }

    pub fn set_on_updated<F: Fn() + 'static>(&self, cb: F) {
        let prev = self.inner.borrow_mut().legacy_listener_id.take();
        if let Some(old_id) = prev {
            self.unsubscribe(old_id);
        }
        let new_id = self.subscribe(cb);
        self.inner.borrow_mut().legacy_listener_id = Some(new_id);
    }

    pub fn sync_state(&self) -> CalendarSyncState {
        self.inner.borrow().sync_state.clone()
    }

    pub fn last_success_unix(&self) -> i64 {
        self.inner.borrow().last_success_unix
    }

    pub fn apply_snapshot(&self, state: CalendarSyncState, events: Vec<CalendarEvent>) {
        {
            let mut st = self.inner.borrow_mut();
            st.events.clear();
            for ev in events {
                st.events.insert(ev.id.clone(), ev);
            }
            st.sync_state = state.clone();
            if matches!(state, CalendarSyncState::Synced { .. }) {
                st.last_success_unix = Utc::now().timestamp();
            }
        }
        self.notify();
    }

    pub fn ensure_initialized(&self) {
        if !self.inner.borrow().active.load(Ordering::Acquire) {
            self.init();
        }
    }

    pub fn force_refresh(&self) {
        let (is_active, selected) = {
            let st = self.inner.borrow();
            (st.active.load(Ordering::Acquire), st.last_selected_date)
        };
        if is_active {
            self.request_range(selected, 45, true);
        } else {
            self.init();
        }
    }

    pub fn init(&self) {
        self.destroy_signals();
        {
            let mut st = self.inner.borrow_mut();
            st.active.store(true, Ordering::Release);
            st.sync_state = CalendarSyncState::Loading;
            st.last_selected_date = Local::now().date_naive();
        }
        self.setup_goa_dbus_watch();
        self.request_range(Local::now().date_naive(), 45, true);

        let store = self.clone();
        let src_id = glib::timeout_add_seconds_local(REFRESH_INTERVAL_SECS, move || {
            if !store.inner.borrow().active.load(Ordering::Acquire) {
                return glib::ControlFlow::Break;
            }
            let selected = store.inner.borrow().last_selected_date;
            store.request_range(selected, 45, true);
            glib::ControlFlow::Continue
        });
        self.inner.borrow_mut().refresh_source = Some(src_id);
    }

    fn setup_goa_dbus_watch(&self) {
        let store = self.clone();
        let active_flag = Arc::clone(&self.inner.borrow().active);
        gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |res| {
            let Ok(bus) = res else {
                return;
            };
            if !active_flag.load(Ordering::Acquire) {
                return;
            }
            let mut subs = Vec::new();
            for signal in ["InterfacesAdded", "InterfacesRemoved"] {
                let st_sig = store.clone();
                let id = bus.signal_subscribe(
                    Some(GOA_BUS),
                    Some(DBUS_OBJECT_MANAGER_IFACE),
                    Some(signal),
                    Some(GOA_PATH),
                    None,
                    gio::DBusSignalFlags::NONE,
                    move |_, _, _, _, _, _| {
                        st_sig.schedule_goa_refresh();
                    },
                );
                subs.push(id);
            }
            {
                let st_prop = store.clone();
                let id = bus.signal_subscribe(
                    Some(GOA_BUS),
                    Some("org.freedesktop.DBus.Properties"),
                    Some("PropertiesChanged"),
                    None,
                    None,
                    gio::DBusSignalFlags::NONE,
                    move |_, _, path, _, _, _| {
                        if path.starts_with(GOA_PATH) {
                            st_prop.schedule_goa_refresh();
                        }
                    },
                );
                subs.push(id);
            }
            let mut inner = store.inner.borrow_mut();
            if !inner.active.load(Ordering::Acquire) {
                for id in subs {
                    bus.signal_unsubscribe(id);
                }
                return;
            }
            inner.goa_bus = Some(bus);
            inner.goa_subscriptions = subs;
        });
    }

    fn schedule_goa_refresh(&self) {
        let mut st = self.inner.borrow_mut();
        if !st.active.load(Ordering::Acquire) {
            return;
        }
        if let Some(prev) = st.goa_debounce_source.take() {
            crate::remove_source_if_present(prev);
        }
        let store = self.clone();
        let src_id = glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
            store.inner.borrow_mut().goa_debounce_source = None;
            if store.inner.borrow().active.load(Ordering::Acquire) {
                store.force_refresh();
            }
        });
        st.goa_debounce_source = Some(src_id);
    }

    fn notify(&self) {
        let cbs: Vec<Rc<dyn Fn()>> = {
            let st = self.inner.borrow();
            st.listeners.iter().map(|(_, cb)| Rc::clone(cb)).collect()
        };
        for cb in cbs {
            cb();
        }
    }

    pub fn destroy_signals(&self) {
        let (refresh_src, retry_src, goa_src, bus_opt, subs) = {
            let mut st = self.inner.borrow_mut();
            st.active.store(false, Ordering::Release);
            st.generation.fetch_add(1, Ordering::AcqRel);
            st.events.clear();
            st.sync_state = CalendarSyncState::Loading;
            st.last_request_key.clear();
            st.covered_range = None;
            st.last_success_unix = 0;
            (
                st.refresh_source.take(),
                st.retry_source.take(),
                st.goa_debounce_source.take(),
                st.goa_bus.take(),
                std::mem::take(&mut st.goa_subscriptions),
            )
        };
        if let Some(src) = refresh_src {
            crate::remove_source_if_present(src);
        }
        if let Some(src) = retry_src {
            crate::remove_source_if_present(src);
        }
        if let Some(src) = goa_src {
            crate::remove_source_if_present(src);
        }
        if let Some(bus) = bus_opt {
            for id in subs {
                bus.signal_unsubscribe(id);
            }
        }
    }

    pub fn refresh_if_stale(&self, max_age_secs: i64) {
        let (is_active, last_ok, selected) = {
            let st = self.inner.borrow();
            (
                st.active.load(Ordering::Acquire),
                st.last_success_unix,
                st.last_selected_date,
            )
        };
        if !is_active {
            return;
        }
        let now_unix = Utc::now().timestamp();
        if last_ok == 0 || now_unix.saturating_sub(last_ok) >= max_age_secs {
            self.request_range(selected, 45, true);
        }
    }

    fn schedule_retry(&self) {
        let mut st = self.inner.borrow_mut();
        if !st.active.load(Ordering::Acquire) || st.retry_source.is_some() {
            return;
        }
        let store = self.clone();
        let src_id = glib::timeout_add_seconds_local_once(RETRY_DELAY_SECS, move || {
            store.inner.borrow_mut().retry_source = None;
            if store.inner.borrow().active.load(Ordering::Acquire) {
                let selected = store.inner.borrow().last_selected_date;
                store.request_range(selected, 45, true);
            }
        });
        st.retry_source = Some(src_id);
    }

    pub fn request_range(&self, selected: NaiveDate, days: i64, force: bool) {
        let today = Local::now().date_naive();
        let start = (today - Duration::days(days.max(30))).min(selected - Duration::days(35));
        let end = (today + Duration::days(days.max(60) + 30)).max(selected + Duration::days(35));

        let start_dt = start_of_day_local(start);
        let end_dt = start_of_day_local(end);
        let key = format!("{}:{}", start_dt.timestamp(), end_dt.timestamp());

        let (active, gen_arc, my_gen) = {
            let mut st = self.inner.borrow_mut();
            st.last_selected_date = selected;
            if !force {
                if let Some((cov_s, cov_e)) = st.covered_range {
                    if start >= cov_s && end <= cov_e && st.last_success_unix > 0 {
                        return;
                    }
                }
                if st.last_request_key == key {
                    return;
                }
            }
            st.last_request_key = key;
            let gen = st.generation.fetch_add(1, Ordering::AcqRel) + 1;
            (Arc::clone(&st.active), Arc::clone(&st.generation), gen)
        };

        // If `init()` was never called (e.g. unit tests), avoid spawning background network calls.
        if !active.load(Ordering::Acquire) {
            return;
        }

        let start_utc = start_dt.with_timezone(&Utc);
        let end_utc = end_dt.with_timezone(&Utc);
        let store = self.clone();

        let (tx, rx) = std::sync::mpsc::channel::<FetchOutcome>();
        std::thread::Builder::new()
            .name("notch-google-calendar".to_string())
            .spawn(move || {
                let res = fetch_all_google_events_with_state(start_utc, end_utc);
                let _ = tx.send(res);
            })
            .ok();

        glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
            if !active.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != my_gen {
                return glib::ControlFlow::Break;
            }
            match rx.try_recv() {
                Ok(FetchOutcome::Synced {
                    account_count,
                    events: fetched,
                }) => {
                    let retry_src = {
                        let mut st = store.inner.borrow_mut();
                        st.events.clear();
                        for ev in fetched {
                            st.events.insert(ev.id.clone(), ev);
                        }
                        st.sync_state = CalendarSyncState::Synced { account_count };
                        st.covered_range = Some((start, end));
                        st.last_success_unix = Utc::now().timestamp();
                        st.retry_source.take()
                    };
                    if let Some(src) = retry_src {
                        crate::remove_source_if_present(src);
                    }
                    store.notify();
                    glib::ControlFlow::Break
                }
                Ok(FetchOutcome::Disconnected(state)) => {
                    let retry_src = {
                        let mut st = store.inner.borrow_mut();
                        st.events.clear();
                        st.sync_state = state;
                        st.covered_range = None;
                        st.last_success_unix = 0;
                        st.retry_source.take()
                    };
                    if let Some(src) = retry_src {
                        crate::remove_source_if_present(src);
                    }
                    store.notify();
                    glib::ControlFlow::Break
                }
                Ok(FetchOutcome::TransientError(err)) => {
                    {
                        let mut st = store.inner.borrow_mut();
                        st.sync_state = CalendarSyncState::Error(err);
                    }
                    store.notify();
                    store.schedule_retry();
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            }
        });
    }

    pub fn collect_events(&self, days: i64, selected_date: Option<NaiveDate>) -> Vec<CalendarEvent> {
        let start_date = selected_date.unwrap_or_else(|| Local::now().date_naive());
        let start = start_of_day_local(start_date);
        let span = if selected_date.is_some() { 1 } else { days };
        let end = start_of_day_local(start_date + Duration::days(span));

        let mut list: Vec<CalendarEvent> = self
            .inner
            .borrow()
            .events
            .values()
            .filter(|ev| event_overlaps(ev, start, end))
            .cloned()
            .collect();
        list.sort_by_key(|ev| ev.start.timestamp_millis());
        list
    }

    pub fn collect_events_for_date(&self, date: NaiveDate) -> Vec<CalendarEvent> {
        let start = start_of_day_local(date);
        let end = start_of_day_local(date + Duration::days(1));

        let mut list: Vec<CalendarEvent> = self
            .inner
            .borrow()
            .events
            .values()
            .filter(|ev| event_overlaps(ev, start, end))
            .cloned()
            .collect();
        list.sort_by(|a, b| {
            (!a.all_day)
                .cmp(&(!b.all_day))
                .then_with(|| a.start.timestamp_millis().cmp(&b.start.timestamp_millis()))
                .then_with(|| a.end.timestamp_millis().cmp(&b.end.timestamp_millis()))
                .then_with(|| a.title.cmp(&b.title))
        });
        list
    }

    pub fn collect_upcoming_events(
        &self,
        days: i64,
        now: DateTime<Local>,
    ) -> Vec<CalendarEvent> {
        let today = now.date_naive();
        let start = start_of_day_local(today);
        let end = start_of_day_local(today + Duration::days(days.max(1)));

        let mut list: Vec<CalendarEvent> = self
            .inner
            .borrow()
            .events
            .values()
            .filter(|ev| event_overlaps(ev, start, end) && (ev.all_day || ev.end > now))
            .cloned()
            .collect();
        list.sort_by(|a, b| {
            let da = a.start.date_naive().max(today);
            let db = b.start.date_naive().max(today);
            da.cmp(&db)
                .then_with(|| (!a.all_day).cmp(&(!b.all_day)))
                .then_with(|| a.start.timestamp_millis().cmp(&b.start.timestamp_millis()))
                .then_with(|| a.title.cmp(&b.title))
        });
        list
    }

    pub fn event_markers_in_month(
        &self,
        year: i32,
        month: u32,
    ) -> HashMap<u32, Vec<Option<String>>> {
        let mut out = HashMap::new();
        let Some(month_first) = NaiveDate::from_ymd_opt(year, month, 1) else {
            return out;
        };
        let (next_year, next_month) = if month >= 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        let Some(next_first) = NaiveDate::from_ymd_opt(next_year, next_month, 1) else {
            return out;
        };
        let dim = (next_first - month_first).num_days().max(0) as u32;
        if dim == 0 {
            return out;
        }
        let month_start = start_of_day_local(month_first);
        let month_end = start_of_day_local(next_first);

        let mut month_events: Vec<CalendarEvent> = self
            .inner
            .borrow()
            .events
            .values()
            .filter(|ev| event_overlaps(ev, month_start, month_end))
            .cloned()
            .collect();
        month_events.sort_by(|a, b| {
            (!a.all_day)
                .cmp(&(!b.all_day))
                .then_with(|| a.start.timestamp_millis().cmp(&b.start.timestamp_millis()))
                .then_with(|| a.id.cmp(&b.id))
        });

        for day in 1..=dim {
            let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
                continue;
            };
            let day_start = start_of_day_local(date);
            let day_end = start_of_day_local(date + Duration::days(1));
            let mut colors: Vec<Option<String>> = Vec::new();
            for ev in &month_events {
                if !event_overlaps(ev, day_start, day_end) {
                    continue;
                }
                let norm = ev
                    .color
                    .as_deref()
                    .map(|c| c.trim().to_ascii_lowercase())
                    .filter(|c| !c.is_empty());
                if !colors.contains(&norm) {
                    colors.push(norm);
                    if colors.len() >= 3 {
                        break;
                    }
                }
            }
            if !colors.is_empty() {
                out.insert(day, colors);
            }
        }
        out
    }

    pub fn group_events_by_day(&self, events: &[CalendarEvent]) -> Vec<DayGroup> {
        let today = Local::now().date_naive();
        let tomorrow = today + Duration::days(1);
        let mut groups: Vec<DayGroup> = Vec::new();
        for ev in events {
            let key = ev.start.date_naive();
            if let Some(existing) = groups.iter_mut().find(|g| g.key == key) {
                existing.events.push(ev.clone());
                continue;
            }
            let label = if key == today {
                tr("Today")
            } else if key == tomorrow {
                tr("Tomorrow")
            } else {
                format_localized_date(ev.start, "%a, %b %-d")
            };
            groups.push(DayGroup {
                key,
                label,
                events: vec![ev.clone()],
            });
        }
        groups
    }
}

impl Default for CalendarStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
enum FetchOutcome {
    Synced {
        account_count: usize,
        events: Vec<CalendarEvent>,
    },
    Disconnected(CalendarSyncState),
    TransientError(String),
}

#[derive(Debug)]
enum FetchError {
    Auth(String),
    Other(String),
}

#[derive(Debug, Default)]
struct GoaAccountScan {
    enabled_paths: Vec<String>,
    has_google_account: bool,
    has_calendar_disabled: bool,
    has_attention_needed: bool,
}

fn is_goa_unavailable_dbus_error(err: &str) -> bool {
    err.contains("ServiceUnknown")
        || err.contains("NameHasNoOwner")
        || err.contains("Failed to execute program")
        || err.contains("org.freedesktop.DBus.Error.Spawn")
}

fn is_auth_error_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("notauthorized")
        || lower.contains("not authorized")
        || lower.contains("invalid_grant")
        || lower.contains("unauthorized")
}

fn fetch_all_google_events_with_state(
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> FetchOutcome {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return FetchOutcome::TransientError("session bus unavailable".to_string());
    };

    let managed = match bus.call_sync(
        Some(GOA_BUS),
        GOA_PATH,
        DBUS_OBJECT_MANAGER_IFACE,
        "GetManagedObjects",
        None,
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) {
        Ok(m) => m,
        Err(e) => {
            let msg = e.to_string();
            if is_goa_unavailable_dbus_error(&msg) {
                return FetchOutcome::Disconnected(CalendarSyncState::GoaUnavailable);
            }
            return FetchOutcome::TransientError(format!("GOA GetManagedObjects failed: {msg}"));
        }
    };

    let scan = scan_google_calendar_accounts(&managed);
    if scan.enabled_paths.is_empty() {
        let state = if scan.has_attention_needed {
            CalendarSyncState::AttentionNeeded
        } else if scan.has_calendar_disabled {
            CalendarSyncState::CalendarDisabled
        } else {
            CalendarSyncState::NoGoogleAccount
        };
        return FetchOutcome::Disconnected(state);
    }

    let mut all_events = Vec::new();
    let mut succeeded = 0usize;
    let mut saw_auth_error = false;
    let mut saw_transient_error = false;
    let mut last_err: Option<String> = None;

    for obj_path in scan.enabled_paths {
        let token_res = bus.call_sync(
            Some(GOA_BUS),
            obj_path.as_str(),
            GOA_OAUTH2_IFACE,
            "GetAccessToken",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        );
        let token_var = match token_res {
            Ok(v) => v,
            Err(e) => {
                let msg = e.to_string();
                if is_auth_error_message(&msg) {
                    saw_auth_error = true;
                } else {
                    saw_transient_error = true;
                }
                last_err = Some(format!("GOA GetAccessToken failed: {msg}"));
                continue;
            }
        };
        let Some((access_token, _expires_in)) = token_var.get::<(String, i32)>() else {
            saw_transient_error = true;
            last_err = Some("unexpected GetAccessToken reply".to_string());
            continue;
        };
        if access_token.is_empty() {
            saw_auth_error = true;
            last_err = Some("empty access token".to_string());
            continue;
        }

        let account_key = obj_path.rsplit('/').next().unwrap_or(&obj_path);
        match fetch_google_events_with_base_inner(
            GOOGLE_CALENDAR_API_BASE,
            &access_token,
            account_key,
            start_utc,
            end_utc,
        ) {
            Ok(mut evs) => {
                succeeded += 1;
                all_events.append(&mut evs);
            }
            Err(FetchError::Auth(err)) => {
                saw_auth_error = true;
                last_err = Some(err);
            }
            Err(FetchError::Other(err)) => {
                saw_transient_error = true;
                last_err = Some(err);
            }
        }
    }

    if succeeded > 0 {
        FetchOutcome::Synced {
            account_count: succeeded,
            events: all_events,
        }
    } else if saw_auth_error && !saw_transient_error {
        FetchOutcome::Disconnected(CalendarSyncState::AttentionNeeded)
    } else {
        FetchOutcome::TransientError(
            last_err.unwrap_or_else(|| "Google Calendar fetch failed".to_string()),
        )
    }
}

fn scan_google_calendar_accounts(managed: &glib::Variant) -> GoaAccountScan {
    let mut scan = GoaAccountScan::default();
    if managed.n_children() == 0 {
        return scan;
    }
    let objects_var = managed.child_value(0);
    for i in 0..objects_var.n_children() {
        let entry = objects_var.child_value(i);
        if entry.n_children() < 2 {
            continue;
        }
        let path_var = entry.child_value(0);
        let Some(obj_path) = path_var.str() else {
            continue;
        };
        let ifaces = entry.child_value(1);

        let mut has_oauth2 = false;
        let mut has_calendar = false;
        let mut is_google = false;
        let mut calendar_disabled = false;
        let mut attention_needed = false;

        for j in 0..ifaces.n_children() {
            let iface_entry = ifaces.child_value(j);
            if iface_entry.n_children() < 2 {
                continue;
            }
            let iface_name_var = iface_entry.child_value(0);
            let Some(iface_name) = iface_name_var.str() else {
                continue;
            };
            match iface_name {
                GOA_OAUTH2_IFACE => has_oauth2 = true,
                GOA_CALENDAR_IFACE => has_calendar = true,
                GOA_ACCOUNT_IFACE => {
                    let props = iface_entry.child_value(1);
                    for k in 0..props.n_children() {
                        let prop = props.child_value(k);
                        if prop.n_children() < 2 {
                            continue;
                        }
                        let key_var = prop.child_value(0);
                        let Some(key) = key_var.str() else {
                            continue;
                        };
                        let val = prop.child_value(1).as_variant();
                        match key {
                            "ProviderType" => {
                                if let Some(v) = val.and_then(|v| v.str().map(str::to_string)) {
                                    is_google = v.eq_ignore_ascii_case("google");
                                }
                            }
                            "CalendarDisabled" => {
                                calendar_disabled =
                                    val.and_then(|v| v.get::<bool>()).unwrap_or(false);
                            }
                            "AttentionNeeded" => {
                                attention_needed =
                                    val.and_then(|v| v.get::<bool>()).unwrap_or(false);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        if is_google {
            scan.has_google_account = true;
            if attention_needed {
                scan.has_attention_needed = true;
            }
            if calendar_disabled {
                scan.has_calendar_disabled = true;
            }
            if has_oauth2 && has_calendar && !calendar_disabled && !attention_needed {
                scan.enabled_paths.push(obj_path.to_string());
            }
        }
    }
    scan.enabled_paths.sort();
    scan
}

#[cfg(test)]
fn extract_google_calendar_account_paths(managed: &glib::Variant) -> Vec<String> {
    scan_google_calendar_accounts(managed).enabled_paths
}

fn http_get_bearer(
    session: &soup::Session,
    url: &str,
    token: &str,
) -> Result<String, FetchError> {
    let msg = soup::Message::new("GET", url)
        .map_err(|e| FetchError::Other(format!("invalid calendar URL: {e}")))?;
    let auth = format!("Bearer {token}");
    let headers = msg
        .request_headers()
        .ok_or_else(|| FetchError::Other("missing request headers".to_string()))?;
    headers.append("Authorization", &auth);
    headers.append("Accept", "application/json");

    let bytes = session
        .send_and_read(&msg, gio::Cancellable::NONE)
        .map_err(|e| FetchError::Other(format!("HTTP request failed: {e}")))?;
    let status = msg.status();
    if status == soup::Status::Unauthorized {
        return Err(FetchError::Auth(format!(
            "Google Calendar API HTTP status {status:?}"
        )));
    }
    if status != soup::Status::Ok {
        return Err(FetchError::Other(format!(
            "Google Calendar API HTTP status {status:?}"
        )));
    }
    String::from_utf8(bytes.to_vec())
        .map_err(|e| FetchError::Other(format!("invalid UTF-8 response: {e}")))
}

#[cfg(test)]
fn fetch_google_events_with_base(
    base_url: &str,
    token: &str,
    account_key: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<Vec<CalendarEvent>, String> {
    fetch_google_events_with_base_inner(base_url, token, account_key, start_utc, end_utc).map_err(
        |e| match e {
            FetchError::Auth(s) | FetchError::Other(s) => s,
        },
    )
}

fn fetch_google_events_with_base_inner(
    base_url: &str,
    token: &str,
    account_key: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<Vec<CalendarEvent>, FetchError> {
    let session = soup::Session::builder().timeout(15).build();
    let base = base_url.trim_end_matches('/');

    let list_url = format!(
        "{base}/users/me/calendarList?fields=items(id,summary,backgroundColor,primary,selected,hidden,deleted)"
    );
    let calendars = match http_get_bearer(&session, &list_url, token) {
        Ok(body) => {
            let entries = parse_calendar_list_entries(&body);
            if entries.is_empty() {
                vec![CalendarListMeta {
                    id: "primary".to_string(),
                    summary: String::new(),
                    background_color: None,
                }]
            } else {
                entries
            }
        }
        Err(FetchError::Auth(err)) => return Err(FetchError::Auth(err)),
        Err(FetchError::Other(_)) => vec![CalendarListMeta {
            id: "primary".to_string(),
            summary: String::new(),
            background_color: None,
        }],
    };

    let tmin = utf8_percent_encode(
        &start_utc.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        NON_ALPHANUMERIC,
    )
    .to_string();
    let tmax = utf8_percent_encode(
        &end_utc.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        NON_ALPHANUMERIC,
    )
    .to_string();

    let mut out = Vec::new();
    let mut succeeded = 0usize;
    let mut last_err: Option<FetchError> = None;

    for cal in calendars {
        let encoded_id = utf8_percent_encode(&cal.id, NON_ALPHANUMERIC).to_string();
        let mut page_token: Option<String> = None;
        for _page in 0..4 {
            let mut url = format!(
                "{base}/calendars/{encoded_id}/events?singleEvents=true&orderBy=startTime&timeMin={tmin}&timeMax={tmax}&maxResults=250&fields=items(id,status,summary,location,start,end,htmlLink),nextPageToken"
            );
            if let Some(ref tok) = page_token {
                let encoded_tok = utf8_percent_encode(tok, NON_ALPHANUMERIC).to_string();
                url.push_str(&format!("&pageToken={encoded_tok}"));
            }
            match http_get_bearer(&session, &url, token) {
                Ok(body) => {
                    succeeded += 1;
                    let (mut page_evs, next_tok) = parse_google_events_page(
                        &body,
                        account_key,
                        &cal.id,
                        &cal.summary,
                        cal.background_color.as_deref(),
                    );
                    out.append(&mut page_evs);
                    page_token = next_tok.filter(|t| !t.trim().is_empty());
                    if page_token.is_none() {
                        break;
                    }
                }
                Err(err) => {
                    last_err = Some(err);
                    break;
                }
            }
        }
    }

    if succeeded == 0 {
        if let Some(err) = last_err {
            return Err(err);
        }
    }

    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CalendarListMeta {
    id: String,
    summary: String,
    background_color: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CalendarListResponse {
    #[serde(default)]
    items: Vec<CalendarListEntry>,
}

#[derive(Debug, Deserialize)]
struct CalendarListEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(rename = "backgroundColor", default)]
    background_color: Option<String>,
    #[serde(default)]
    primary: Option<bool>,
    #[serde(default)]
    selected: Option<bool>,
    #[serde(default)]
    hidden: Option<bool>,
    #[serde(default)]
    deleted: Option<bool>,
}

fn parse_calendar_list_entries(json: &str) -> Vec<CalendarListMeta> {
    let Ok(resp) = serde_json::from_str::<CalendarListResponse>(json) else {
        return Vec::new();
    };
    let mut selected = Vec::new();
    let mut primary = Vec::new();
    for item in resp.items {
        if item.id.is_empty() || item.hidden == Some(true) || item.deleted == Some(true) {
            continue;
        }
        let meta = CalendarListMeta {
            id: item.id,
            summary: item.summary.unwrap_or_default(),
            background_color: item.background_color.filter(|c| !c.trim().is_empty()),
        };
        if item.primary == Some(true) {
            primary.push(meta.clone());
        }
        if item.selected.unwrap_or(true) {
            selected.push(meta);
        }
    }
    if !selected.is_empty() {
        selected
    } else {
        primary
    }
}

#[cfg(test)]
fn parse_calendar_list(json: &str) -> Vec<String> {
    parse_calendar_list_entries(json)
        .into_iter()
        .map(|e| e.id)
        .collect()
}

#[derive(Debug, Deserialize)]
struct EventsResponse {
    #[serde(default)]
    items: Vec<GoogleEvent>,
    #[serde(rename = "nextPageToken", default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GoogleEvent {
    #[serde(default)]
    id: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    location: Option<String>,
    #[serde(default)]
    start: Option<GoogleEventTime>,
    #[serde(default)]
    end: Option<GoogleEventTime>,
    #[serde(rename = "htmlLink", default)]
    html_link: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GoogleEventTime {
    #[serde(default)]
    date: Option<String>,
    #[serde(rename = "dateTime", default)]
    date_time: Option<String>,
}

fn parse_google_time(time: &GoogleEventTime) -> Option<(DateTime<Local>, bool)> {
    if let Some(date_str) = time.date.as_deref() {
        let date = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d").ok()?;
        return Some((start_of_day_local(date), true));
    }
    if let Some(dt_str) = time.date_time.as_deref() {
        let dt = DateTime::parse_from_rfc3339(dt_str.trim()).ok()?;
        return Some((dt.with_timezone(&Local), false));
    }
    None
}

fn parse_google_events_page(
    json: &str,
    account_key: &str,
    cal_id: &str,
    cal_name: &str,
    cal_color: Option<&str>,
) -> (Vec<CalendarEvent>, Option<String>) {
    let Ok(resp) = serde_json::from_str::<EventsResponse>(json) else {
        return (Vec::new(), None);
    };
    let mut events = Vec::new();
    for ev in resp.items {
        if ev.status.eq_ignore_ascii_case("cancelled") {
            continue;
        }
        let Some(ref start_raw) = ev.start else {
            continue;
        };
        let Some((start_dt, all_day)) = parse_google_time(start_raw) else {
            continue;
        };
        let end_dt = ev
            .end
            .as_ref()
            .and_then(parse_google_time)
            .map(|(dt, _)| dt)
            .unwrap_or_else(|| {
                if all_day {
                    start_dt + Duration::days(1)
                } else {
                    start_dt + Duration::hours(1)
                }
            });
        let title = if ev.summary.trim().is_empty() {
            tr("Untitled event")
        } else {
            ev.summary.clone()
        };
        let id = if ev.id.is_empty() {
            format!("{account_key}:{cal_id}:{}:{title}", start_dt.timestamp())
        } else {
            format!("{account_key}:{cal_id}:{}", ev.id)
        };
        events.push(CalendarEvent {
            id,
            title,
            location: ev.location.unwrap_or_default(),
            start: start_dt,
            end: end_dt,
            all_day,
            color: cal_color.map(str::to_string),
            calendar_name: cal_name.to_string(),
            html_link: ev.html_link.filter(|s| !s.trim().is_empty()),
        });
    }
    (events, resp.next_page_token)
}

#[cfg(test)]
fn parse_google_events(json: &str, account_key: &str, cal_id: &str) -> Vec<CalendarEvent> {
    parse_google_events_page(json, account_key, cal_id, "", None).0
}

fn start_of_day_local(date: NaiveDate) -> DateTime<Local> {
    let naive = date.and_hms_opt(0, 0, 0).unwrap();
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .unwrap_or_else(Local::now)
}

fn event_overlaps(ev: &CalendarEvent, start: DateTime<Local>, end: DateTime<Local>) -> bool {
    let ev_end = if ev.end <= ev.start {
        ev.start + Duration::milliseconds(1)
    } else {
        ev.end
    };
    ev.start < end && ev_end > start
}

/// Format a `DateTime<Local>` via GLib's locale-aware `GDateTime::format`.
pub fn format_localized_date(dt: DateTime<Local>, fmt: &str) -> String {
    glib::DateTime::from_unix_local(dt.timestamp())
        .and_then(|gdt| gdt.format(fmt))
        .map(|s| s.to_string())
        .unwrap_or_else(|_| dt.format(fmt).to_string())
}

pub fn format_event_time(dt: DateTime<Local>) -> String {
    format_localized_date(dt, "%X")
        .rsplit_once(':')
        .map(|(hm, _)| hm.to_string())
        .unwrap_or_else(|| format_localized_date(dt, "%H:%M"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use glib::prelude::ToVariant;
    use soup::prelude::*;

    #[test]
    fn overlaps_day_boundary() {
        let today = Local::now().date_naive();
        let s = start_of_day_local(today) + Duration::hours(10);
        let e = s + Duration::hours(1);
        let ev = CalendarEvent {
            id: "1".into(),
            title: "Meet".into(),
            location: String::new(),
            start: s,
            end: e,
            all_day: false,
            color: None,
            calendar_name: String::new(),
            html_link: None,
        };
        let day_start = start_of_day_local(today);
        let day_end = start_of_day_local(today + Duration::days(1));
        assert!(event_overlaps(&ev, day_start, day_end));
    }

    #[test]
    fn notify_allows_reentrant_borrow_mut() {
        let store = CalendarStore::new();
        let store_c = store.clone();
        let called = std::rc::Rc::new(std::cell::Cell::new(false));
        let called_c = called.clone();
        store.set_on_updated(move || {
            store_c.request_range(Local::now().date_naive(), 30, false);
            let _ = store_c.collect_events(14, None);
            called_c.set(true);
        });
        store.notify();
        assert!(called.get());
    }

    #[test]
    fn parses_calendar_list_filters_and_primary_fallback() {
        let json = r#"{
            "items": [
                {"id": "work@example.com", "selected": true},
                {"id": "hidden@example.com", "selected": true, "hidden": true},
                {"id": "deleted@example.com", "selected": true, "deleted": true},
                {"id": "unselected@example.com", "selected": false},
                {"id": "default@example.com"}
            ]
        }"#;
        assert_eq!(
            parse_calendar_list(json),
            vec!["work@example.com", "default@example.com"]
        );

        let fallback_json = r#"{
            "items": [
                {"id": "main@example.com", "primary": true, "selected": false},
                {"id": "other@example.com", "selected": false}
            ]
        }"#;
        assert_eq!(parse_calendar_list(fallback_json), vec!["main@example.com"]);
    }

    #[test]
    fn parses_google_events_timed_all_day_and_cancelled() {
        let json = r#"{
            "items": [
                {
                    "id": "evt-1",
                    "status": "confirmed",
                    "summary": "Design Review",
                    "location": "Room 3",
                    "start": {"dateTime": "2026-12-21T10:00:00+09:00"},
                    "end": {"dateTime": "2026-12-21T11:30:00+09:00"}
                },
                {
                    "id": "evt-2",
                    "status": "confirmed",
                    "summary": "Holiday",
                    "start": {"date": "2026-12-25"},
                    "end": {"date": "2026-12-26"}
                },
                {
                    "id": "evt-3",
                    "status": "cancelled",
                    "summary": "Cancelled Meeting",
                    "start": {"dateTime": "2026-12-22T12:00:00Z"},
                    "end": {"dateTime": "2026-12-22T13:00:00Z"}
                },
                {
                    "id": "evt-4",
                    "status": "confirmed",
                    "summary": "",
                    "start": {"dateTime": "2026-12-23T09:00:00Z"}
                }
            ]
        }"#;
        let events = parse_google_events(json, "acct0", "primary");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].id, "acct0:primary:evt-1");
        assert_eq!(events[0].title, "Design Review");
        assert_eq!(events[0].location, "Room 3");
        assert!(!events[0].all_day);
        assert_eq!((events[0].end - events[0].start).num_minutes(), 90);

        assert_eq!(events[1].id, "acct0:primary:evt-2");
        assert_eq!(events[1].title, "Holiday");
        assert!(events[1].all_day);
        assert_eq!(
            events[1].start.date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 25).unwrap()
        );

        assert_eq!(events[2].id, "acct0:primary:evt-4");
        assert_eq!(events[2].title, tr("Untitled event"));
        assert!(!events[2].all_day);
        assert_eq!((events[2].end - events[2].start).num_minutes(), 60);
    }

    #[test]
    fn extracts_only_enabled_google_calendar_accounts() {
        let mut objects: HashMap<
            glib::variant::ObjectPath,
            HashMap<String, HashMap<String, glib::Variant>>,
        > = HashMap::new();

        let make_acct = |provider: &str, cal_disabled: bool, attention: bool, with_oauth: bool, with_cal: bool| {
            let mut ifaces: HashMap<String, HashMap<String, glib::Variant>> = HashMap::new();
            let mut acct_props: HashMap<String, glib::Variant> = HashMap::new();
            acct_props.insert("ProviderType".to_string(), provider.to_variant());
            acct_props.insert("CalendarDisabled".to_string(), cal_disabled.to_variant());
            acct_props.insert("AttentionNeeded".to_string(), attention.to_variant());
            ifaces.insert(GOA_ACCOUNT_IFACE.to_string(), acct_props);
            if with_oauth {
                ifaces.insert(GOA_OAUTH2_IFACE.to_string(), HashMap::new());
            }
            if with_cal {
                ifaces.insert(GOA_CALENDAR_IFACE.to_string(), HashMap::new());
            }
            ifaces
        };

        objects.insert(
            glib::variant::ObjectPath::try_from("/org/gnome/OnlineAccounts/Accounts/account_ok").unwrap(),
            make_acct("google", false, false, true, true),
        );
        objects.insert(
            glib::variant::ObjectPath::try_from("/org/gnome/OnlineAccounts/Accounts/account_disabled").unwrap(),
            make_acct("google", true, false, true, true),
        );
        objects.insert(
            glib::variant::ObjectPath::try_from("/org/gnome/OnlineAccounts/Accounts/account_attn").unwrap(),
            make_acct("google", false, true, true, true),
        );
        objects.insert(
            glib::variant::ObjectPath::try_from("/org/gnome/OnlineAccounts/Accounts/account_other").unwrap(),
            make_acct("nextcloud", false, false, true, true),
        );
        objects.insert(
            glib::variant::ObjectPath::try_from("/org/gnome/OnlineAccounts/Accounts/account_no_oauth").unwrap(),
            make_acct("google", false, false, false, true),
        );

        let managed = (objects,).to_variant();
        let paths = extract_google_calendar_account_paths(&managed);
        assert_eq!(paths, vec!["/org/gnome/OnlineAccounts/Accounts/account_ok"]);
    }

    #[test]
    fn fetches_calendar_list_and_events_with_bearer_header() {
        let (port_tx, port_rx) = std::sync::mpsc::channel::<u16>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let auth_seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let auth_seen_srv = Arc::clone(&auth_seen);

        let server_thread = std::thread::spawn(move || {
            let ctx = glib::MainContext::new();
            let main_loop = glib::MainLoop::new(Some(&ctx), false);
            let loop_quit = main_loop.clone();
            ctx.with_thread_default(|| {
                let server = soup::Server::builder().build();
                server.add_handler(Some("/"), move |_, message, path, _| {
                    let hdr = message
                        .request_headers()
                        .and_then(|h| h.one("Authorization").map(|s| s.to_string()))
                        .unwrap_or_default();
                    auth_seen_srv.lock().unwrap().push(hdr.clone());
                    if hdr != "Bearer test-token-123" {
                        message.set_status(401, None);
                        return;
                    }
                    if path == "/users/me/calendarList" {
                        let body = br#"{"items":[{"id":"primary","primary":true,"selected":true}]}"#;
                        message.set_status(200, None);
                        message.set_response(Some("application/json"), soup::MemoryUse::Copy, body);
                    } else if path == "/calendars/primary/events" {
                        let body = br#"{"items":[{"id":"e1","status":"confirmed","summary":"Standup","start":{"dateTime":"2026-12-21T09:00:00+09:00"},"end":{"dateTime":"2026-12-21T09:30:00+09:00"}}]}"#;
                        message.set_status(200, None);
                        message.set_response(Some("application/json"), soup::MemoryUse::Copy, body);
                    } else {
                        message.set_status(404, None);
                    }
                });
                server
                    .listen_local(0, soup::ServerListenOptions::IPV4_ONLY)
                    .unwrap();
                let port = server.uris()[0].port() as u16;
                let _ = port_tx.send(port);

                ctx.spawn_local(async move {
                    loop {
                        if stop_rx.try_recv().is_ok() {
                            break;
                        }
                        glib::timeout_future(std::time::Duration::from_millis(20)).await;
                    }
                    soup::prelude::ServerExt::disconnect(&server);
                    loop_quit.quit();
                });

                main_loop.run();
            })
            .unwrap();
        });

        let port = port_rx.recv().unwrap();
        let base_url = format!("http://127.0.0.1:{port}");
        let start = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();

        let events = fetch_google_events_with_base(&base_url, "test-token-123", "acct0", start, end)
            .expect("google fetch succeeds");
        let _ = stop_tx.send(());
        let _ = server_thread.join();

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, "acct0:primary:e1");
        assert_eq!(events[0].title, "Standup");
        let seen = auth_seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen.iter().all(|h| h == "Bearer test-token-123"));
    }

    #[test]
    fn scans_google_account_states_accurately() {
        let mut objects: HashMap<
            glib::variant::ObjectPath,
            HashMap<String, HashMap<String, glib::Variant>>,
        > = HashMap::new();

        // Empty -> no google account
        let empty = (objects.clone(),).to_variant();
        let scan_empty = scan_google_calendar_accounts(&empty);
        assert!(!scan_empty.has_google_account);
        assert!(!scan_empty.has_calendar_disabled);
        assert!(!scan_empty.has_attention_needed);
        assert!(scan_empty.enabled_paths.is_empty());

        // Disabled calendar account
        let mut ifaces_dis: HashMap<String, HashMap<String, glib::Variant>> = HashMap::new();
        let mut props_dis = HashMap::new();
        props_dis.insert("ProviderType".to_string(), "google".to_variant());
        props_dis.insert("CalendarDisabled".to_string(), true.to_variant());
        props_dis.insert("AttentionNeeded".to_string(), false.to_variant());
        ifaces_dis.insert(GOA_ACCOUNT_IFACE.to_string(), props_dis);
        ifaces_dis.insert(GOA_OAUTH2_IFACE.to_string(), HashMap::new());
        ifaces_dis.insert(GOA_CALENDAR_IFACE.to_string(), HashMap::new());
        objects.insert(
            glib::variant::ObjectPath::try_from("/org/gnome/OnlineAccounts/Accounts/a_dis").unwrap(),
            ifaces_dis,
        );
        let scan_dis = scan_google_calendar_accounts(&(objects.clone(),).to_variant());
        assert!(scan_dis.has_google_account);
        assert!(scan_dis.has_calendar_disabled);
        assert!(!scan_dis.has_attention_needed);
        assert!(scan_dis.enabled_paths.is_empty());

        // Attention needed account
        let mut ifaces_attn: HashMap<String, HashMap<String, glib::Variant>> = HashMap::new();
        let mut props_attn = HashMap::new();
        props_attn.insert("ProviderType".to_string(), "google".to_variant());
        props_attn.insert("CalendarDisabled".to_string(), false.to_variant());
        props_attn.insert("AttentionNeeded".to_string(), true.to_variant());
        ifaces_attn.insert(GOA_ACCOUNT_IFACE.to_string(), props_attn);
        ifaces_attn.insert(GOA_OAUTH2_IFACE.to_string(), HashMap::new());
        ifaces_attn.insert(GOA_CALENDAR_IFACE.to_string(), HashMap::new());
        objects.insert(
            glib::variant::ObjectPath::try_from("/org/gnome/OnlineAccounts/Accounts/b_attn").unwrap(),
            ifaces_attn,
        );
        let scan_attn = scan_google_calendar_accounts(&(objects,).to_variant());
        assert!(scan_attn.has_google_account);
        assert!(scan_attn.has_calendar_disabled);
        assert!(scan_attn.has_attention_needed);
        assert!(scan_attn.enabled_paths.is_empty());
    }

    #[test]
    fn parses_calendar_metadata_and_paginates_events() {
        let (port_tx, port_rx) = std::sync::mpsc::channel::<u16>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();

        let server_thread = std::thread::spawn(move || {
            let ctx = glib::MainContext::new();
            let main_loop = glib::MainLoop::new(Some(&ctx), false);
            let loop_quit = main_loop.clone();
            ctx.with_thread_default(|| {
                let server = soup::Server::builder().build();
                server.add_handler(Some("/"), move |_, message, path, query| {
                    if path == "/users/me/calendarList" {
                        let body = r##"{"items":[{"id":"work@group","summary":"仕事","backgroundColor":"#d50000","primary":true,"selected":true}]}"##.as_bytes();
                        message.set_status(200, None);
                        message.set_response(Some("application/json"), soup::MemoryUse::Copy, body);
                    } else if path == "/calendars/work%40group/events" || path == "/calendars/work@group/events" {
                        let is_p2 = query.get("pageToken").copied() == Some("p2");
                        let body: &[u8] = if is_p2 {
                            r##"{"items":[{"id":"e2","status":"confirmed","summary":"夕会","start":{"dateTime":"2026-12-21T17:00:00+09:00"},"end":{"dateTime":"2026-12-21T17:30:00+09:00"},"htmlLink":"https://calendar.google.com/event?eid=2"}]}"##.as_bytes()
                        } else {
                            r##"{"items":[{"id":"e1","status":"confirmed","summary":"朝会","location":"会議室A","start":{"dateTime":"2026-12-21T09:00:00+09:00"},"end":{"dateTime":"2026-12-21T09:30:00+09:00"},"htmlLink":"https://calendar.google.com/event?eid=1"}],"nextPageToken":"p2"}"##.as_bytes()
                        };
                        message.set_status(200, None);
                        message.set_response(Some("application/json"), soup::MemoryUse::Copy, body);
                    } else {
                        message.set_status(404, None);
                    }
                });
                server
                    .listen_local(0, soup::ServerListenOptions::IPV4_ONLY)
                    .unwrap();
                let _ = port_tx.send(server.uris()[0].port() as u16);

                ctx.spawn_local(async move {
                    loop {
                        if stop_rx.try_recv().is_ok() {
                            break;
                        }
                        glib::timeout_future(std::time::Duration::from_millis(20)).await;
                    }
                    soup::prelude::ServerExt::disconnect(&server);
                    loop_quit.quit();
                });
                main_loop.run();
            })
            .unwrap();
        });

        let port = port_rx.recv().unwrap();
        let base_url = format!("http://127.0.0.1:{port}");
        let start = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();

        let events = fetch_google_events_with_base(&base_url, "tok", "acct0", start, end)
            .expect("paginated fetch succeeds");
        let _ = stop_tx.send(());
        let _ = server_thread.join();

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].title, "朝会");
        assert_eq!(events[0].calendar_name, "仕事");
        assert_eq!(events[0].color.as_deref(), Some("#d50000"));
        assert_eq!(
            events[0].html_link.as_deref(),
            Some("https://calendar.google.com/event?eid=1")
        );
        assert_eq!(events[1].title, "夕会");
        assert_eq!(events[1].color.as_deref(), Some("#d50000"));
    }

    #[test]
    fn subscribe_unsubscribe_and_date_queries_behave_correctly() {
        let store = CalendarStore::new();
        let count1 = Rc::new(std::cell::Cell::new(0usize));
        let count2 = Rc::new(std::cell::Cell::new(0usize));
        let c1 = Rc::clone(&count1);
        let c2 = Rc::clone(&count2);
        let store_re = store.clone();

        let id1 = store.subscribe(move || {
            c1.set(c1.get() + 1);
            let _ = store_re.sync_state();
        });
        let id2 = store.subscribe(move || {
            c2.set(c2.get() + 1);
        });

        let day1 = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();
        let day2 = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let now_sim = start_of_day_local(day1) + Duration::hours(12);

        let events = vec![
            CalendarEvent {
                id: "timed-past".into(),
                title: "朝の打合せ".into(),
                location: String::new(),
                start: start_of_day_local(day1) + Duration::hours(9),
                end: start_of_day_local(day1) + Duration::hours(10),
                all_day: false,
                color: Some("#4285F4".into()),
                calendar_name: "メイン".into(),
                html_link: None,
            },
            CalendarEvent {
                id: "all-day-multi".into(),
                title: "年末休暇".into(),
                location: String::new(),
                start: start_of_day_local(day1),
                end: start_of_day_local(day2 + Duration::days(1)),
                all_day: true,
                color: Some("#0B8043".into()),
                calendar_name: "祝日".into(),
                html_link: None,
            },
            CalendarEvent {
                id: "timed-future".into(),
                title: "デザインレビュー".into(),
                location: "Online".into(),
                start: start_of_day_local(day1) + Duration::hours(15),
                end: start_of_day_local(day1) + Duration::hours(16),
                all_day: false,
                color: Some("#4285f4".into()),
                calendar_name: "メイン".into(),
                html_link: None,
            },
        ];

        store.apply_snapshot(CalendarSyncState::Synced { account_count: 1 }, events);
        assert_eq!(count1.get(), 1);
        assert_eq!(count2.get(), 1);

        store.unsubscribe(id1);
        store.notify();
        assert_eq!(count1.get(), 1);
        assert_eq!(count2.get(), 2);
        store.unsubscribe(id2);

        // Date query puts all-day first, then timed events chronologically
        let d1_evs = store.collect_events_for_date(day1);
        assert_eq!(d1_evs.len(), 3);
        assert_eq!(d1_evs[0].id, "all-day-multi");
        assert_eq!(d1_evs[1].id, "timed-past");
        assert_eq!(d1_evs[2].id, "timed-future");

        // Multi-day all-day event overlaps day2
        let d2_evs = store.collect_events_for_date(day2);
        assert_eq!(d2_evs.len(), 1);
        assert_eq!(d2_evs[0].id, "all-day-multi");

        // Upcoming events exclude timed events that ended before `now_sim` (12:00)
        let upcoming = store.collect_upcoming_events(7, now_sim);
        let up_ids: Vec<&str> = upcoming.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(up_ids, vec!["all-day-multi", "timed-future"]);

        // Event markers deduplicate case-insensitively (#4285F4 and #4285f4)
        let markers = store.event_markers_in_month(2026, 12);
        assert_eq!(
            markers.get(&29),
            Some(&vec![Some("#0b8043".to_string()), Some("#4285f4".to_string())])
        );
        assert_eq!(
            markers.get(&30),
            Some(&vec![Some("#0b8043".to_string())])
        );
        assert_eq!(markers.get(&31), None);
    }
}
