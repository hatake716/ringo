//! 再生状態の唯一の置き場 (PlayerStore)。
//!
//! 楽観的更新、曲切り替え中の switching 判定、再生失敗の重複抑止、
//! playlist/history のデバウンス付き取り直しと指数バックオフを実装する。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::client::CliampClient;
use crate::common::{log, monotonic_secs, Listeners};
use crate::protocol::{
    clamp_volume, is_all_command, is_legacy_command, parse_device_list, parse_playlist,
    parse_tracks, Device, PlaylistState, Response, Source, Status, Track, EQ_MAX_DB, EQ_MIN_DB,
    REPEAT_MODES, STALE,
};

pub const SPEED_MIN: f64 = 0.25;
pub const SPEED_MAX: f64 = 2.0;

pub const HISTORY_DELAY_MS: u64 = 2500;
pub const PLAYLIST_DEBOUNCE_MS: u64 = 120;
pub const OVERRIDE_TTL: f64 = 6.0;
pub const SEEK_SETTLE: f64 = 3.0;
pub const HISTORY_LIMIT: i64 = 50;
pub const RETRY_MIN_MS: u64 = 1000;
pub const RETRY_MAX_MS: u64 = 30000;

#[derive(Clone)]
enum OverrideValue {
    State(String),
    Position(f64),
    Volume(f64),
    Shuffle(bool),
    Repeat(String),
    Speed(f64),
    EqPreset(String),
    Eq(Vec<f64>),
    PlaybackError(String),
}

#[derive(Clone)]
struct OverrideEntry {
    id: u64,
    value: OverrideValue,
    since: f64,
    expires: f64,
    ack_seq: Option<u64>,
    seek: bool,
    sig: Option<(String, i64)>,
    acked_at: f64,
}

#[derive(Clone)]
enum CoalesceVal {
    Volume(f64),
    EqBand(usize, f64),
}

struct StoreInner {
    client: CliampClient,
    status: Status,
    playlist: PlaylistState,
    history: Vec<Track>,
    base_time: f64,
    overrides: HashMap<String, OverrideEntry>,
    next_override_id: u64,
    track_sig: Option<(String, i64)>,
    pl_inflight: bool,
    pl_dirty: bool,
    pl_timer: Option<glib::SourceId>,
    pl_gen_seen: Option<i64>,
    pl_fail: u32,
    pl_retry: Option<glib::SourceId>,
    hist_inflight: bool,
    hist_dirty: bool,
    hist_timer: Option<glib::SourceId>,
    hist_fail: u32,
    coalesce: HashMap<(String, usize), Rc<RefCell<CoalesceVal>>>,
    settled_sig: Option<(String, i64)>,
    switch_pending: bool,
    switching: bool,
    chosen_device: Option<String>,
    failure_seen: Option<(String, String)>,
    track_hook: Option<Rc<dyn Fn(&Track) -> Track>>,
    status_listeners: Listeners<dyn Fn()>,
    track_listeners: Listeners<dyn Fn()>,
    state_listeners: Listeners<dyn Fn()>,
    playlist_listeners: Listeners<dyn Fn()>,
    history_listeners: Listeners<dyn Fn()>,
    connection_listeners: Listeners<dyn Fn()>,
    playback_failed_listeners: Listeners<dyn Fn()>,
}

#[derive(Clone)]
pub struct PlayerStore {
    inner: Rc<RefCell<StoreInner>>,
}

impl PlayerStore {
    pub fn new(client: CliampClient) -> Self {
        let store = Self {
            inner: Rc::new(RefCell::new(StoreInner {
                client: client.clone(),
                status: Status::default(),
                playlist: PlaylistState::default(),
                history: Vec::new(),
                base_time: monotonic_secs(),
                overrides: HashMap::new(),
                next_override_id: 1,
                track_sig: None,
                pl_inflight: false,
                pl_dirty: false,
                pl_timer: None,
                pl_gen_seen: None,
                pl_fail: 0,
                pl_retry: None,
                hist_inflight: false,
                hist_dirty: false,
                hist_timer: None,
                hist_fail: 0,
                coalesce: HashMap::new(),
                settled_sig: None,
                switch_pending: false,
                switching: false,
                chosen_device: None,
                failure_seen: None,
                track_hook: None,
                status_listeners: Listeners::default(),
                track_listeners: Listeners::default(),
                state_listeners: Listeners::default(),
                playlist_listeners: Listeners::default(),
                history_listeners: Listeners::default(),
                connection_listeners: Listeners::default(),
                playback_failed_listeners: Listeners::default(),
            })),
        };

        let st_for_status = store.clone();
        client.connect_status(move |status| {
            st_for_status.on_status(status.clone());
        });

        let st_for_conn = store.clone();
        client.connect_connection_changed(move |connected| {
            st_for_conn.on_connection(connected);
        });

        if client.connected() {
            store.refresh_history();
        }
        store
    }

    pub fn client(&self) -> CliampClient {
        self.inner.borrow().client.clone()
    }

    pub fn set_track_hook(&self, hook: Option<Rc<dyn Fn(&Track) -> Track>>) {
        self.inner.borrow_mut().track_hook = hook;
    }

    pub fn connect_status_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().status_listeners.add(Box::new(f))
    }

    pub fn connect_track_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().track_listeners.add(Box::new(f))
    }

    pub fn connect_state_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().state_listeners.add(Box::new(f))
    }

    pub fn connect_playlist_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().playlist_listeners.add(Box::new(f))
    }

    pub fn connect_history_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().history_listeners.add(Box::new(f))
    }

    pub fn connect_connection_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .connection_listeners
            .add(Box::new(f))
    }

    pub fn connect_playback_failed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .playback_failed_listeners
            .add(Box::new(f))
    }

    fn emit_kind(&self, kind: &str) {
        let cbs = {
            let b = self.inner.borrow();
            match kind {
                "status" => b.status_listeners.snapshot(),
                "track" => b.track_listeners.snapshot(),
                "state" => b.state_listeners.snapshot(),
                "playlist" => b.playlist_listeners.snapshot(),
                "history" => b.history_listeners.snapshot(),
                "connection" => b.connection_listeners.snapshot(),
                "playback-failed" => b.playback_failed_listeners.snapshot(),
                _ => Vec::new(),
            }
        };
        for cb in cbs {
            cb();
        }
    }

    // --- 読み取り ---

    pub fn connected(&self) -> bool {
        self.inner.borrow().client.connected()
    }

    pub fn api(&self) -> i64 {
        self.inner.borrow().client.api()
    }

    pub fn status(&self) -> Status {
        self.inner.borrow().status.clone()
    }

    pub fn playlist(&self) -> PlaylistState {
        self.inner.borrow().playlist.clone()
    }

    pub fn history(&self) -> Vec<Track> {
        self.inner.borrow().history.clone()
    }

    pub fn switching(&self) -> bool {
        self.inner.borrow().switching
    }

    pub fn eq_presets(&self) -> Vec<String> {
        self.inner.borrow().client.capabilities().eq_presets
    }

    pub fn supports(&self, cmd: &str) -> bool {
        let client = self.inner.borrow().client.clone();
        if client.api() >= 1 {
            let caps = client.capabilities();
            if !caps.commands.is_empty() {
                return caps.commands.iter().any(|c| c == cmd);
            }
            return is_all_command(cmd);
        }
        is_legacy_command(cmd)
    }

    pub fn current_track(&self) -> Option<Track> {
        self.inner.borrow().status.track.clone()
    }

    pub fn can_seek(&self) -> bool {
        let b = self.inner.borrow();
        let st = &b.status;
        b.client.connected()
            && st.track.is_some()
            && !st.is_live()
            && st.duration > 0.0
            && !b.switching
            && {
                drop(b);
                self.supports("seek_to")
            }
    }

    pub fn continues_by_reshuffle(&self) -> bool {
        let b = self.inner.borrow();
        b.status.shuffle
            && b.status.repeat == "all"
            && b.status.total.max(b.playlist.total) > 1
    }

    pub fn position_now(&self) -> f64 {
        let b = self.inner.borrow();
        let st = &b.status;
        if st.state != "playing" || st.buffering {
            return st.position.max(0.0);
        }
        let speed = if st.speed > 0.0 { st.speed } else { 1.0 };
        let mut pos = st.position + (monotonic_secs() - b.base_time).max(0.0) * speed;
        if st.duration > 0.0 && !st.is_live() {
            pos = pos.min(st.duration);
        }
        pos.max(0.0)
    }

    pub fn snapshot(&self) -> Status {
        let mut st = self.status();
        st.position = self.position_now();
        st
    }

    // --- 受信 ---

    fn restore(&self, track: &Track) -> Track {
        let hook = self.inner.borrow().track_hook.clone();
        match hook {
            Some(h) => h(track),
            None => track.clone(),
        }
    }

    fn restore_all(&self, tracks: Vec<Track>) -> Vec<Track> {
        let hook = self.inner.borrow().track_hook.clone();
        match hook {
            Some(h) => tracks.iter().map(|t| h(t)).collect(),
            None => tracks,
        }
    }

    fn cancel_retries(inner: &mut StoreInner) {
        if let Some(id) = inner.pl_retry.take() {
            id.remove();
        }
        if let Some(id) = inner.hist_timer.take() {
            id.remove();
        }
        inner.pl_fail = 0;
        inner.hist_fail = 0;
    }

    fn on_connection(&self, connected: bool) {
        let (stale_playlist, stale_history, track_changed, state_changed);
        {
            let mut b = self.inner.borrow_mut();
            let old = b.status.clone();
            Self::cancel_retries(&mut b);
            b.settled_sig = None;
            b.switch_pending = false;
            b.switching = false;
            b.chosen_device = None;
            if connected {
                b.pl_gen_seen = None;
                let mut sp = false;
                let mut sh = false;
                if b.client.api() < 1 {
                    sp = !b.playlist.tracks.is_empty() || b.playlist.index >= 0;
                    sh = !b.history.is_empty();
                    b.playlist = PlaylistState::default();
                    b.history.clear();
                }
                stale_playlist = sp;
                stale_history = sh;
                track_changed = false;
                state_changed = false;
            } else {
                b.overrides.clear();
                b.failure_seen = None;
                b.status = Status {
                    state: "offline".to_string(),
                    volume: old.volume,
                    shuffle: old.shuffle,
                    repeat: old.repeat,
                    speed: old.speed,
                    ..Default::default()
                };
                b.base_time = monotonic_secs();
                track_changed = b
                    .track_sig
                    .as_ref()
                    .map(|s| s != &(String::new(), 0))
                    .unwrap_or(false);
                b.track_sig = None;
                state_changed = old.state != "offline";
                stale_playlist = false;
                stale_history = false;
            }
        }

        if connected {
            self.emit_kind("connection");
            if stale_playlist {
                self.emit_kind("playlist");
            }
            if stale_history {
                self.emit_kind("history");
            }
            self.refresh_history();
        } else {
            self.emit_kind("connection");
            if track_changed {
                self.emit_kind("track");
            }
            if state_changed {
                self.emit_kind("state");
            }
            self.emit_kind("status");
        }
    }

    fn apply_overrides(inner: &mut StoreInner, status: &mut Status, now: f64, mut base: f64) -> f64 {
        if inner.overrides.is_empty() {
            return base;
        }
        let mut keys: Vec<String> = Vec::new();
        if inner.overrides.contains_key("state") {
            keys.push("state".to_string());
        }
        for k in inner.overrides.keys() {
            if k != "state" {
                keys.push(k.clone());
            }
        }
        for name in keys {
            let Some(ov) = inner.overrides.get_mut(&name) else {
                continue;
            };
            if now > ov.expires {
                inner.overrides.remove(&name);
                continue;
            }
            if let Some(ack) = ov.ack_seq {
                if status.seq > ack {
                    let keep_seek = ov.seek && Self::seek_pending(ov, status, now);
                    if !keep_seek {
                        inner.overrides.remove(&name);
                        continue;
                    }
                }
            }
            match &ov.value {
                OverrideValue::Position(val) => {
                    let mut pos = *val;
                    if status.state == "playing" && !status.buffering {
                        pos += (now - ov.since)
                            * (if status.speed > 0.0 { status.speed } else { 1.0 });
                    }
                    if status.duration > 0.0 {
                        pos = pos.min(status.duration);
                    }
                    status.position = pos.max(0.0);
                    base = now;
                }
                OverrideValue::State(v) => status.state = v.clone(),
                OverrideValue::Volume(v) => status.volume = *v,
                OverrideValue::Shuffle(v) => status.shuffle = *v,
                OverrideValue::Repeat(v) => status.repeat = v.clone(),
                OverrideValue::Speed(v) => status.speed = *v,
                OverrideValue::EqPreset(v) => status.eq_preset = v.clone(),
                OverrideValue::Eq(v) => status.eq = v.clone(),
                OverrideValue::PlaybackError(v) => status.playback_error = v.clone(),
            }
        }
        base
    }

    fn seek_pending(ov: &mut OverrideEntry, status: &Status, now: f64) -> bool {
        if ov.acked_at == 0.0 {
            ov.acked_at = now;
        }
        if now - ov.acked_at > SEEK_SETTLE || status.state == "stopped" {
            return false;
        }
        let sig = (
            status.track.as_ref().map(|t| t.path.clone()).unwrap_or_default(),
            status.index,
        );
        if let Some(ref ov_sig) = ov.sig {
            if &sig != ov_sig {
                return false;
            }
        }
        let mut target = match ov.value {
            OverrideValue::Position(p) => p,
            _ => return false,
        };
        if status.duration > 0.0 {
            target = target.min((status.duration - 1.0).max(0.0));
        }
        let speed = if status.speed > 0.0 { status.speed } else { 1.0 };
        let expected = target + (now - ov.since).max(0.0) * speed;
        !(target - 1.0 <= status.position && status.position <= expected + 1.5)
    }

    fn apply_switching(inner: &mut StoreInner, status: &mut Status, sig: &(String, i64)) {
        if !status.buffering || status.track.is_none() {
            inner.settled_sig = Some(sig.clone());
            inner.switch_pending = false;
            inner.switching = false;
            return;
        }
        if inner.settled_sig.as_ref() != Some(sig) || inner.switch_pending {
            inner.switching = true;
            status.position = 0.0;
            let dur = status.track.as_ref().map(|t| t.duration).unwrap_or(0);
            status.duration = if dur > 0 { dur as f64 } else { 0.0 };
        } else {
            inner.switching = false;
        }
    }

    fn on_status(&self, mut status: Status) {
        if let Some(ref t) = status.track {
            status.track = Some(self.restore(t));
        }
        let supports_playlist = self.supports("playlist");
        let (track_changed, state_changed, failed, need_pl_refresh, emit_pl_legacy, need_hist_refresh);
        {
            let mut b = self.inner.borrow_mut();
            let now = monotonic_secs();
            let base = if status.stamp > 0.0 { status.stamp } else { now };
            let base = Self::apply_overrides(&mut b, &mut status, now, base);
            let sig = (
                status.track.as_ref().map(|t| t.path.clone()).unwrap_or_default(),
                status.index,
            );
            Self::apply_switching(&mut b, &mut status, &sig);
            let old = b.status.clone();
            b.status = status.clone();
            b.base_time = base;
            let first = b.track_sig.is_none();
            track_changed = b.track_sig.as_ref() != Some(&sig);
            b.track_sig = Some(sig.clone());
            state_changed = status.state != old.state;
            let failure = if status.playback_problem().is_some() {
                Some((sig.0, status.playback_error.clone()))
            } else {
                None
            };
            failed = failure.is_some() && failure != b.failure_seen && !first;
            b.failure_seen = failure;

            let mut pl_ref = false;
            let mut pl_leg = false;
            if b.client.api() >= 1 && supports_playlist {
                if b.pl_gen_seen != Some(status.gen)
                    || track_changed
                    || status.shuffle != old.shuffle
                    || status.repeat != old.repeat
                {
                    b.pl_gen_seen = Some(status.gen);
                    pl_ref = true;
                } else if !b.pl_inflight
                    && b.pl_retry.is_none()
                    && b.pl_timer.is_none()
                    && b.playlist.gen > 0
                    && status.total != b.playlist.total
                {
                    pl_ref = true;
                }
            } else if status.index != b.playlist.index || status.total != b.playlist.total {
                b.playlist = PlaylistState {
                    index: status.index,
                    total: status.total,
                    ..Default::default()
                };
                pl_leg = true;
            }
            need_pl_refresh = pl_ref;
            emit_pl_legacy = pl_leg;
            need_hist_refresh = track_changed && !first;
        }

        if need_pl_refresh {
            self.schedule_playlist_refresh();
        }
        if emit_pl_legacy {
            self.emit_kind("playlist");
        }
        if need_hist_refresh {
            self.schedule_history_refresh(None);
        }
        if track_changed {
            self.emit_kind("track");
        }
        if state_changed {
            self.emit_kind("state");
        }
        self.emit_kind("status");
        if failed {
            self.emit_kind("playback-failed");
        }
    }

    // --- 楽観的変更 ---

    fn optimistic(
        &self,
        seek: bool,
        values: Vec<(&str, OverrideValue)>,
    ) -> Vec<(String, u64)> {
        let mut made = Vec::new();
        let state_changed;
        {
            let pos_now = self.position_now();
            let mut b = self.inner.borrow_mut();
            let now = monotonic_secs();
            let old_state = b.status.state.clone();
            let has_pos_or_state = values
                .iter()
                .any(|(k, _)| *k == "position" || *k == "state");
            if has_pos_or_state {
                b.status.position = pos_now;
                b.base_time = now;
            }
            let sig = (
                b.status
                    .track
                    .as_ref()
                    .map(|t| t.path.clone())
                    .unwrap_or_default(),
                b.status.index,
            );
            for (name, val) in values {
                if name == "playback_error" {
                    b.failure_seen = None;
                }
                let id = b.next_override_id;
                b.next_override_id += 1;
                match &val {
                    OverrideValue::State(v) => b.status.state = v.clone(),
                    OverrideValue::Position(v) => b.status.position = *v,
                    OverrideValue::Volume(v) => b.status.volume = *v,
                    OverrideValue::Shuffle(v) => b.status.shuffle = *v,
                    OverrideValue::Repeat(v) => b.status.repeat = v.clone(),
                    OverrideValue::Speed(v) => b.status.speed = *v,
                    OverrideValue::EqPreset(v) => b.status.eq_preset = v.clone(),
                    OverrideValue::Eq(v) => b.status.eq = v.clone(),
                    OverrideValue::PlaybackError(v) => b.status.playback_error = v.clone(),
                }
                b.overrides.insert(
                    name.to_string(),
                    OverrideEntry {
                        id,
                        value: val,
                        since: now,
                        expires: now + OVERRIDE_TTL,
                        ack_seq: None,
                        seek: seek && name == "position",
                        sig: Some(sig.clone()),
                        acked_at: 0.0,
                    },
                );
                made.push((name.to_string(), id));
            }
            state_changed = b.status.state != old_state;
        }
        if state_changed {
            self.emit_kind("state");
        }
        self.emit_kind("status");
        made
    }

    fn command(
        &self,
        cmd: &str,
        fields: Map<String, Value>,
        optimistic_vals: Option<Vec<(&str, OverrideValue)>>,
        seek: bool,
        switch: bool,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let failure_before = self.inner.borrow().failure_seen.clone();
        let made = if let Some(vals) = optimistic_vals {
            if self.connected() {
                self.optimistic(seek, vals)
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let store = self.clone();
        let cmd_owned = cmd.to_string();
        let client = self.client();
        client.request(
            cmd,
            fields,
            None,
            None,
            Some(Box::new(move |response: Response| {
                let now = monotonic_secs();
                {
                    let mut b = store.inner.borrow_mut();
                    let last_seq = b.client.last_status_seq();
                    for (name, id) in &made {
                        let matches = b
                            .overrides
                            .get(name)
                            .map(|ov| ov.id == *id)
                            .unwrap_or(false);
                        if !matches {
                            continue;
                        }
                        if response.ok {
                            if let Some(ov) = b.overrides.get_mut(name) {
                                ov.ack_seq = Some(last_seq);
                                ov.acked_at = now;
                            }
                        } else {
                            b.overrides.remove(name);
                            if name == "playback_error" && b.failure_seen.is_none() {
                                b.failure_seen = failure_before.clone();
                            }
                        }
                    }
                    if switch && response.ok {
                        b.switch_pending = true;
                    }
                }
                if !response.ok && response.kind != "offline" {
                    log(&format!("{cmd_owned} に失敗: {}", response.error));
                }
                store.client().poll_now();
                if let Some(cb) = callback {
                    cb(response);
                }
            })),
        );
    }

    fn coalesced_volume(&self, db: f64) {
        let key = ("volume".to_string(), 0usize);
        let existing = self.inner.borrow().coalesce.get(&key).cloned();
        if let Some(slot) = existing {
            *slot.borrow_mut() = CoalesceVal::Volume(db);
            return;
        }
        let slot = Rc::new(RefCell::new(CoalesceVal::Volume(db)));
        self.inner
            .borrow_mut()
            .coalesce
            .insert(key.clone(), Rc::clone(&slot));
        self.pump_coalesce(key, slot, vec!["volume"]);
    }

    fn coalesced_eq(&self, index: usize, db: f64) {
        let key = ("eq".to_string(), index);
        let existing = self.inner.borrow().coalesce.get(&key).cloned();
        if let Some(slot) = existing {
            *slot.borrow_mut() = CoalesceVal::EqBand(index, db);
            return;
        }
        let slot = Rc::new(RefCell::new(CoalesceVal::EqBand(index, db)));
        self.inner
            .borrow_mut()
            .coalesce
            .insert(key.clone(), Rc::clone(&slot));
        self.pump_coalesce(key, slot, vec!["eq", "eq_preset"]);
    }

    fn pump_coalesce(
        &self,
        key: (String, usize),
        slot: Rc<RefCell<CoalesceVal>>,
        ack: Vec<&'static str>,
    ) {
        let current = slot.borrow().clone();
        let store = self.clone();
        let slot_cb = Rc::clone(&slot);
        let key_cb = key.clone();
        let ack_cb = ack.clone();

        let (cmd, fields, cur_val) = match current {
            CoalesceVal::Volume(v) => {
                let mut f = Map::new();
                f.insert("value".to_string(), Value::from(v));
                ("volume", f, v)
            }
            CoalesceVal::EqBand(idx, v) => {
                let mut f = Map::new();
                f.insert("band".to_string(), Value::from(idx as i64));
                f.insert("value".to_string(), Value::from(v));
                ("eq", f, v)
            }
        };

        self.command(
            cmd,
            fields,
            None,
            false,
            false,
            Some(Box::new(move |response: Response| {
                let latest_val = match &*slot_cb.borrow() {
                    CoalesceVal::Volume(v) | CoalesceVal::EqBand(_, v) => *v,
                };
                if (latest_val - cur_val).abs() > 1e-9 {
                    store.pump_coalesce(key_cb, slot_cb, ack_cb);
                    return;
                }
                let mut b = store.inner.borrow_mut();
                b.coalesce.remove(&key_cb);
                if b.coalesce.keys().any(|(k, _)| k == &key_cb.0) {
                    return;
                }
                let last_seq = b.client.last_status_seq();
                for name in &ack_cb {
                    if response.ok {
                        if let Some(ov) = b.overrides.get_mut(*name) {
                            ov.ack_seq = Some(last_seq);
                        }
                    } else {
                        b.overrides.remove(*name);
                    }
                }
            })),
        );
    }

    // --- 再生の操作 ---

    pub fn toggle(&self) {
        let st = self.status();
        match st.state.as_str() {
            "playing" => self.command(
                "toggle",
                Map::new(),
                Some(vec![("state", OverrideValue::State("paused".to_string()))]),
                false,
                false,
                None,
            ),
            "paused" => self.command(
                "toggle",
                Map::new(),
                Some(vec![("state", OverrideValue::State("playing".to_string()))]),
                false,
                false,
                None,
            ),
            "stopped" if st.total > 0 => self.command(
                "toggle",
                Map::new(),
                Some(vec![
                    ("state", OverrideValue::State("playing".to_string())),
                    ("playback_error", OverrideValue::PlaybackError(String::new())),
                ]),
                false,
                false,
                None,
            ),
            _ => self.command("toggle", Map::new(), None, false, false, None),
        }
    }

    pub fn play(&self) {
        let st = self.status();
        match st.state.as_str() {
            "paused" => self.command(
                "play",
                Map::new(),
                Some(vec![("state", OverrideValue::State("playing".to_string()))]),
                false,
                false,
                None,
            ),
            "stopped" => {
                let opt = if st.total > 0 {
                    Some(vec![
                        ("state", OverrideValue::State("playing".to_string())),
                        ("playback_error", OverrideValue::PlaybackError(String::new())),
                    ])
                } else {
                    None
                };
                self.command("toggle", Map::new(), opt, false, false, None);
            }
            "offline" => self.command("toggle", Map::new(), None, false, false, None),
            _ => {}
        }
    }

    pub fn pause(&self) {
        if self.status().state == "playing" {
            self.command(
                "pause",
                Map::new(),
                Some(vec![("state", OverrideValue::State("paused".to_string()))]),
                false,
                false,
                None,
            );
        }
    }

    pub fn stop(&self) {
        self.command(
            "stop",
            Map::new(),
            Some(vec![
                ("state", OverrideValue::State("stopped".to_string())),
                ("position", OverrideValue::Position(0.0)),
            ]),
            false,
            false,
            None,
        );
    }

    pub fn next(&self) {
        self.command(
            "next",
            Map::new(),
            Some(vec![
                ("position", OverrideValue::Position(0.0)),
                ("playback_error", OverrideValue::PlaybackError(String::new())),
            ]),
            false,
            true,
            None,
        );
    }

    pub fn prev(&self) {
        self.command(
            "prev",
            Map::new(),
            Some(vec![
                ("position", OverrideValue::Position(0.0)),
                ("playback_error", OverrideValue::PlaybackError(String::new())),
            ]),
            false,
            true,
            None,
        );
    }

    pub fn seek_to(&self, seconds: f64) {
        if !self.supports("seek_to") || self.switching() {
            return;
        }
        let mut target = seconds.max(0.0);
        let dur = self.status().duration;
        if dur > 0.0 {
            target = target.min(dur);
        }
        let rounded = (target * 1000.0).round() / 1000.0;
        let mut fields = Map::new();
        fields.insert("value".to_string(), Value::from(rounded));
        self.command(
            "seek_to",
            fields,
            Some(vec![("position", OverrideValue::Position(target))]),
            true,
            false,
            None,
        );
    }

    pub fn seek_by(&self, delta: f64) {
        if self.switching() {
            return;
        }
        self.seek_to(self.position_now() + delta);
    }

    pub fn set_volume_db(&self, db: f64) {
        let clamped = (clamp_volume(db) * 100.0).round() / 100.0;
        self.optimistic(false, vec![("volume", OverrideValue::Volume(clamped))]);
        self.coalesced_volume(clamped);
    }

    pub fn volume_step(&self, delta_db: f64) {
        self.set_volume_db(self.status().volume + delta_db);
    }

    pub fn set_shuffle(&self, on: bool) {
        let mut fields = Map::new();
        fields.insert(
            "name".to_string(),
            Value::String(if on { "on" } else { "off" }.to_string()),
        );
        self.command(
            "shuffle",
            fields,
            Some(vec![("shuffle", OverrideValue::Shuffle(on))]),
            false,
            false,
            None,
        );
    }

    pub fn set_repeat(&self, mode: &str) {
        let mode = mode.to_ascii_lowercase();
        if !REPEAT_MODES.contains(&mode.as_str()) {
            return;
        }
        let mut fields = Map::new();
        fields.insert("name".to_string(), Value::String(mode.clone()));
        self.command(
            "repeat",
            fields,
            Some(vec![("repeat", OverrideValue::Repeat(mode))]),
            false,
            false,
            None,
        );
    }

    pub fn cycle_repeat(&self) {
        let next = match self.status().repeat.as_str() {
            "off" => "all",
            "all" => "one",
            _ => "off",
        };
        self.set_repeat(next);
    }

    pub fn set_speed(&self, x: f64) {
        let speed = (x.clamp(SPEED_MIN, SPEED_MAX) * 1000.0).round() / 1000.0;
        let mut fields = Map::new();
        fields.insert("value".to_string(), Value::from(speed));
        self.command(
            "speed",
            fields,
            Some(vec![("speed", OverrideValue::Speed(speed))]),
            false,
            false,
            None,
        );
    }

    pub fn set_eq_preset(&self, name: &str) {
        let mut fields = Map::new();
        fields.insert("name".to_string(), Value::String(name.to_string()));
        self.command(
            "eq",
            fields,
            Some(vec![("eq_preset", OverrideValue::EqPreset(name.to_string()))]),
            false,
            false,
            None,
        );
    }

    pub fn set_eq_band(&self, index: usize, db: f64) {
        let mut bands = self.status().eq;
        if index >= bands.len() {
            return;
        }
        let clamped = (db.clamp(EQ_MIN_DB, EQ_MAX_DB) * 100.0).round() / 100.0;
        bands[index] = clamped;
        self.optimistic(
            false,
            vec![
                ("eq", OverrideValue::Eq(bands)),
                ("eq_preset", OverrideValue::EqPreset("Custom".to_string())),
            ],
        );
        self.coalesced_eq(index, clamped);
    }

    pub fn list_devices<F: FnOnce(Vec<Device>, String) + 'static>(&self, callback: F) {
        let store = self.clone();
        let mut fields = Map::new();
        fields.insert("name".to_string(), Value::String("list".to_string()));
        self.client().request(
            "device",
            fields,
            None,
            None,
            Some(Box::new(move |response: Response| {
                if !response.ok {
                    callback(Vec::new(), device_error_text(&response).to_string());
                    return;
                }
                let mut devices = parse_device_list(&response.data);
                let chosen = store.inner.borrow().chosen_device.clone();
                if let Some(ref c) = chosen {
                    if devices.iter().any(|d| &d.name == c) {
                        for d in &mut devices {
                            d.active = &d.name == c;
                        }
                    }
                }
                callback(devices, String::new());
            })),
        );
    }

    pub fn set_device(&self, name: &str, callback: Option<Box<dyn FnOnce(Response) + 'static>>) {
        let store = self.clone();
        let name_owned = name.to_string();
        let mut fields = Map::new();
        fields.insert("name".to_string(), Value::String(name.to_string()));
        self.command(
            "device",
            fields,
            None,
            false,
            false,
            Some(Box::new(move |response: Response| {
                if response.ok {
                    store.inner.borrow_mut().chosen_device = Some(name_owned);
                }
                if let Some(cb) = callback {
                    cb(response);
                }
            })),
        );
    }

    // --- リストの操作 ---

    fn guarded(
        &self,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) -> Box<dyn FnOnce(Response) + 'static> {
        let store = self.clone();
        Box::new(move |response: Response| {
            if !response.ok && response.error == STALE {
                store.refresh_playlist(true);
            }
            if let Some(cb) = callback {
                cb(response);
            }
        })
    }

    pub fn play_index(
        &self,
        i: usize,
        path: Option<&str>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let mut fields = Map::new();
        fields.insert("index".to_string(), Value::from(i as i64));
        if let Some(p) = path.filter(|s| !s.is_empty()) {
            fields.insert("path".to_string(), Value::String(p.to_string()));
        }
        let guarded = self.guarded(callback);
        self.command(
            "play_index",
            fields,
            Some(vec![
                ("position", OverrideValue::Position(0.0)),
                ("playback_error", OverrideValue::PlaybackError(String::new())),
            ]),
            false,
            true,
            Some(guarded),
        );
    }

    pub fn play_queued(&self, index: usize, callback: Option<Box<dyn FnOnce(Response) + 'static>>) {
        let pl = self.playlist();
        let Some(pos) = pl.queue.iter().position(|&q| q == index) else {
            let path = pl.track_at(index).map(|t| t.path.clone());
            self.play_index(index, path.as_deref(), callback);
            return;
        };
        let ahead: Vec<(usize, Option<String>)> = pl.queue[..pos]
            .iter()
            .map(|&i| (i, pl.track_at(i).map(|t| t.path.clone())))
            .collect();
        self.play_queued_step(ahead, callback);
    }

    fn play_queued_step(
        &self,
        mut remaining: Vec<(usize, Option<String>)>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        if remaining.is_empty() {
            self.command(
                "next",
                Map::new(),
                Some(vec![
                    ("position", OverrideValue::Position(0.0)),
                    ("playback_error", OverrideValue::PlaybackError(String::new())),
                ]),
                false,
                true,
                callback,
            );
            return;
        }
        let (idx, path) = remaining.remove(0);
        let store = self.clone();
        self.queue_edit(
            "remove",
            Some(idx),
            None,
            path.as_deref(),
            Some(Box::new(move |resp: Response| {
                if !resp.ok {
                    if let Some(cb) = callback {
                        cb(resp);
                    }
                    return;
                }
                store.play_queued_step(remaining, callback);
            })),
        );
    }

    pub fn replace(
        &self,
        tracks: &[Track],
        index: usize,
        source: Option<Source>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let wire_tracks: Vec<Value> = tracks
            .iter()
            .map(|t| self.restore(t).for_playback().to_wire())
            .collect();
        let mut fields = Map::new();
        fields.insert("tracks".to_string(), Value::Array(wire_tracks));
        fields.insert("index".to_string(), Value::from(index as i64));
        if let Some(src) = source.filter(|s| !s.is_empty()) {
            fields.insert("source".to_string(), src.to_wire());
        }
        self.command(
            "replace",
            fields,
            Some(vec![
                ("position", OverrideValue::Position(0.0)),
                ("playback_error", OverrideValue::PlaybackError(String::new())),
            ]),
            false,
            false,
            callback,
        );
    }

    pub fn enqueue(
        &self,
        tracks: &[Track],
        mode: &str,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let wire_tracks: Vec<Value> = tracks
            .iter()
            .map(|t| self.restore(t).for_playback().to_wire())
            .collect();
        let mut fields = Map::new();
        fields.insert("tracks".to_string(), Value::Array(wire_tracks));
        fields.insert("mode".to_string(), Value::String(mode.to_string()));
        let opt = if mode == "now" {
            Some(vec![(
                "playback_error",
                OverrideValue::PlaybackError(String::new()),
            )])
        } else {
            None
        };
        self.command("enqueue", fields, opt, false, false, callback);
    }

    pub fn queue_edit(
        &self,
        mode: &str,
        index: Option<usize>,
        to: Option<usize>,
        path: Option<&str>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let mut fields = Map::new();
        fields.insert("mode".to_string(), Value::String(mode.to_string()));
        if let Some(i) = index {
            fields.insert("index".to_string(), Value::from(i as i64));
        }
        if let Some(t) = to {
            fields.insert("to".to_string(), Value::from(t as i64));
        }
        if let Some(p) = path.filter(|s| !s.is_empty()) {
            fields.insert("path".to_string(), Value::String(p.to_string()));
        }
        let guarded = self.guarded(callback);
        let store = self.clone();
        self.command(
            "queue_edit",
            fields,
            None,
            false,
            false,
            Some(Box::new(move |response: Response| {
                if response.ok {
                    let q: Vec<usize> = response
                        .data
                        .get("queue")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_u64().map(|n| n as usize))
                                .collect()
                        })
                        .unwrap_or_default();
                    store.inner.borrow_mut().playlist.queue = q;
                    store.emit_kind("playlist");
                    store.schedule_playlist_refresh();
                }
                guarded(response);
            })),
        );
    }

    pub fn remove(
        &self,
        index: usize,
        path: Option<&str>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let mut fields = Map::new();
        fields.insert("index".to_string(), Value::from(index as i64));
        if let Some(p) = path.filter(|s| !s.is_empty()) {
            fields.insert("path".to_string(), Value::String(p.to_string()));
        }
        let guarded = self.guarded(callback);
        self.command("remove", fields, None, false, false, Some(guarded));
    }

    // --- 取り直し ---

    fn retry_delay(failures: u32) -> u64 {
        let shift = failures.saturating_sub(1).min(10);
        (RETRY_MIN_MS << shift).min(RETRY_MAX_MS)
    }

    fn schedule_playlist_refresh(&self) {
        let mut b = self.inner.borrow_mut();
        if b.pl_timer.is_some() {
            return;
        }
        let store = self.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(PLAYLIST_DEBOUNCE_MS), move || {
            store.inner.borrow_mut().pl_timer = None;
            store.refresh_playlist(false);
        });
        b.pl_timer = Some(id);
    }

    pub fn refresh_playlist(&self, full: bool) {
        if !self.connected() || self.api() < 1 || !self.supports("playlist") {
            return;
        }
        let light = {
            let mut b = self.inner.borrow_mut();
            if b.pl_inflight {
                b.pl_dirty = true;
                return;
            }
            if let Some(id) = b.pl_retry.take() {
                id.remove();
            }
            b.pl_inflight = true;
            b.pl_dirty = false;
            !full
                && !b.playlist.tracks.is_empty()
                && b.playlist.gen > 0
                && b.status.gen == b.playlist.gen
        };

        let store = self.clone();
        let mut fields = Map::new();
        if light {
            fields.insert("limit".to_string(), Value::from(1));
        }
        self.client().request(
            "playlist",
            fields,
            None,
            None,
            Some(Box::new(move |response: Response| {
                let parsed = if response.ok {
                    Some(parse_playlist(&response.data))
                } else {
                    None
                };
                if light {
                    let (ok_light, dirty) = {
                        let mut b = store.inner.borrow_mut();
                        b.pl_inflight = false;
                        if let Some(p) = parsed {
                            if p.gen == b.playlist.gen && p.total as usize == b.playlist.tracks.len()
                            {
                                b.pl_fail = 0;
                                b.playlist.index = p.index;
                                b.playlist.total = p.total;
                                b.playlist.queue = p.queue;
                                b.playlist.up_next = p.up_next;
                                b.playlist.source = p.source;
                                (Some(true), b.pl_dirty)
                            } else {
                                (None, b.pl_dirty)
                            }
                        } else {
                            (Some(false), b.pl_dirty)
                        }
                    };
                    match ok_light {
                        Some(true) => {
                            store.emit_kind("playlist");
                            if dirty {
                                store.refresh_playlist(false);
                            }
                        }
                        Some(false) => {
                            if !dirty && response.kind != "offline" {
                                store.schedule_playlist_retry();
                            } else if dirty {
                                store.refresh_playlist(false);
                            }
                        }
                        None => {
                            store.refresh_playlist(true);
                        }
                    }
                } else {
                    let (succeeded, dirty) = {
                        let mut b = store.inner.borrow_mut();
                        b.pl_inflight = false;
                        if let Some(mut p) = parsed {
                            b.pl_fail = 0;
                            drop(b);
                            p.tracks = store.restore_all(p.tracks);
                            let mut b = store.inner.borrow_mut();
                            b.playlist = p;
                            (true, b.pl_dirty)
                        } else {
                            (false, b.pl_dirty)
                        }
                    };
                    if succeeded {
                        store.emit_kind("playlist");
                    } else if !dirty && response.kind != "offline" {
                        store.schedule_playlist_retry();
                    }
                    if dirty {
                        store.refresh_playlist(false);
                    }
                }
            })),
        );
    }

    fn schedule_playlist_retry(&self) {
        let delay = {
            let mut b = self.inner.borrow_mut();
            b.pl_fail += 1;
            Self::retry_delay(b.pl_fail)
        };
        let store = self.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            store.inner.borrow_mut().pl_retry = None;
            store.refresh_playlist(false);
        });
        self.inner.borrow_mut().pl_retry = Some(id);
    }

    fn schedule_history_refresh(&self, delay_ms: Option<u64>) {
        let mut b = self.inner.borrow_mut();
        if let Some(id) = b.hist_timer.take() {
            id.remove();
        }
        let store = self.clone();
        let id = glib::timeout_add_local_once(
            Duration::from_millis(delay_ms.unwrap_or(HISTORY_DELAY_MS)),
            move || {
                store.inner.borrow_mut().hist_timer = None;
                store.refresh_history();
            },
        );
        b.hist_timer = Some(id);
    }

    pub fn refresh_history(&self) {
        if !self.connected() || !self.supports("history") {
            return;
        }
        {
            let mut b = self.inner.borrow_mut();
            if b.hist_inflight {
                b.hist_dirty = true;
                return;
            }
            b.hist_inflight = true;
            b.hist_dirty = false;
        }
        let store = self.clone();
        let mut fields = Map::new();
        fields.insert("limit".to_string(), Value::from(HISTORY_LIMIT));
        self.client().request(
            "history",
            fields,
            None,
            None,
            Some(Box::new(move |response: Response| {
                let (ok, dirty, retry_delay) = {
                    let mut b = store.inner.borrow_mut();
                    b.hist_inflight = false;
                    if response.ok {
                        b.hist_fail = 0;
                        let dirty = b.hist_dirty;
                        drop(b);
                        let tracks = store.restore_all(parse_tracks(&response.data));
                        store.inner.borrow_mut().history = tracks;
                        (true, dirty, None)
                    } else if response.kind != "offline" && !b.hist_dirty {
                        b.hist_fail += 1;
                        (false, false, Some(Self::retry_delay(b.hist_fail)))
                    } else {
                        (false, b.hist_dirty, None)
                    }
                };
                if ok {
                    store.emit_kind("history");
                } else if let Some(delay) = retry_delay {
                    store.schedule_history_refresh(Some(delay));
                }
                if dirty {
                    store.refresh_history();
                }
            })),
        );
    }
}

pub fn device_error_text(response: &Response) -> &'static str {
    if response.kind == "offline" {
        return "cliamp に接続していません";
    }
    if response.error.contains("pactl") {
        return "pactl が見つかりません (出力先の切り替えには PulseAudio の pactl が要ります)";
    }
    if response.kind == "unsupported" {
        return "この cliamp は出力先を切り替えられません";
    }
    "出力先を取得できません"
}
