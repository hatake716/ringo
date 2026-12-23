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

#[derive(Debug, Clone)]
pub struct CalendarEvent {
    pub id: String,
    pub title: String,
    pub location: String,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    pub all_day: bool,
}

#[derive(Debug, Clone)]
pub struct DayGroup {
    pub key: NaiveDate,
    pub label: String,
    pub events: Vec<CalendarEvent>,
}

struct CalendarInner {
    events: HashMap<String, CalendarEvent>,
    last_request_key: String,
    last_success_unix: i64,
    refresh_source: Option<glib::SourceId>,
    retry_source: Option<glib::SourceId>,
    on_updated: Option<Rc<dyn Fn()>>,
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
                last_request_key: String::new(),
                last_success_unix: 0,
                refresh_source: None,
                retry_source: None,
                on_updated: None,
                active: Arc::new(AtomicBool::new(false)),
                generation: Arc::new(AtomicU64::new(0)),
            })),
        }
    }

    pub fn set_on_updated<F: Fn() + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_updated = Some(Rc::new(cb));
    }

    pub fn init(&self) {
        self.destroy_signals();
        self.inner.borrow().active.store(true, Ordering::Release);
        self.request_range(Local::now().date_naive(), 45, true);

        let store = self.clone();
        let src_id = glib::timeout_add_seconds_local(REFRESH_INTERVAL_SECS, move || {
            if !store.inner.borrow().active.load(Ordering::Acquire) {
                return glib::ControlFlow::Break;
            }
            store.request_range(Local::now().date_naive(), 45, true);
            glib::ControlFlow::Continue
        });
        self.inner.borrow_mut().refresh_source = Some(src_id);
    }

    fn notify(&self) {
        let cb = self.inner.borrow().on_updated.clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn destroy_signals(&self) {
        let mut st = self.inner.borrow_mut();
        st.active.store(false, Ordering::Release);
        st.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(src) = st.refresh_source.take() {
            src.remove();
        }
        if let Some(src) = st.retry_source.take() {
            src.remove();
        }
        st.events.clear();
        st.last_request_key.clear();
        st.last_success_unix = 0;
    }

    pub fn refresh_if_stale(&self, max_age_secs: i64) {
        let (is_active, last_ok) = {
            let st = self.inner.borrow();
            (st.active.load(Ordering::Acquire), st.last_success_unix)
        };
        if !is_active {
            return;
        }
        let now_unix = Utc::now().timestamp();
        if last_ok == 0 || now_unix.saturating_sub(last_ok) >= max_age_secs {
            self.request_range(Local::now().date_naive(), 45, true);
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
                store.request_range(Local::now().date_naive(), 45, true);
            }
        });
        st.retry_source = Some(src_id);
    }

    pub fn request_range(&self, selected: NaiveDate, days: i64, force: bool) {
        let today = Local::now().date_naive();
        let mut start = today - Duration::days(days.max(30));
        let mut end = today + Duration::days(days.max(60) + 30);
        if selected < start {
            start = selected - Duration::days(30);
        }
        if selected > end {
            end = selected + Duration::days(30);
        }

        let start_dt = start_of_day_local(start);
        let end_dt = start_of_day_local(end);
        let key = format!("{}:{}", start_dt.timestamp(), end_dt.timestamp());

        let (active, gen_arc, my_gen) = {
            let mut st = self.inner.borrow_mut();
            if !force && st.last_request_key == key {
                return;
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

        let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<CalendarEvent>, String>>();
        std::thread::Builder::new()
            .name("notch-google-calendar".to_string())
            .spawn(move || {
                let res = fetch_all_google_events(start_utc, end_utc);
                let _ = tx.send(res);
            })
            .ok();

        glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
            if !active.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != my_gen {
                return glib::ControlFlow::Break;
            }
            match rx.try_recv() {
                Ok(Ok(fetched)) => {
                    {
                        let mut st = store.inner.borrow_mut();
                        if let Some(src) = st.retry_source.take() {
                            src.remove();
                        }
                        st.events.clear();
                        for ev in fetched {
                            st.events.insert(ev.id.clone(), ev);
                        }
                        st.last_success_unix = Utc::now().timestamp();
                    }
                    store.notify();
                    glib::ControlFlow::Break
                }
                Ok(Err(_err)) => {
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

fn fetch_all_google_events(
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<Vec<CalendarEvent>, String> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| format!("session bus unavailable: {e}"))?;

    let managed = bus
        .call_sync(
            Some(GOA_BUS),
            GOA_PATH,
            DBUS_OBJECT_MANAGER_IFACE,
            "GetManagedObjects",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        )
        .map_err(|e| format!("GOA GetManagedObjects failed: {e}"))?;

    let account_paths = extract_google_calendar_account_paths(&managed);
    if account_paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut all_events = Vec::new();
    let mut succeeded = 0usize;
    let mut last_err: Option<String> = None;

    for obj_path in account_paths {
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
        let Ok(token_var) = token_res else {
            last_err = Some("GOA GetAccessToken failed".to_string());
            continue;
        };
        let Some((access_token, _expires_in)) = token_var.get::<(String, i32)>() else {
            last_err = Some("unexpected GetAccessToken reply".to_string());
            continue;
        };
        if access_token.is_empty() {
            last_err = Some("empty access token".to_string());
            continue;
        }

        let account_key = obj_path.rsplit('/').next().unwrap_or(&obj_path);
        match fetch_google_events_with_base(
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
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    if succeeded == 0 {
        if let Some(err) = last_err {
            return Err(err);
        }
    }

    Ok(all_events)
}

fn extract_google_calendar_account_paths(managed: &glib::Variant) -> Vec<String> {
    let mut paths = Vec::new();
    if managed.n_children() == 0 {
        return paths;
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

        if is_google && has_oauth2 && has_calendar && !calendar_disabled && !attention_needed {
            paths.push(obj_path.to_string());
        }
    }
    paths.sort();
    paths
}

fn http_get_bearer(session: &soup::Session, url: &str, token: &str) -> Result<String, String> {
    let msg = soup::Message::new("GET", url)
        .map_err(|e| format!("invalid calendar URL: {e}"))?;
    let auth = format!("Bearer {token}");
    let headers = msg
        .request_headers()
        .ok_or_else(|| "missing request headers".to_string())?;
    headers.append("Authorization", &auth);
    headers.append("Accept", "application/json");

    let bytes = session
        .send_and_read(&msg, gio::Cancellable::NONE)
        .map_err(|e| format!("HTTP request failed: {e}"))?;
    let status = msg.status();
    if status != soup::Status::Ok {
        return Err(format!("Google Calendar API HTTP status {status:?}"));
    }
    String::from_utf8(bytes.to_vec()).map_err(|e| format!("invalid UTF-8 response: {e}"))
}

fn fetch_google_events_with_base(
    base_url: &str,
    token: &str,
    account_key: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<Vec<CalendarEvent>, String> {
    let session = soup::Session::builder().timeout(15).build();
    let base = base_url.trim_end_matches('/');

    let list_url =
        format!("{base}/users/me/calendarList?fields=items(id,primary,selected,hidden,deleted)");
    let cal_ids = match http_get_bearer(&session, &list_url, token) {
        Ok(body) => {
            let ids = parse_calendar_list(&body);
            if ids.is_empty() {
                vec!["primary".to_string()]
            } else {
                ids
            }
        }
        Err(_) => vec!["primary".to_string()],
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
    let mut last_err: Option<String> = None;

    for cal_id in cal_ids {
        let encoded_id = utf8_percent_encode(&cal_id, NON_ALPHANUMERIC).to_string();
        let url = format!(
            "{base}/calendars/{encoded_id}/events?singleEvents=true&orderBy=startTime&timeMin={tmin}&timeMax={tmax}&maxResults=250&fields=items(id,status,summary,location,start,end)"
        );
        match http_get_bearer(&session, &url, token) {
            Ok(body) => {
                succeeded += 1;
                out.extend(parse_google_events(&body, account_key, &cal_id));
            }
            Err(err) => {
                last_err = Some(err);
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
    primary: Option<bool>,
    #[serde(default)]
    selected: Option<bool>,
    #[serde(default)]
    hidden: Option<bool>,
    #[serde(default)]
    deleted: Option<bool>,
}

fn parse_calendar_list(json: &str) -> Vec<String> {
    let Ok(resp) = serde_json::from_str::<CalendarListResponse>(json) else {
        return Vec::new();
    };
    let mut selected = Vec::new();
    let mut primary = Vec::new();
    for item in resp.items {
        if item.id.is_empty() || item.hidden == Some(true) || item.deleted == Some(true) {
            continue;
        }
        if item.primary == Some(true) {
            primary.push(item.id.clone());
        }
        if item.selected.unwrap_or(true) {
            selected.push(item.id);
        }
    }
    if !selected.is_empty() {
        selected
    } else {
        primary
    }
}

#[derive(Debug, Deserialize)]
struct EventsResponse {
    #[serde(default)]
    items: Vec<GoogleEvent>,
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

fn parse_google_events(json: &str, account_key: &str, cal_id: &str) -> Vec<CalendarEvent> {
    let Ok(resp) = serde_json::from_str::<EventsResponse>(json) else {
        return Vec::new();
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
        });
    }
    events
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
}
