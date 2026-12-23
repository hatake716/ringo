//! MPRIS D-Bus player tracking and playback control.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gio::prelude::*;

use crate::art::{extract_spotify_web_url, normalize_art_url};
use crate::i18n::tr;

const DBUS_SERVICE: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub title: String,
    pub artist: String,
    pub album_art: String,
    pub track_url: String,
    pub spotify_url: String,
    pub status: String,
    pub has_media: bool,
    pub can_play: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
    pub length_us: i64,
    pub track_id: Option<String>,
    pub has_shuffle: bool,
    pub shuffle: bool,
    pub has_loop: bool,
    pub loop_status: String,
}

impl TrackInfo {
    pub fn empty() -> Self {
        Self {
            title: tr("No Media"),
            artist: tr("Nothing playing"),
            album_art: String::new(),
            track_url: String::new(),
            spotify_url: String::new(),
            status: "Stopped".to_string(),
            has_media: false,
            can_play: false,
            can_next: false,
            can_prev: false,
            can_seek: false,
            length_us: 0,
            track_id: None,
            has_shuffle: false,
            shuffle: false,
            has_loop: false,
            loop_status: "None".to_string(),
        }
    }

    pub fn snapshot(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}",
            self.status,
            self.title,
            self.artist,
            self.album_art,
            self.spotify_url,
            self.track_id.as_deref().unwrap_or("")
        )
    }
}

struct PlayerEntry {
    proxy: gio::DBusProxy,
    props_sig: Option<glib::SignalHandlerId>,
    live_props: Option<HashMap<String, glib::Variant>>,
}

struct MprisInner {
    bus: Option<gio::DBusConnection>,
    players: HashMap<String, PlayerEntry>,
    pending: HashSet<String>,
    active_bus: Option<String>,
    name_owner_sub: Option<gio::SignalSubscriptionId>,
    poll_id: Option<glib::SourceId>,
    last_snapshot: String,
    destroyed: bool,
    on_metadata_changed: Option<Rc<dyn Fn(&TrackInfo)>>,
    on_playback_changed: Option<Rc<dyn Fn(&str)>>,
    on_players_list_changed: Option<Rc<dyn Fn()>>,
}

#[derive(Clone)]
pub struct MprisController {
    inner: Rc<RefCell<MprisInner>>,
}

impl MprisController {
    pub fn new() -> Self {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok();
        let ctrl = Self {
            inner: Rc::new(RefCell::new(MprisInner {
                bus,
                players: HashMap::new(),
                pending: HashSet::new(),
                active_bus: None,
                name_owner_sub: None,
                poll_id: None,
                last_snapshot: String::new(),
                destroyed: false,
                on_metadata_changed: None,
                on_playback_changed: None,
                on_players_list_changed: None,
            })),
        };
        ctrl.init_dbus();
        ctrl
    }

    pub fn set_on_metadata_changed<F: Fn(&TrackInfo) + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_metadata_changed = Some(Rc::new(cb));
    }

    pub fn set_on_playback_changed<F: Fn(&str) + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_playback_changed = Some(Rc::new(cb));
    }

    pub fn set_on_players_list_changed<F: Fn() + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_players_list_changed = Some(Rc::new(cb));
    }

    pub fn destroy(&self) {
        let mut st = self.inner.borrow_mut();
        st.destroyed = true;
        if let Some(id) = st.poll_id.take() {
            crate::remove_source_if_present(id);
        }
        let sub = st.name_owner_sub.take();
        if let (Some(bus), Some(sub)) = (st.bus.as_ref(), sub) {
            bus.signal_unsubscribe(sub);
        }
        for (_, mut entry) in st.players.drain() {
            if let Some(sig) = entry.props_sig.take() {
                entry.proxy.disconnect(sig);
            }
        }
        st.pending.clear();
        st.on_metadata_changed = None;
        st.on_playback_changed = None;
        st.on_players_list_changed = None;
    }

    fn init_dbus(&self) {
        let Some(bus) = self.inner.borrow().bus.clone() else {
            return;
        };
        let c1 = self.clone();
        let sub = bus.signal_subscribe(
            Some(DBUS_SERVICE),
            Some(DBUS_INTERFACE),
            Some("NameOwnerChanged"),
            Some(DBUS_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_conn, _sender, _path, _iface, _signal, params| {
                if c1.inner.borrow().destroyed {
                    return;
                }
                if let Some((name, old_owner, new_owner)) =
                    params.get::<(String, String, String)>()
                {
                    if !name.starts_with(MPRIS_PREFIX) {
                        return;
                    }
                    if !old_owner.is_empty() {
                        c1.remove_player(&name);
                    }
                    if !new_owner.is_empty() {
                        c1.add_player(&name);
                    }
                }
            },
        );
        self.inner.borrow_mut().name_owner_sub = Some(sub);

        let c2 = self.clone();
        bus.call(
            Some(DBUS_SERVICE),
            DBUS_PATH,
            DBUS_INTERFACE,
            "ListNames",
            None,
            Some(glib::VariantTy::new("(as)").unwrap()),
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
            move |res| {
                if c2.inner.borrow().destroyed {
                    return;
                }
                if let Ok(reply) = res {
                    if let Some((names,)) = reply.get::<(Vec<String>,)>() {
                        for name in names {
                            if name.starts_with(MPRIS_PREFIX) {
                                c2.add_player(&name);
                            }
                        }
                    }
                }
            },
        );
    }

    fn add_player(&self, bus_name: &str) {
        {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.players.contains_key(bus_name) || !st.pending.insert(bus_name.to_string()) {
                return;
            }
        }
        let ctrl = self.clone();
        let name = bus_name.to_string();
        gio::DBusProxy::for_bus(
            gio::BusType::Session,
            gio::DBusProxyFlags::NONE,
            None,
            bus_name,
            MPRIS_PATH,
            MPRIS_PLAYER_INTERFACE,
            gio::Cancellable::NONE,
            move |res| {
                {
                    let mut st = ctrl.inner.borrow_mut();
                    if st.destroyed || !st.pending.remove(&name) {
                        return;
                    }
                }
                match res {
                    Ok(proxy) => ctrl.finish_add_player(&name, proxy),
                    Err(err) => {
                        eprintln!("NotchNux: Error setting up MPRIS proxy for {name}: {err}");
                    }
                }
            },
        );
    }

    fn finish_add_player(&self, bus_name: &str, proxy: gio::DBusProxy) {
        let c1 = self.clone();
        let name = bus_name.to_string();
        let sig_id = proxy.connect_local("g-properties-changed", false, move |vals| {
            if let Some(Ok(changed)) = vals.get(1).map(|v| v.get::<glib::Variant>()) {
                c1.on_properties_changed(&name, &changed);
            }
            None
        });

        {
            let mut st = self.inner.borrow_mut();
            if st.destroyed {
                proxy.disconnect(sig_id);
                return;
            }
            st.players.insert(
                bus_name.to_string(),
                PlayerEntry {
                    proxy,
                    props_sig: Some(sig_id),
                    live_props: None,
                },
            );
        }

        self.start_polling();
        self.reevaluate_active_player(false);

        let c2 = self.clone();
        let name2 = bus_name.to_string();
        glib::idle_add_local_once(move || {
            if c2.inner.borrow().destroyed {
                return;
            }
            if c2.inner.borrow().players.contains_key(&name2) {
                let c3 = c2.clone();
                c2.refresh_live_props(&name2, move || {
                    c3.reevaluate_active_player(false);
                });
            }
        });

        let cb = self.inner.borrow().on_players_list_changed.clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn remove_player(&self, bus_name: &str) {
        let was_active = {
            let mut st = self.inner.borrow_mut();
            st.pending.remove(bus_name);
            if let Some(mut entry) = st.players.remove(bus_name) {
                if let Some(sig) = entry.props_sig.take() {
                    entry.proxy.disconnect(sig);
                }
            }
            if st.players.is_empty() {
                if let Some(id) = st.poll_id.take() {
                    crate::remove_source_if_present(id);
                }
            }
            if st.active_bus.as_deref() == Some(bus_name) {
                st.active_bus = None;
                true
            } else {
                false
            }
        };

        if was_active {
            self.reevaluate_active_player(false);
        }
        let cb = self.inner.borrow().on_players_list_changed.clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn start_polling(&self) {
        let mut st = self.inner.borrow_mut();
        if st.poll_id.is_some() || st.destroyed {
            return;
        }
        let ctrl = self.clone();
        let id = glib::timeout_add_seconds_local(2, move || {
            if ctrl.inner.borrow().destroyed {
                return glib::ControlFlow::Break;
            }
            let count = ctrl.inner.borrow().players.len();
            if count > 0 {
                let c2 = ctrl.clone();
                ctrl.refresh_all_live_props(move || {
                    if c2.inner.borrow().destroyed {
                        return;
                    }
                    c2.reevaluate_active_player(true);
                    let info = c2.active_track_info();
                    let snap = info.snapshot();
                    let changed = {
                        let mut st = c2.inner.borrow_mut();
                        if snap != st.last_snapshot {
                            st.last_snapshot = snap;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        c2.dispatch_callbacks(&info);
                    }
                });
            }
            glib::ControlFlow::Continue
        });
        st.poll_id = Some(id);
    }

    fn on_properties_changed(&self, bus_name: &str, changed: &glib::Variant) {
        if self.inner.borrow().destroyed {
            return;
        }
        let mut is_active = false;
        if let Some(dict) = changed.get::<HashMap<String, glib::Variant>>() {
            if let Some(status_v) = dict.get("PlaybackStatus") {
                if status_v.str() == Some("Playing") {
                    self.inner.borrow_mut().active_bus = Some(bus_name.to_string());
                }
            }
        }
        {
            let mut st = self.inner.borrow_mut();
            if st.active_bus.as_deref() == Some(bus_name) {
                is_active = true;
                if let Some(entry) = st.players.get_mut(bus_name) {
                    entry.live_props = None;
                }
            }
        }
        if is_active {
            let info = self.active_track_info();
            self.inner.borrow_mut().last_snapshot = info.snapshot();
            self.dispatch_callbacks(&info);
        }
    }

    fn dispatch_callbacks(&self, info: &TrackInfo) {
        let (meta_cb, play_cb) = {
            let st = self.inner.borrow();
            if st.destroyed {
                return;
            }
            (st.on_metadata_changed.clone(), st.on_playback_changed.clone())
        };
        if let Some(cb) = meta_cb {
            cb(info);
        }
        if let Some(cb) = play_cb {
            cb(&info.status);
        }
    }

    fn reevaluate_active_player(&self, silent: bool) {
        {
            let mut st = self.inner.borrow_mut();
            if st.players.is_empty() {
                st.active_bus = None;
            } else {
                let playing_bus = st.players.iter().find_map(|(name, entry)| {
                    let s = Self::get_prop_string(entry, "PlaybackStatus");
                    (s.as_deref() == Some("Playing")).then(|| name.clone())
                });

                if let Some(bus) = playing_bus {
                    st.active_bus = Some(bus);
                } else {
                    let keep_current = st
                        .active_bus
                        .as_ref()
                        .and_then(|b| st.players.get(b))
                        .map(|e| Self::has_metadata_title(e))
                        .unwrap_or(false);
                    if !keep_current {
                        let with_title = st.players.iter().find_map(|(name, entry)| {
                            Self::has_metadata_title(entry).then(|| name.clone())
                        });
                        if let Some(bus) = with_title {
                            st.active_bus = Some(bus);
                        } else if st
                            .active_bus
                            .as_ref()
                            .is_none_or(|b| !st.players.contains_key(b))
                        {
                            st.active_bus = st.players.keys().next().cloned();
                        }
                    }
                }
            }
        }

        if !silent {
            let info = self.active_track_info();
            self.inner.borrow_mut().last_snapshot = info.snapshot();
            self.dispatch_callbacks(&info);
        }
    }

    fn refresh_all_live_props<F: Fn() + 'static>(&self, done: F) {
        let names: Vec<String> = self.inner.borrow().players.keys().cloned().collect();
        if names.is_empty() {
            done();
            return;
        }
        let pending = Rc::new(RefCell::new(names.len()));
        let done = Rc::new(done);
        for name in names {
            let p = pending.clone();
            let d = done.clone();
            self.refresh_live_props(&name, move || {
                let mut left = p.borrow_mut();
                *left = left.saturating_sub(1);
                if *left == 0 {
                    drop(left);
                    d();
                }
            });
        }
    }

    fn refresh_live_props<F: FnOnce() + 'static>(&self, bus_name: &str, done: F) {
        let bus = self.inner.borrow().bus.clone();
        let Some(bus) = bus else {
            done();
            return;
        };
        let ctrl = self.clone();
        let name = bus_name.to_string();
        bus.call(
            Some(bus_name),
            MPRIS_PATH,
            "org.freedesktop.DBus.Properties",
            "GetAll",
            Some(&glib::Variant::from((MPRIS_PLAYER_INTERFACE,))),
            Some(glib::VariantTy::new("(a{sv})").unwrap()),
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
            move |res| {
                if !ctrl.inner.borrow().destroyed {
                    if let Ok(reply) = res {
                        if let Some((props,)) = reply.get::<(HashMap<String, glib::Variant>,)>() {
                            if let Some(entry) = ctrl.inner.borrow_mut().players.get_mut(&name) {
                                entry.live_props = Some(props);
                            }
                        }
                    }
                }
                done();
            },
        );
    }

    fn get_prop_variant(entry: &PlayerEntry, prop_name: &str) -> Option<glib::Variant> {
        if let Some(ref live) = entry.live_props {
            if let Some(v) = live.get(prop_name) {
                return Some(v.clone());
            }
        }
        entry.proxy.cached_property(prop_name)
    }

    fn get_prop_string(entry: &PlayerEntry, prop_name: &str) -> Option<String> {
        Self::get_prop_variant(entry, prop_name).and_then(|v| v.str().map(str::to_string))
    }

    fn get_prop_bool(entry: &PlayerEntry, prop_name: &str) -> Option<bool> {
        Self::get_prop_variant(entry, prop_name).and_then(|v| v.get::<bool>())
    }

    fn get_metadata(entry: &PlayerEntry) -> HashMap<String, glib::Variant> {
        Self::get_prop_variant(entry, "Metadata")
            .and_then(|v| v.get::<HashMap<String, glib::Variant>>())
            .unwrap_or_default()
    }

    fn has_metadata_title(entry: &PlayerEntry) -> bool {
        let meta = Self::get_metadata(entry);
        meta.get("xesam:title")
            .and_then(|v| v.str())
            .is_some_and(|s| !s.is_empty())
    }

    pub fn active_track_info(&self) -> TrackInfo {
        let st = self.inner.borrow();
        let Some(ref active) = st.active_bus else {
            return TrackInfo::empty();
        };
        let Some(entry) = st.players.get(active) else {
            return TrackInfo::empty();
        };

        let status =
            Self::get_prop_string(entry, "PlaybackStatus").unwrap_or_else(|| "Stopped".to_string());
        let metadata = Self::get_metadata(entry);
        let can_play = Self::get_prop_bool(entry, "CanPlay").unwrap_or(true);
        let can_next = Self::get_prop_bool(entry, "CanGoNext").unwrap_or(true);
        let can_prev = Self::get_prop_bool(entry, "CanGoPrevious").unwrap_or(true);
        let can_seek = Self::get_prop_bool(entry, "CanSeek").unwrap_or(false);

        let raw_shuffle = Self::get_prop_bool(entry, "Shuffle");
        let has_shuffle = raw_shuffle.is_some();
        let shuffle = raw_shuffle.unwrap_or(false);

        let raw_loop = Self::get_prop_string(entry, "LoopStatus");
        let has_loop = raw_loop.is_some();
        let loop_status = raw_loop.unwrap_or_else(|| "None".to_string());

        let length_us = metadata
            .get("mpris:length")
            .and_then(variant_to_i64)
            .unwrap_or(0);
        let track_id = metadata
            .get("mpris:trackid")
            .and_then(|v| v.str().map(str::to_string));

        let mut title = metadata
            .get("xesam:title")
            .and_then(|v| v.str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| tr("Unknown Title"));

        let mut artist = if let Some(v) = metadata.get("xesam:artist") {
            if let Some(arr) = v.get::<Vec<String>>() {
                let joined = arr.join(", ");
                if joined.is_empty() {
                    tr("Unknown Artist")
                } else {
                    joined
                }
            } else if let Some(s) = v.str() {
                if s.is_empty() {
                    tr("Unknown Artist")
                } else {
                    s.to_string()
                }
            } else {
                tr("Unknown Artist")
            }
        } else {
            tr("Unknown Artist")
        };

        let track_url = metadata
            .get("xesam:url")
            .and_then(|v| v.str())
            .unwrap_or("")
            .to_string();
        let raw_art = metadata
            .get("mpris:artUrl")
            .and_then(|v| v.str())
            .unwrap_or("");
        let album_art = normalize_art_url(raw_art);
        let spotify_url = extract_spotify_web_url(&track_url, track_id.as_deref());

        title = truncate_chars(&title, 64, 61);
        artist = truncate_chars(&artist, 64, 61);

        TrackInfo {
            title,
            artist,
            album_art,
            track_url,
            spotify_url,
            status,
            has_media: true,
            can_play,
            can_next,
            can_prev,
            can_seek,
            length_us,
            track_id,
            has_shuffle,
            shuffle,
            has_loop,
            loop_status,
        }
    }

    pub fn get_position_async<F: FnOnce(i64) + 'static>(&self, cb: F) {
        let (bus, active) = {
            let st = self.inner.borrow();
            (st.bus.clone(), st.active_bus.clone())
        };
        let (Some(bus), Some(active)) = (bus, active) else {
            cb(0);
            return;
        };
        bus.call(
            Some(&active),
            MPRIS_PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&glib::Variant::from((MPRIS_PLAYER_INTERFACE, "Position"))),
            Some(glib::VariantTy::new("(v)").unwrap()),
            gio::DBusCallFlags::NONE,
            800,
            gio::Cancellable::NONE,
            move |res| {
                let pos = res
                    .ok()
                    .and_then(|reply| reply.get::<(glib::Variant,)>())
                    .and_then(|(v,)| variant_to_i64(&v))
                    .unwrap_or(0);
                cb(pos);
            },
        );
    }

    fn call_active(&self, method: &str, params: Option<&glib::Variant>) {
        let proxy = {
            let st = self.inner.borrow();
            st.active_bus
                .as_ref()
                .and_then(|b| st.players.get(b))
                .map(|e| e.proxy.clone())
        };
        if let Some(proxy) = proxy {
            proxy.call(
                method,
                params,
                gio::DBusCallFlags::NONE,
                -1,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
    }

    pub fn play_pause(&self) {
        self.call_active("PlayPause", None);
    }

    pub fn next(&self) {
        self.call_active("Next", None);
    }

    pub fn previous(&self) {
        self.call_active("Previous", None);
    }

    pub fn seek(&self, offset_us: i64) {
        self.call_active("Seek", Some(&glib::Variant::from((offset_us,))));
    }

    pub fn set_position(&self, track_id: &str, position_us: i64) {
        let Ok(obj_path) = glib::variant::ObjectPath::try_from(track_id) else {
            self.seek(0);
            return;
        };
        self.call_active("SetPosition", Some(&glib::Variant::from((obj_path, position_us))));
    }

    fn set_player_property(&self, prop_name: &str, value: glib::Variant) {
        let (bus, active) = {
            let st = self.inner.borrow();
            (st.bus.clone(), st.active_bus.clone())
        };
        if let (Some(bus), Some(active)) = (bus, active) {
            bus.call(
                Some(&active),
                MPRIS_PATH,
                "org.freedesktop.DBus.Properties",
                "Set",
                Some(&glib::Variant::from((
                    MPRIS_PLAYER_INTERFACE,
                    prop_name,
                    value,
                ))),
                None,
                gio::DBusCallFlags::NONE,
                -1,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
    }

    pub fn toggle_shuffle(&self) {
        let info = self.active_track_info();
        if !info.has_shuffle {
            return;
        }
        self.set_player_property("Shuffle", glib::Variant::from(!info.shuffle));
    }

    pub fn cycle_loop(&self) {
        let info = self.active_track_info();
        if !info.has_loop {
            return;
        }
        let next = match info.loop_status.as_str() {
            "None" => "Playlist",
            "Playlist" => "Track",
            _ => "None",
        };
        self.set_player_property("LoopStatus", glib::Variant::from(next));
    }
}

impl Default for MprisController {
    fn default() -> Self {
        Self::new()
    }
}

fn variant_to_i64(v: &glib::Variant) -> Option<i64> {
    if let Some(x) = v.get::<i64>() {
        Some(x)
    } else if let Some(x) = v.get::<u64>() {
        Some(x.min(i64::MAX as u64) as i64)
    } else if let Some(x) = v.get::<i32>() {
        Some(x as i64)
    } else if let Some(x) = v.get::<u32>() {
        Some(x as i64)
    } else {
        v.get::<f64>().map(|f| f.round() as i64)
    }
}

pub fn truncate_chars(s: &str, max_chars: usize, cut_to: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(cut_to).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_numeric_conversions_work() {
        assert_eq!(variant_to_i64(&glib::Variant::from(123_456i64)), Some(123_456));
        assert_eq!(variant_to_i64(&glib::Variant::from(999u64)), Some(999));
        assert_eq!(variant_to_i64(&glib::Variant::from(42i32)), Some(42));
    }

    #[test]
    fn truncates_utf8_safely() {
        let jp = "あいうえお".repeat(20);
        let t = truncate_chars(&jp, 64, 61);
        assert!(t.ends_with("..."));
        assert_eq!(t.chars().count(), 64);
    }
}
